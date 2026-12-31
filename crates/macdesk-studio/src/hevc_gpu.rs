//! GPU-resident video presentation for the opt-in Windows viewer.
//! The decoder worker owns its CUDA context, D3D device and swap chain.

use std::{
    collections::BTreeMap,
    ffi::c_void,
    mem::size_of_val,
    ptr, slice,
    sync::{Arc, Mutex, Weak},
    time::{Duration, Instant},
};

use mini_cuda::{CUarray, CUstream};
use windows::Win32::{
    Foundation::HWND,
    Graphics::{
        Direct2D::Common::D2D_RECT_F,
        Direct3D::{
            D3D_DRIVER_TYPE_UNKNOWN, D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST, Fxc::D3DCompile, ID3DBlob,
        },
        Direct3D11::*,
        DirectComposition::*,
        Dxgi::{Common::*, *},
    },
};
use windows_core::{Interface, s};

use super::*;

#[path = "avc_native/presenter.rs"]
pub(crate) mod avc;

#[path = "hevc_gpu_color.rs"]
mod display_color;
#[path = "pointer_gpu.rs"]
mod pointer;
#[path = "gpu_still.rs"]
mod still;
pub(crate) use still::Still;

#[path = "hevc_gpu_trace.rs"]
mod trace;
pub(super) use trace::{ColdTrace, PerfTrace, Phase};

const MAX_STRIPES: usize = 4;
const MAX_REGIONS: usize = 32;
const MAX_EXCLUSIONS: usize = 8;
const MAX_ROUNDED_REGIONS: usize = 4 * MAX_REGIONS;
const CORNER_ROWS: i32 = 16;
const SUBPIXEL: f64 = 256.0;
const MAX_TEXTURE_BYTES: usize = 128 * 1024 * 1024;
const MAX_LAYERS: usize = 24;
const _: () = assert!(MAX_LAYERS <= u32::BITS as usize);

type Resource = *mut c_void;
type MapResources = unsafe extern "C" fn(u32, *mut Resource, CUstream) -> CUresult;
type TextureArray = unsafe extern "C" fn(*mut CUarray, Resource, u32, u32) -> CUresult;

struct Interop {
    register: unsafe extern "C" fn(*mut Resource, *mut c_void, u32) -> CUresult,
    unregister: unsafe extern "C" fn(Resource) -> CUresult,
    map: MapResources,
    unmap: MapResources,
    array: TextureArray,
}

impl Interop {
    fn open(
        driver: &Driver,
        device: CUdevice,
        trace: &mut ColdTrace,
    ) -> Report<(Self, ID3D11Device, ID3D11DeviceContext)> {
        let cuda = &driver._cuda;
        // SAFETY: These are SDK Driver API exports in the existing trusted
        // System32 nvcuda.dll. The pinned driver table outlives the functions.
        unsafe {
            let api = Self {
                register: *cuda
                    .get(b"cuGraphicsD3D11RegisterResource")
                    .map_err(|_| "CUDA D3D11 unavailable")?,
                unregister: *cuda
                    .get(b"cuGraphicsUnregisterResource")
                    .map_err(|_| "CUDA graphics unavailable")?,
                map: *cuda
                    .get(b"cuGraphicsMapResources")
                    .map_err(|_| "CUDA graphics map unavailable")?,
                unmap: *cuda
                    .get(b"cuGraphicsUnmapResources")
                    .map_err(|_| "CUDA graphics unmap unavailable")?,
                array: *cuda
                    .get(b"cuGraphicsSubResourceGetMappedArray")
                    .map_err(|_| "CUDA graphics array unavailable")?,
            };
            let match_device = cuda
                .get::<unsafe extern "C" fn(*mut CUdevice, *mut c_void) -> CUresult>(
                    b"cuD3D11GetDevice",
                )
                .map_err(|_| "CUDA adapter match unavailable")?;
            trace.point("interop-exports");
            let factory: IDXGIFactory1 = CreateDXGIFactory1().map_err(|_| "DXGI factory")?;
            trace.point("dxgi-factory");
            for index in 0..32 {
                let Ok(adapter) = factory.EnumAdapters1(index) else {
                    break;
                };
                let mut found = -1;
                if match_device(&mut found, adapter.as_raw()) != CUresult::CUDA_SUCCESS
                    || found != device
                {
                    continue;
                }
                trace.point("dxgi-adapter-match");
                let (mut graphics, mut context) = (None, None);
                let created = D3D11CreateDevice(
                    &adapter,
                    D3D_DRIVER_TYPE_UNKNOWN,
                    Default::default(),
                    D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                    None,
                    D3D11_SDK_VERSION,
                    Some(&mut graphics),
                    None,
                    Some(&mut context),
                );
                trace.point("d3d11-create-device");
                created.map_err(|_| "D3D11 device")?;
                return Ok((
                    api,
                    graphics.ok_or("missing D3D11 device")?,
                    context.ok_or("missing D3D11 context")?,
                ));
            }
        }
        Err("no D3D11 adapter matches the NVDEC device")
    }
}

const SHADER: &[u8] = include_bytes!("hevc_gpu.hlsl");

fn compile(entry: windows_core::PCSTR, profile: windows_core::PCSTR) -> Report<ID3DBlob> {
    let (mut output, mut errors) = (None, None);
    // SAFETY: The checked-in shader bytes and argument strings outlive the call.
    let status = unsafe {
        D3DCompile(
            SHADER.as_ptr().cast(),
            SHADER.len(),
            None,
            None,
            None,
            entry,
            profile,
            0,
            0,
            &mut output,
            Some(&mut errors),
        )
    };
    if status.is_err() {
        if let Some(errors) = errors {
            eprintln!("{}", String::from_utf8_lossy(blob_bytes(&errors)));
        }
        return Err("D3D11 shader compilation");
    }
    output.ok_or("missing D3D11 shader")
}

fn blob_bytes(blob: &ID3DBlob) -> &[u8] {
    // SAFETY: Shader compiler output lives with the referenced COM blob.
    unsafe { slice::from_raw_parts(blob.GetBufferPointer().cast(), blob.GetBufferSize()) }
}

struct WindowState {
    device: IDCompositionDevice,
    target: IDCompositionTarget,
    next: u64,
    root: RootState<IDCompositionVisual>,
}

#[derive(Clone)]
pub(super) struct PresentationPeer {
    media: Option<Arc<Mutex<bool>>>,
    socket: Arc<Mutex<bool>>,
}

pub(crate) struct PresentationLifetime(Arc<Mutex<bool>>);

impl PresentationLifetime {
    fn revoke(state: &Mutex<bool>) {
        if let Ok(mut alive) = state.lock() {
            *alive = false;
        }
    }
}

impl Drop for PresentationLifetime {
    fn drop(&mut self) {
        Self::revoke(&self.0);
    }
}

impl PresentationPeer {
    pub(super) fn socket_lifetime(&self) -> PresentationLifetime {
        PresentationLifetime(self.socket.clone())
    }

    fn with_previous(&self, previous: &Self, restore: impl FnOnce() -> bool) -> Option<bool> {
        let media = self.media.as_ref()?;
        if !Arc::ptr_eq(media, previous.media.as_ref()?)
            || Arc::ptr_eq(&self.socket, &previous.socket)
        {
            return None;
        }
        let media = media.lock().ok()?;
        let current = self.socket.lock().ok()?;
        let old = previous.socket.lock().ok()?;
        // Order restore against transport teardown and native navigation.
        (*media && *current && *old).then(restore)
    }
}

struct RootState<R> {
    active: u64,
    attached: Option<(R, PresentationPeer)>,
}

impl<R> RootState<R> {
    fn finish_attach(
        &mut self,
        generation: u64,
        root: R,
        peer: &PresentationPeer,
        finish: impl FnOnce() -> Report<()>,
        mut replace: impl FnMut(Option<&R>) -> Report<()>,
    ) -> Report<()> {
        let result = finish();
        if result.is_err() {
            let restored = self.attached.as_ref().is_some_and(|(old_root, previous)| {
                peer.with_previous(previous, || replace(Some(old_root)).is_ok()) == Some(true)
            });
            if restored {
                return result;
            }
            if replace(None).is_ok() {
                self.active = generation;
                self.attached = None;
                return result;
            }
            // The target's actual root is uncertain. Let the failed presenter
            // retry clearing it on drop, and fence off older generations.
        }
        self.active = generation;
        self.attached = Some((root, peer.clone()));
        result
    }
}

// DirectComposition documents that its objects are thread-safe. All visual
// edits, root replacement, and Commit are serialized by WindowSurface::state.
// Each Presenter's D3D immediate context remains on its decoder thread.
unsafe impl Send for WindowState {}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RootChange {
    Unchanged,
    Attach { first: bool },
    Detach,
    Reclip,
}

fn root_change(
    active: u64,
    attached: bool,
    generation: u64,
    show: bool,
    layout: bool,
) -> RootChange {
    if generation < active || (!show && generation != active) {
        return RootChange::Unchanged;
    }
    match (show, attached && generation == active, layout) {
        (true, false, _) => RootChange::Attach {
            first: generation != active,
        },
        (false, true, _) => RootChange::Detach,
        (true, true, true) => RootChange::Reclip,
        _ => RootChange::Unchanged,
    }
}

impl WindowState {
    fn publish(
        &mut self,
        generation: u64,
        root: &IDCompositionVisual,
        peer: &PresentationPeer,
        show: bool,
        layout: bool,
        replay: impl FnOnce() -> Report<()>,
    ) -> Report<bool> {
        let action = root_change(
            self.root.active,
            self.root.attached.is_some(),
            generation,
            show,
            layout,
        );
        // SAFETY: The target and all its visuals belong to this device.
        // WindowSurface::state serializes each transaction, including any
        // geometry edits the caller made before publishing the root.
        unsafe {
            match action {
                RootChange::Unchanged => {}
                RootChange::Attach { first } => {
                    self.target
                        .SetRoot(root)
                        .map_err(|_| "DirectComposition set video root")?;
                    self.root.finish_attach(
                        generation,
                        root.clone(),
                        peer,
                        || {
                            self.device
                                .Commit()
                                .map_err(|_| "DirectComposition attach video")?;
                            if first {
                                self.device
                                    .WaitForCommitCompletion()
                                    .map_err(|_| "DirectComposition wait for first video root")?;
                            }
                            replay()
                        },
                        |previous| {
                            self.target
                                .SetRoot(previous)
                                .map_err(|_| "DirectComposition restore video root")?;
                            self.device
                                .Commit()
                                .map_err(|_| "DirectComposition commit restored video root")
                        },
                    )?;
                }
                RootChange::Detach => {
                    self.target
                        .SetRoot(None::<&IDCompositionVisual>)
                        .map_err(|_| "DirectComposition clear video root")?;
                    self.device
                        .Commit()
                        .map_err(|_| "DirectComposition detach video")?;
                    self.root.attached = None;
                }
                RootChange::Reclip => {
                    self.device
                        .Commit()
                        .map_err(|_| "DirectComposition reclip video")?;
                }
            }
        }
        Ok(self.root.active == generation && self.root.attached.is_some())
    }
}

pub(crate) struct WindowSurface {
    hwnd: isize,
    native: bool,
    state: Mutex<Option<WindowState>>,
    media: Mutex<Weak<Mutex<bool>>>,
}

impl WindowSurface {
    #[cfg(any(feature = "legacy", test))]
    pub(crate) fn new(hwnd: isize) -> Arc<Self> {
        Self::create(hwnd, false)
    }

    pub(crate) fn for_native(hwnd: isize) -> Arc<Self> {
        Self::create(hwnd, true)
    }

    fn create(hwnd: isize, native: bool) -> Arc<Self> {
        Arc::new(Self {
            hwnd,
            native,
            state: Mutex::new(None),
            media: Mutex::new(Weak::new()),
        })
    }

    pub(crate) fn begin_media(&self) -> Option<PresentationLifetime> {
        let mut media = self.media.lock().ok()?;
        if let Some(old) = media.upgrade() {
            PresentationLifetime::revoke(&old);
        }
        let alive = Arc::new(Mutex::new(true));
        *media = Arc::downgrade(&alive);
        Some(PresentationLifetime(alive))
    }

    pub(crate) fn navigating(&self) {
        if let Ok(mut media) = self.media.lock()
            && let Some(alive) = std::mem::take(&mut *media).upgrade()
        {
            PresentationLifetime::revoke(&alive);
        }
    }

    pub(super) fn peer(&self) -> PresentationPeer {
        PresentationPeer {
            media: self.media.lock().ok().and_then(|media| media.upgrade()),
            socket: Arc::new(Mutex::new(true)),
        }
    }

    fn reserve(&self) -> Report<(u64, Visuals)> {
        let mut state = self.state.lock().map_err(|_| "native video window state")?;
        if state.is_none() {
            // SAFETY: Studio owns this HWND. This device owns the target
            // and every root, clip, and transform for the window.
            let device: IDCompositionDevice =
                unsafe { DCompositionCreateDevice(None::<&IDXGIDevice>) }
                    .map_err(|_| "DirectComposition unavailable")?;
            let target =
                unsafe { device.CreateTargetForHwnd(HWND(self.hwnd as *mut c_void), true) }
                    .map_err(|_| "DirectComposition window target")?;
            *state = Some(WindowState {
                device,
                target,
                next: 1,
                root: RootState {
                    active: 0,
                    attached: None,
                },
            });
        }
        let state = state.as_mut().ok_or("missing native video window state")?;
        let generation = state.next;
        let visuals = Visuals::new(&state.device)?;
        state.next = generation
            .checked_add(1)
            .ok_or("native video generation overflow")?;
        Ok((generation, visuals))
    }

    fn update<T>(&self, apply: impl FnOnce(&mut WindowState) -> Report<T>) -> Report<T> {
        let mut state = self.state.lock().map_err(|_| "native video window state")?;
        apply(state.as_mut().ok_or("missing native video window state")?)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Placement {
    pub(crate) image: [i32; 4],
    pub(crate) clip: [i32; 4],
    pub(crate) exclusions: Vec<[i32; 4]>,
    pub(crate) rounded_menu: Option<RoundedExclusion>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct RoundedExclusion {
    edges: [i32; 4],
    radius: i32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Bounds {
    x: i32,
    y: i32,
    right: i32,
    bottom: i32,
}

impl Bounds {
    fn from_rect([x, y, width, height]: [i32; 4]) -> Report<Self> {
        // Geometry is supplied by the local page. Bound all arithmetic and
        // each visual before passing it to the Windows compositor.
        if !(-32768..=32768).contains(&x)
            || !(-32768..=32768).contains(&y)
            || !(1..=32768).contains(&width)
            || !(1..=32768).contains(&height)
        {
            return Err("invalid native video placement");
        }
        Ok(Self {
            x,
            y,
            right: x + width,
            bottom: y + height,
        })
    }

    fn intersection(self, other: Self) -> Option<Self> {
        let result = Self {
            x: self.x.max(other.x),
            y: self.y.max(other.y),
            right: self.right.min(other.right),
            bottom: self.bottom.min(other.bottom),
        };
        (result.x < result.right && result.y < result.bottom).then_some(result)
    }

    fn subtract(self, other: Self, output: &mut Vec<Self>) {
        let Some(hit) = self.intersection(other) else {
            output.push(self);
            return;
        };
        // Disjoint bands covering the rectangle around this exclusion.
        for rect in [
            Self {
                bottom: hit.y,
                ..self
            },
            Self {
                y: hit.bottom,
                ..self
            },
            Self {
                y: hit.y,
                bottom: hit.bottom,
                right: hit.x,
                ..self
            },
            Self {
                x: hit.right,
                y: hit.y,
                bottom: hit.bottom,
                ..self
            },
        ] {
            if rect.x < rect.right && rect.y < rect.bottom {
                output.push(rect);
            }
        }
    }

    fn clip(self) -> D2D_RECT_F {
        D2D_RECT_F {
            left: self.x as f32,
            top: self.y as f32,
            right: self.right as f32,
            bottom: self.bottom as f32,
        }
    }
}

impl RoundedExclusion {
    pub(super) fn new(edges: [i32; 4], radius: i32) -> Report<Self> {
        let shape = Self { edges, radius };
        let [left, top, right, bottom] = shape.physical_edges();
        if left >= right || top >= bottom || !(1..=32768).contains(&radius) {
            return Err("invalid rounded native video exclusion");
        }
        shape.outer_bounds()?;
        Ok(shape)
    }

    fn physical_edges(self) -> [f64; 4] {
        self.edges.map(|value| f64::from(value) / SUBPIXEL)
    }

    fn outer_bounds(self) -> Report<Bounds> {
        let [left, top, right, bottom] = self.physical_edges();
        let x = left.floor() as i32;
        let y = top.floor() as i32;
        Bounds::from_rect([x, y, right.ceil() as i32 - x, bottom.ceil() as i32 - y])
    }

    fn opaque_bands(self) -> Vec<Bounds> {
        let [left, top, right, bottom] = self.physical_edges();
        let radius = (f64::from(self.radius) / SUBPIXEL)
            .min((right - left) / 2.0)
            .min((bottom - top) / 2.0);
        let mut y = top.ceil() as i32;
        let end = bottom.floor() as i32;
        let upper = ((top + radius).ceil() as i32).min(end);
        let lower = ((bottom - radius).floor() as i32).max(upper);
        let stride = (radius.ceil() as i32 + CORNER_ROWS - 1) / CORNER_ROWS;
        let mut bands: Vec<Bounds> = Vec::new();
        while y < end {
            let next = if y < upper {
                (y + stride).min(upper)
            } else if y < lower {
                lower
            } else {
                (y + stride).min(end)
            };
            // The outside edge of this band defines the narrowest point of
            // the curved corner. Any pixel touched by translucent WebView
            // antialiasing remains covered by the topmost video.
            let distance = (top + radius - f64::from(y))
                .max(f64::from(next) - (bottom - radius))
                .max(0.0);
            let inset = radius - (radius * radius - distance * distance).max(0.0).sqrt();
            let x = (left + inset).ceil() as i32;
            let right = (right - inset).floor() as i32;
            if x < right {
                if let Some(previous) = bands.last_mut()
                    && previous.x == x
                    && previous.right == right
                    && previous.bottom == y
                {
                    previous.bottom = next;
                } else {
                    bands.push(Bounds {
                        x,
                        y,
                        right,
                        bottom: next,
                    });
                }
            }
            y = next;
        }
        bands
    }
}

fn subtract_exclusion(regions: Vec<Bounds>, exclusion: Bounds) -> Vec<Bounds> {
    let mut remaining = Vec::new();
    for region in regions {
        region.subtract(exclusion, &mut remaining);
    }
    remaining
}

impl Placement {
    fn regions(&self) -> Report<Vec<Bounds>> {
        if self.exclusions.len() > MAX_EXCLUSIONS {
            return Err("too many native video exclusions");
        }
        let image = Bounds::from_rect(self.image)?;
        let window = Bounds::from_rect(self.clip)?;
        let mut regions: Vec<_> = image.intersection(window).into_iter().collect();
        for exclude in &self.exclusions {
            regions = subtract_exclusion(regions, Bounds::from_rect(*exclude)?);
            if regions.len() > MAX_REGIONS {
                // Only hide in the bounded pathological case; never paint
                // over an excluded control or allocate unbounded visuals.
                return Ok(Vec::new());
            }
        }
        if let Some(menu) = self.rounded_menu {
            let mut rounded = regions.clone();
            for band in menu.opaque_bands() {
                rounded = subtract_exclusion(rounded, band);
                if rounded.len() > MAX_ROUNDED_REGIONS {
                    // Complex overlapping controls still get their holes.
                    // Use just the menu's outer rectangle in that case.
                    return Ok(subtract_exclusion(regions, menu.outer_bounds()?));
                }
            }
            return Ok(rounded);
        }
        Ok(regions)
    }
}

#[derive(Clone)]
struct Visuals {
    device: IDCompositionDevice,
    root: IDCompositionVisual,
    scale: IDCompositionScaleTransform,
    panels: Vec<(IDCompositionVisual, IDCompositionVisual)>,
}

impl Visuals {
    fn new(device: &IDCompositionDevice) -> Report<Self> {
        // SAFETY: WindowSurface holds the device and locks this creation
        // against other visual edits or commits.
        unsafe {
            let root = device
                .CreateVisual()
                .map_err(|_| "DirectComposition video root")?;
            let scale = device
                .CreateScaleTransform()
                .map_err(|_| "DirectComposition video scale")?;
            Ok(Self {
                device: device.clone(),
                root,
                scale,
                panels: Vec::new(),
            })
        }
    }

    fn configure(
        &mut self,
        chain: &IDXGISwapChain1,
        source: (u16, u16),
        placement: &Placement,
    ) -> Report<bool> {
        let regions = placement.regions()?;
        let [x, y, width, height] = placement.image;
        // SAFETY: The window state lock covers these edits. Each clip
        // shows the same swap chain without creating an input window.
        unsafe {
            let mut configure = || -> windows_core::Result<()> {
                self.scale.SetScaleX2(width as f32 / f32::from(source.0))?;
                self.scale.SetScaleY2(height as f32 / f32::from(source.1))?;
                while self.panels.len() < regions.len() {
                    let panel = self.device.CreateVisual()?;
                    let content = self.device.CreateVisual()?;
                    content.SetTransform(&self.scale)?;
                    content.SetContent(chain)?;
                    content.SetBitmapInterpolationMode(
                        DCOMPOSITION_BITMAP_INTERPOLATION_MODE_LINEAR,
                    )?;
                    panel.AddVisual(&content, false, None::<&IDCompositionVisual>)?;
                    self.panels.push((panel, content));
                }
                self.root.RemoveAllVisuals()?;
                for ((panel, content), region) in self.panels.iter().zip(&regions) {
                    panel.SetClip2(&region.clip())?;
                    content.SetOffsetX2(x as f32)?;
                    content.SetOffsetY2(y as f32)?;
                    self.root
                        .AddVisual(panel, false, None::<&IDCompositionVisual>)?;
                }
                Ok(())
            };
            configure().map_err(|_| "DirectComposition video placement")?;
        }
        Ok(!regions.is_empty())
    }
}

type Registration = (Resource, unsafe extern "C" fn(Resource) -> CUresult);

struct Atlas {
    texture: ID3D11Texture2D,
    view: ID3D11ShaderResourceView,
    registration: Option<Registration>,
    rows: usize,
    layers: usize,
}

fn atlas_limit(width: usize, rows: usize) -> usize {
    (MAX_TEXTURE_BYTES / (3 * width * rows)).min(MAX_LAYERS)
}

fn initial_layers(limit: usize, stripes: usize) -> Report<usize> {
    // The viewer allows three captures of uncommitted input in addition
    // to one active capture. Validate the full budget, allocate three at
    // first and grow only if the last capture is actually needed.
    if limit < 4 * stripes {
        return Err("native video surface pool too small");
    }
    Ok(limit.min(3 * stripes))
}

impl Atlas {
    fn new(
        device: &ID3D11Device,
        api: Option<&Interop>,
        width: usize,
        rows: usize,
        layers: usize,
        kind: NativeFormat,
    ) -> Report<Self> {
        let width = if kind == NativeFormat::Avc420 {
            width.next_multiple_of(2)
        } else {
            width
        };
        if layers < 2 || layers > atlas_limit(width, rows) {
            return Err("native video surface pool too small");
        }
        let desc = D3D11_TEXTURE2D_DESC {
            Width: width as u32,
            Height: plane_rows(kind, rows) as u32,
            MipLevels: 1,
            ArraySize: layers as u32,
            Format: DXGI_FORMAT_R8_UNORM,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Usage: D3D11_USAGE_DEFAULT,
            BindFlags: D3D11_BIND_SHADER_RESOURCE.0 as u32
                | if api.is_none() {
                    D3D11_BIND_RENDER_TARGET.0 as u32
                } else {
                    0
                },
            ..Default::default()
        };
        // SAFETY: When registered, D3D and CUDA are on the same adapter.
        // The texture stays alive until the registration is removed.
        unsafe {
            let mut texture = None;
            device
                .CreateTexture2D(&desc, None, Some(&mut texture))
                .map_err(|_| "native video atlas")?;
            let texture = texture.ok_or("missing native video atlas")?;
            let mut view = None;
            device
                .CreateShaderResourceView(&texture, None, Some(&mut view))
                .map_err(|_| "native video atlas view")?;
            let view = view.ok_or("missing native video atlas view")?;
            let registration = if let Some(api) = api {
                let mut resource = ptr::null_mut();
                check(
                    (api.register)(&mut resource, texture.as_raw(), 0),
                    "CUDA register native video texture",
                )?;
                Some((resource, api.unregister))
            } else {
                None
            };
            Ok(Self {
                texture,
                view,
                registration,
                rows,
                layers,
            })
        }
    }

    fn with_array(
        &self,
        api: &Interop,
        layer: usize,
        perf: &mut PerfTrace,
        operation: impl FnOnce(CUarray, &mut PerfTrace) -> Report<()>,
    ) -> Report<()> {
        // SAFETY: The decoder thread holds the owning CUDA context and the
        // registered texture. Every successful map is always released here.
        unsafe {
            let (mut resource, _) = self.registration.ok_or("CUDA registration required")?;
            check(
                perf.time(Phase::CudaTextureMap, || {
                    (api.map)(1, &mut resource, ptr::null_mut())
                }),
                "map native video texture",
            )?;
            let mut array = ptr::null_mut();
            let result = check(
                perf.time(Phase::CudaSubresource, || {
                    (api.array)(&mut array, resource, layer as u32, 0)
                }),
                "native video texture layer",
            )
            .and_then(|()| operation(array, perf));
            let unmapped = perf.time(Phase::CudaTextureUnmap, || {
                (api.unmap)(1, &mut resource, ptr::null_mut())
            });
            result?;
            check(unmapped, "unmap native video texture")
        }
    }

    fn warm(&self, driver: &Driver, api: &Interop) -> Report<()> {
        let initialized = 0_u8;
        self.with_array(api, 0, &mut PerfTrace::new(false), |array, _| {
            let copy = CUDA_MEMCPY2D_st {
                srcXInBytes: 0,
                srcY: 0,
                srcMemoryType: CUmemorytype::CU_MEMORYTYPE_HOST,
                srcHost: (&raw const initialized).cast(),
                srcDevice: 0,
                srcArray: ptr::null_mut(),
                srcPitch: 1,
                dstXInBytes: 0,
                dstY: 0,
                dstMemoryType: CUmemorytype::CU_MEMORYTYPE_ARRAY,
                dstHost: ptr::null_mut(),
                dstDevice: 0,
                dstArray: array,
                dstPitch: 0,
                WidthInBytes: 1,
                Height: 1,
            };
            // SAFETY: The array is CUDA-owned and the initialized byte
            // lives until the synchronous copy completes. The warm-up
            // writes no visible content and needs no compressed sample.
            check(
                unsafe { (driver.copy_2d)(&copy) },
                "warm native video transfer",
            )
        })
    }
}

impl Drop for Atlas {
    fn drop(&mut self) {
        // SAFETY: Decoder::drop destroys the presenter before its current
        // CUDA context, and every per-frame mapping has been returned.
        if let Some((resource, unregister)) = self.registration.take() {
            unsafe { unregister(resource) };
        }
    }
}

#[derive(Clone, Copy)]
struct Frame {
    token: i64,
    layer: usize,
    rows: usize,
}

// Keep the readback independent of the swap chain, desktop and Windows
// cursor. Only the luma planes of the last complete presentation are read.
const CURSOR_SIDE: usize = 64;

#[derive(Default)]
struct CursorReadback {
    staging: Option<ID3D11Texture2D>,
    pending: bool,
}

impl CursorReadback {
    fn copy(
        &mut self,
        context: &ID3D11DeviceContext,
        atlas: &ID3D11Texture2D,
        active: &[Option<Frame>],
        stride: usize,
        (x, y): (usize, usize),
    ) -> Option<()> {
        self.pending = false;
        if stride == 0 {
            return None;
        }
        // SAFETY: All objects are on the decoder thread. The caller checks
        // the picture bounds; each source box is clipped to its own Y plane.
        unsafe {
            if self.staging.is_none() {
                let desc = D3D11_TEXTURE2D_DESC {
                    Width: CURSOR_SIDE as u32,
                    Height: CURSOR_SIDE as u32,
                    MipLevels: 1,
                    ArraySize: 1,
                    Format: DXGI_FORMAT_R8_UNORM,
                    SampleDesc: DXGI_SAMPLE_DESC {
                        Count: 1,
                        Quality: 0,
                    },
                    Usage: D3D11_USAGE_STAGING,
                    CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
                    ..Default::default()
                };
                context
                    .GetDevice()
                    .ok()?
                    .CreateTexture2D(&desc, None, Some(&mut self.staging))
                    .ok()?;
            }
            let dst = self.staging.as_ref()?;
            let mut row = 0;
            while row < CURSOR_SIDE {
                let frame = active.get((y + row) / stride)?.as_ref()?;
                let top = (y + row) % stride;
                let count = (CURSOR_SIDE - row).min(stride - top);
                if top + count > frame.rows {
                    return None;
                }
                let region = D3D11_BOX {
                    left: x as u32,
                    top: top as u32,
                    front: 0,
                    right: (x + CURSOR_SIDE) as u32,
                    bottom: (top + count) as u32,
                    back: 1,
                };
                context.CopySubresourceRegion(
                    dst,
                    0,
                    0,
                    row as u32,
                    0,
                    atlas,
                    frame.layer as u32,
                    Some(&region),
                );
                row += count;
            }
            // An idle desktop might not have another Present to submit this copy.
            context.Flush();
        }
        self.pending = true;
        Some(())
    }

    fn read(&mut self, context: &ID3D11DeviceContext, out: &mut Vec<u8>) {
        if !std::mem::take(&mut self.pending) {
            return;
        }
        let Some(texture) = &self.staging else { return };
        let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
        // SAFETY: The staging texture is exactly CURSOR_SIDE rows of R8.
        // Only read initialized texels, never the driver's row padding.
        unsafe {
            if let Err(err) = context.Map(
                texture,
                0,
                D3D11_MAP_READ,
                D3D11_MAP_FLAG_DO_NOT_WAIT.0 as u32,
                Some(&mut mapped),
            ) {
                self.pending = err.code() == DXGI_ERROR_WAS_STILL_DRAWING;
                return;
            }
            let pitch = mapped.RowPitch as usize;
            if !mapped.pData.is_null() && pitch >= CURSOR_SIDE {
                out.reserve(CURSOR_SIDE * CURSOR_SIDE);
                for row in 0..CURSOR_SIDE {
                    let start = mapped.pData.cast::<u8>().add(row * pitch);
                    out.extend_from_slice(slice::from_raw_parts(start, CURSOR_SIDE));
                }
            }
            context.Unmap(texture, 0);
        }
    }
}

fn select_stripes(
    mut next: [Option<Frame>; MAX_STRIPES],
    staged: &BTreeMap<i64, Frame>,
    height: usize,
    stripe_count: usize,
    stride: usize,
    stripes: &[(u8, i64)],
) -> Report<[Option<Frame>; MAX_STRIPES]> {
    if stride == 0
        || !(1..=MAX_STRIPES).contains(&stripe_count)
        || (height.div_ceil(stride) != stripe_count)
        || stripes.is_empty()
        || stripes.len() > stripe_count
    {
        return Err("invalid native video commit");
    }
    let mut seen = 0_u8;
    for (index, &(stripe, token)) in stripes.iter().enumerate() {
        let slot = usize::from(stripe);
        let frame = staged
            .get(&token)
            .copied()
            .ok_or("unknown native video stripe")?;
        if slot >= stripe_count
            || seen & (1 << slot) != 0
            || stripes[..index].iter().any(|&(_, old)| old == token)
            || frame.rows < stride.min(height - slot * stride)
            || next[slot].is_some_and(|active| active.token >= token)
        {
            return Err("invalid native video commit stripe");
        }
        next[slot] = Some(frame);
        seen |= 1 << slot;
    }
    if next[..stripe_count].iter().any(Option::is_none) {
        return Err("native video requires a complete first picture");
    }
    Ok(next)
}

fn plane_rows(kind: NativeFormat, rows: usize) -> usize {
    match kind {
        NativeFormat::Hevc444 => 3 * rows,
        NativeFormat::Avc420 => 3 * rows / 2,
    }
}

fn surface_regions(
    kind: NativeFormat,
    geometry: Geometry,
) -> impl Iterator<Item = (usize, usize, usize)> {
    let rows = usize::from(geometry.height);
    let coded = geometry.coded_height as usize;
    let top = geometry.top;
    let nv12 = kind == NativeFormat::Avc420;
    let full = top == 0 && rows == coded;
    let planes = if full {
        1
    } else if nv12 {
        2
    } else {
        3
    };
    (0..planes).map(move |plane| {
        if full {
            (0, 0, plane_rows(kind, rows))
        } else if nv12 && plane == 1 {
            (coded + top / 2, rows, rows / 2)
        } else {
            (plane * coded + top, plane * rows, rows)
        }
    })
}

pub(super) struct Presenter {
    kind: NativeFormat,
    window: Arc<WindowSurface>,
    generation: u64,
    peer: PresentationPeer,
    api: Option<Interop>,
    context: ID3D11DeviceContext,
    visuals: Visuals,
    chain: IDXGISwapChain1,
    target: Option<ID3D11RenderTargetView>,
    constants: ID3D11Buffer,
    atlas: Atlas,
    placement: Option<Placement>,
    regions_visible: bool,
    color: Option<[u8; 4]>,
    color_policy: display_color::Policy,
    wide_white: Option<f32>,
    check_color_at: Instant,
    width: u16,
    height: u16,
    stripes: usize,
    stride: Option<u16>,
    active: [Option<Frame>; MAX_STRIPES],
    staged: BTreeMap<i64, Frame>,
    pub(super) damaged: bool,
    #[cfg(feature = "qa")]
    references: std::ops::Range<u64>,
    cursor: CursorReadback,
    pointer: pointer::Overlay,
}

impl Presenter {
    pub(super) fn new(
        driver: &Driver,
        ordinal: CUdevice,
        target: GpuTarget,
        trace: &mut ColdTrace,
    ) -> Report<Self> {
        Self::with_device(target, trace, Some(driver), |trace| {
            let (api, device, context) = Interop::open(driver, ordinal, trace)?;
            Ok((Some(api), device, context))
        })
    }

    // The composition tree, atlas, clipping, color conversion, sparse row
    // commits and cursor readback are identical for all native decoders.
    fn with_device(
        target: GpuTarget,
        trace: &mut ColdTrace,
        driver: Option<&Driver>,
        open: impl FnOnce(
            &mut ColdTrace,
        ) -> Report<(Option<Interop>, ID3D11Device, ID3D11DeviceContext)>,
    ) -> Report<Self> {
        let GpuTarget {
            kind,
            window,
            peer,
            width,
            height,
            stripes,
            wide,
        } = target;
        let stripes = usize::from(stripes);
        if width == 0
            || u32::from(width) > MAX_WIDTH
            || height == 0
            || u32::from(height) > MAX_HEIGHT
            || !(1..=MAX_STRIPES).contains(&stripes)
        {
            return Err("invalid native video dimensions");
        }
        let color_policy = display_color::Policy::new(window.native, wide);
        let wide_white = color_policy.read(window.hwnd)?;
        trace.point("display-color");
        let (generation, visuals) = window.reserve()?;
        trace.point("dcomp-target");
        let (api, device, context) = open(trace)?;
        trace.point("d3d-device");
        let (chain, target, constants) = init_graphics(
            &device,
            &context,
            width,
            height,
            wide_white.is_some(),
            trace,
        )?;
        trace.point("swap-chain-shader");
        // Allocate encoder-aligned rows from the negotiated extent before
        // advertising ready. A short edge stripe can still arrive first.
        let capacity = usize::from(height).div_ceil(stripes).next_multiple_of(64);
        let layers = initial_layers(atlas_limit(usize::from(width), capacity), stripes)?;
        let atlas = Atlas::new(
            &device,
            api.as_ref(),
            usize::from(width),
            capacity,
            layers,
            kind,
        )?;
        trace.point("atlas-register");
        if let (Some(driver), Some(interop)) = (driver, api.as_ref()) {
            atlas.warm(driver, interop)?;
            trace.point("interop-warm");
        }
        Ok(Self {
            kind,
            window,
            generation,
            peer,
            api,
            context,
            visuals,
            chain,
            target: Some(target),
            constants,
            atlas,
            placement: None,
            regions_visible: false,
            color: None,
            color_policy,
            wide_white,
            check_color_at: Instant::now() + Duration::from_secs(1),
            width,
            height,
            stripes,
            stride: None,
            active: [None; MAX_STRIPES],
            staged: BTreeMap::new(),
            damaged: false,
            #[cfg(feature = "qa")]
            references: 0..0,
            cursor: CursorReadback::default(),
            pointer: pointer::Overlay::default(),
        })
    }

    pub(super) fn place(
        &mut self,
        placement: Option<Placement>,
        perf: &mut PerfTrace,
    ) -> Report<bool> {
        if placement.is_some() || self.color_policy == display_color::Policy::LegacyWide {
            self.check_output_mode(perf)?;
        }
        let window = self.window.clone();
        window.update(|state| {
            if self.generation < state.root.active {
                return Ok(false);
            }
            let changed = self.placement != placement;
            if changed {
                self.regions_visible = if let Some(ref placement) = placement {
                    self.visuals
                        .configure(&self.chain, (self.width, self.height), placement)?
                } else {
                    false
                };
                self.placement = placement;
            }
            state.publish(
                self.generation,
                &self.visuals.root,
                &self.peer,
                self.stride.is_some() && self.regions_visible,
                changed,
                || self.replay_after_attachment(perf),
            )
        })
    }

    fn replay_after_attachment(&self, perf: &mut PerfTrace) -> Report<()> {
        if let Some(stride) = self.stride {
            // The previous Present ran with no visible target for this
            // chain. Submit the retained complete picture after attachment
            // so quiet desktops and panel dismissal require no new media.
            self.render(usize::from(stride), &self.active, perf)?;
        }
        Ok(())
    }

    pub(super) fn check_output_mode(&mut self, perf: &mut PerfTrace) -> Report<()> {
        self.refresh_mode(perf, true)
    }

    fn refresh_mode(&mut self, perf: &mut PerfTrace, replay_visible: bool) -> Report<()> {
        if self.color_policy == display_color::Policy::Sdr {
            return Ok(());
        }
        let now = Instant::now();
        if now < self.check_color_at {
            return Ok(());
        }
        self.check_color_at = now + Duration::from_secs(1);
        let next = perf.time(Phase::DisplayColorRefresh, || {
            self.color_policy.read(self.window.hwnd)
        })?;
        if self.color_policy == display_color::Policy::LegacyWide {
            // Preserve the legacy bridge's fixed scRGB negotiation.
            self.wide_white = next;
            return Ok(());
        }
        self.apply_display(next, perf, replay_visible)
    }

    fn apply_display(
        &mut self,
        next: Option<f32>,
        perf: &mut PerfTrace,
        replay_visible: bool,
    ) -> Report<()> {
        if self.wide_white == next {
            return Ok(());
        }
        if next.is_some() != self.wide_white.is_some() {
            // The flip chain is shared by every clip. Keep that identity,
            // the separate cursor, decoder surfaces, staging tokens, YUV
            // atlas, shader, viewport and reference frames.
            // SAFETY: The only back-buffer reference we own is the RTV.
            // Unbind any indirect context reference, then release that RTV
            // before resizing. Composition chains require explicit extents.
            unsafe {
                let device = self.context.GetDevice().map_err(|_| "display D3D device")?;
                self.context.OMSetRenderTargets(None, None);
                self.target = None;
                self.chain
                    .ResizeBuffers(
                        0,
                        self.width.into(),
                        self.height.into(),
                        output_format(next.is_some()),
                        DXGI_SWAP_CHAIN_FLAG(0),
                    )
                    .map_err(|_| "resize video color buffers")?;
                self.target = Some(output_view(&device, &self.chain, next.is_some())?);
            }
        }
        self.wide_white = next;
        let replay = replay_visible && self.stride.is_some() && self.regions_visible;
        if replay {
            self.replay_after_attachment(perf)?;
        }
        if self.stride.is_some() {
            perf.color_output(next, replay);
        }
        Ok(())
    }

    pub(super) fn release(&mut self, token: i64) {
        self.staged.remove(&token);
    }

    pub(super) fn stage(
        &mut self,
        driver: &Driver,
        decoder: CUvideodecoder,
        info: &CUVIDPARSERDISPINFO,
        geometry: Geometry,
        color: [u8; 4],
        perf: &mut PerfTrace,
    ) -> Report<()> {
        let frame = self.reserve_layer(info.timestamp, geometry.width, geometry.height, color)?;
        self.copy_stripe(
            driver,
            decoder,
            info.picture_index,
            geometry,
            frame.layer,
            perf,
        )?;
        self.color = Some(color);
        self.staged.insert(info.timestamp, frame);
        Ok(())
    }

    #[cfg(feature = "qa")]
    pub(super) fn mark_references(&mut self, range: std::ops::Range<u64>) -> bool {
        if !self.window.native
            || !self.regions_visible
            || self.color.is_none()
            || self.stride.is_none()
            || self.active[..self.stripes].iter().any(Option::is_none)
            || range.is_empty()
            || range.start < self.references.end
            || range.end >= i64::MAX as u64
        {
            return false;
        }
        self.references = range;
        true
    }

    #[cfg(feature = "qa")]
    pub(super) fn reference_only(&self, token: i64) -> bool {
        token > 0 && self.references.contains(&(token as u64 - 1))
    }

    pub(super) fn validate_layer(
        &self,
        token: i64,
        width: u16,
        height: u16,
        color: [u8; 4],
    ) -> Report<usize> {
        display_color::presentation_tags(
            color,
            self.color,
            self.window.native && self.kind == NativeFormat::Hevc444,
        )?;
        let rows = usize::from(height);
        if width < self.width || rows == 0 || self.staged.contains_key(&token) {
            return Err("invalid native video stripe");
        }
        if rows > self.atlas.rows {
            return Err("invalid native video surface layout");
        }
        Ok(rows)
    }

    fn reserve_layer(
        &mut self,
        token: i64,
        width: u16,
        height: u16,
        color: [u8; 4],
    ) -> Report<Frame> {
        let rows = self.validate_layer(token, width, height, color)?;
        let atlas = &self.atlas;
        let used = self
            .staged
            .values()
            .chain(self.active.iter().flatten())
            .fold(0_u32, |mask, frame| mask | (1 << frame.layer));
        let layer = used.trailing_ones() as usize;
        if layer >= atlas.layers {
            self.grow_atlas()?;
        }
        Ok(Frame { token, layer, rows })
    }

    pub(super) fn commit(
        &mut self,
        stripe_rows: u16,
        stripes: &[(u8, i64)],
        perf: &mut PerfTrace,
    ) -> Report<()> {
        // The fresh picture below replaces any need to replay the old one.
        self.refresh_mode(perf, false)?;
        let stride = usize::from(stripe_rows);
        if self.stride.is_some_and(|old| old != stripe_rows) {
            return Err("changed native video stripe stride");
        }
        let next = select_stripes(
            self.active,
            &self.staged,
            usize::from(self.height),
            self.stripes,
            stride,
            stripes,
        )?;
        self.render(stride, &next, perf)?;
        if self.stride.is_none() {
            perf.color_output(self.wide_white, false);
        }
        self.active = next;
        // Active layers are pinned by self.active. A successful commit
        // consumes the staging tokens in the same FIFO command, so there
        // is no round trip or separate release message for visible stripes.
        for &(_, token) in stripes {
            self.staged.remove(&token);
        }
        let first = self.stride.replace(stripe_rows).is_none();
        if first && self.regions_visible {
            self.window.update(|state| {
                state.publish(
                    self.generation,
                    &self.visuals.root,
                    &self.peer,
                    true,
                    false,
                    || self.replay_after_attachment(perf),
                )
            })?;
        }
        Ok(())
    }

    pub(super) fn copy_cursor(&mut self, x: u16, y: u16) {
        self.cursor.pending = false;
        let (x, y) = (usize::from(x), usize::from(y));
        if !self.regions_visible
            || x + CURSOR_SIDE > self.width.into()
            || y + CURSOR_SIDE > self.height.into()
        {
            return;
        }
        if let Some(stride) = self.stride {
            self.cursor.copy(
                &self.context,
                &self.atlas.texture,
                &self.active,
                usize::from(stride),
                (x, y),
            );
        }
    }

    pub(super) fn read_cursor(&mut self, reply: &mut Vec<u8>) {
        self.cursor.read(&self.context, reply);
    }

    fn grow_atlas(&mut self) -> Report<()> {
        let width = usize::from(self.width);
        let old = &self.atlas;
        let limit = atlas_limit(width, old.rows);
        if old.layers >= limit {
            return Err("native video surface pool exhausted");
        }
        // SAFETY: Both arrays belong to this worker and device and have
        // identical single-mip slices. All previous interop maps ended and
        // the shader view is unbound after each draw. The next CUDA map
        // orders these D3D copies before staging the incoming stripe.
        unsafe {
            let device = self
                .context
                .GetDevice()
                .map_err(|_| "native video device")?;
            let next = Atlas::new(
                &device,
                self.api.as_ref(),
                width,
                old.rows,
                limit,
                self.kind,
            )?;
            for index in 0..old.layers as u32 {
                self.context.CopySubresourceRegion(
                    &next.texture,
                    index,
                    0,
                    0,
                    0,
                    &old.texture,
                    index,
                    None,
                );
            }
            self.atlas = next;
        }
        Ok(())
    }

    fn copy_stripe(
        &mut self,
        driver: &Driver,
        decoder: CUvideodecoder,
        index: c_int,
        geometry: Geometry,
        layer: usize,
        perf: &mut PerfTrace,
    ) -> Report<()> {
        let atlas = &self.atlas;
        let width = usize::from(self.width);
        // SAFETY: The valid decoder surface is mapped through the same
        // CUDA context. A registered texture is CUDA-owned until unmap.
        unsafe {
            let mut params: CUVIDPROCPARAMS = std::mem::zeroed();
            params.progressive_frame = 1;
            let (mut device, mut pitch) = (0, 0);
            check(
                perf.time(Phase::NvdecMap, || {
                    (driver.map)(decoder, index, &mut device, &mut pitch, &mut params)
                }),
                "map native video surface",
            )?;
            let mut damaged = false;
            let copied = (|| {
                let mut status: CUVIDGETDECODESTATUS = std::mem::zeroed();
                check(
                    perf.time(Phase::NvdecStatus, || {
                        (driver.status)(decoder, index, &mut status)
                    }),
                    "native video decode status",
                )?;
                if device == 0 || pitch < geometry.coded_width {
                    return Err("invalid NVDEC surface");
                }
                // Only a QA build can discard one known-good surface. Count
                // across decoders so that a fallback cannot reinject the fault.
                #[cfg(feature = "qa")]
                if status.decodeStatus == cuvidDecodeStatus::SUCCESS {
                    use std::sync::atomic::{AtomicU32, Ordering};
                    static REJECT: OnceLock<Option<u32>> = OnceLock::new();
                    static COUNT: AtomicU32 = AtomicU32::new(0);
                    if let Some(target) = REJECT
                        .get_or_init(|| std::env::var("HU_QA_REJECT_PICTURE").ok()?.parse().ok())
                        && COUNT.fetch_add(1, Ordering::Relaxed).checked_add(1) == Some(*target)
                    {
                        status.decodeStatus = cuvidDecodeStatus::ERROR_CONCEALED;
                    }
                }
                if status.decodeStatus != cuvidDecodeStatus::SUCCESS {
                    damaged = matches!(
                        status.decodeStatus,
                        cuvidDecodeStatus::ERROR_CONCEALED | cuvidDecodeStatus::ERROR
                    );
                    return Err("NVDEC rejected or concealed a native video picture");
                }
                let api = self.api.as_ref().ok_or("missing CUDA interop")?;
                atlas.with_array(api, layer, perf, |array, perf| {
                    // A cropped NV12 picture has a half-height interleaved UV
                    // plane. A full coded raster needs just one device copy.
                    for (src_y, dst_y, count) in surface_regions(self.kind, geometry) {
                        let copy = CUDA_MEMCPY2D_st {
                            srcXInBytes: geometry.left,
                            srcY: src_y,
                            srcMemoryType: CUmemorytype::CU_MEMORYTYPE_DEVICE,
                            srcHost: ptr::null(),
                            srcDevice: device,
                            srcArray: ptr::null_mut(),
                            srcPitch: pitch as usize,
                            dstXInBytes: 0,
                            dstY: dst_y,
                            dstMemoryType: CUmemorytype::CU_MEMORYTYPE_ARRAY,
                            dstHost: ptr::null_mut(),
                            dstDevice: 0,
                            dstArray: array,
                            dstPitch: 0,
                            WidthInBytes: width,
                            Height: count,
                        };
                        check(
                            perf.time(Phase::CudaCopy2d, || (driver.copy_2d)(&copy)),
                            "copy native video to D3D11",
                        )?;
                    }
                    Ok(())
                })
            })();
            let unmapped = perf.time(Phase::NvdecUnmap, || (driver.unmap)(decoder, device));
            // A device or mapping failure must never enter picture-only recovery.
            check(unmapped, "unmap native video surface")?;
            self.damaged = damaged;
            copied
        }
    }

    fn render(
        &self,
        stride: usize,
        active: &[Option<Frame>; MAX_STRIPES],
        perf: &mut PerfTrace,
    ) -> Report<()> {
        let atlas = &self.atlas;
        let color = display_color::presentation_tags(
            self.color.ok_or("missing native video color")?,
            None,
            self.window.native && self.kind == NativeFormat::Hevc444,
        )?;
        let mut constants = [0_u32; 16];
        constants[..7].copy_from_slice(&[
            stride as u32,
            color[3] as u32,
            color[2] as u32,
            color[0] as u32,
            color[1] as u32,
            self.wide_white.is_some() as u32,
            self.wide_white.unwrap_or(1.0).to_bits(),
        ]);
        if self.kind == NativeFormat::Avc420 {
            constants[7] = u32::from(self.width).next_multiple_of(2);
        }
        for (index, frame) in active.iter().enumerate() {
            if let Some(frame) = frame {
                constants[8 + index] = frame.layer as u32;
                constants[12 + index] = frame.rows as u32;
            }
        }
        let target = self.target.as_ref().ok_or("missing native video target")?;
        perf.time(Phase::D3dDraw, || {
            draw_picture(
                &self.context,
                &self.constants,
                &constants,
                &atlas.view,
                target,
            )
        });
        // SAFETY: The worker owns its chain and submitted the final draw.
        perf.time(Phase::D3dPresent, || unsafe {
            self.chain.Present(0, DXGI_PRESENT(0))
        })
        .ok()
        .map_err(|_| "native video present")?;
        #[cfg(feature = "qa")]
        perf.submitted(active.map(|entry| entry.map_or(0, |frame| frame.token)));
        #[cfg(feature = "qa")]
        perf.dxgi_presentation(|| {
            let media = self.chain.cast::<IDXGISwapChainMedia>().ok()?;
            let mut stats = DXGI_FRAME_STATISTICS_MEDIA::default();
            // SAFETY: The chain is owned by this worker, and stats is a
            // writable SDK structure. This does not read media pixels.
            unsafe { media.GetFrameStatisticsMedia(&mut stats) }.ok()?;
            Some((stats.PresentCount, stats.CompositionMode.0))
        });
        Ok(())
    }
}

impl Drop for Presenter {
    fn drop(&mut self) {
        PresentationLifetime::revoke(&self.peer.socket);
        let _ = self.window.update(|state| {
            state.publish(
                self.generation,
                &self.visuals.root,
                &self.peer,
                false,
                false,
                || Ok(()),
            )
        });
        // SAFETY: Release immediate-context bindings before the CUDA
        // registered texture drops. The window may already have closed.
        unsafe {
            self.context.ClearState();
            self.context.Flush();
        }
    }
}

fn init_graphics(
    device: &ID3D11Device,
    context: &ID3D11DeviceContext,
    width: u16,
    height: u16,
    wide: bool,
    trace: &mut ColdTrace,
) -> Report<(IDXGISwapChain1, ID3D11RenderTargetView, ID3D11Buffer)> {
    // SAFETY: The swap chain is attached only as a DirectComposition
    // bitmap, with one render context and fixed media dimensions.
    unsafe {
        let dxgi: IDXGIDevice = device.cast().map_err(|_| "DXGI native video device")?;
        let adapter = dxgi.GetAdapter().map_err(|_| "DXGI native video adapter")?;
        let factory: IDXGIFactory2 = adapter
            .GetParent()
            .map_err(|_| "DXGI native video factory")?;
        trace.point("swap-factory");
        let chain = factory
            .CreateSwapChainForComposition(
                device,
                &DXGI_SWAP_CHAIN_DESC1 {
                    Width: u32::from(width),
                    Height: u32::from(height),
                    Format: output_format(wide),
                    SampleDesc: DXGI_SAMPLE_DESC {
                        Count: 1,
                        Quality: 0,
                    },
                    BufferUsage: DXGI_USAGE_RENDER_TARGET_OUTPUT,
                    // Active YUV layers retain the complete image for replay.
                    // Keep one presenting and one writable RGB back buffer.
                    BufferCount: 2,
                    Scaling: DXGI_SCALING_STRETCH,
                    SwapEffect: DXGI_SWAP_EFFECT_FLIP_SEQUENTIAL,
                    AlphaMode: DXGI_ALPHA_MODE_IGNORE,
                    ..Default::default()
                },
                None::<&IDXGIOutput>,
            )
            .map_err(|_| "DXGI native video swap chain")?;
        trace.point("swap-chain");
        let target = output_view(device, &chain, wide)?;
        trace.point("swap-output");
        Ok((
            chain,
            target,
            install_shader(device, context, width, height, trace)?,
        ))
    }
}

fn output_format(wide: bool) -> DXGI_FORMAT {
    if wide {
        DXGI_FORMAT_R16G16B16A16_FLOAT
    } else {
        DXGI_FORMAT_R8G8B8A8_UNORM
    }
}

fn output_view(
    device: &ID3D11Device,
    chain: &IDXGISwapChain1,
    wide: bool,
) -> Report<ID3D11RenderTargetView> {
    // SAFETY: The chain and its buffer are on the worker's D3D device.
    unsafe {
        let space = if wide {
            DXGI_COLOR_SPACE_RGB_FULL_G10_NONE_P709
        } else {
            DXGI_COLOR_SPACE_RGB_FULL_G22_NONE_P709
        };
        let tagged = chain.cast::<IDXGISwapChain3>().ok().filter(|chain| {
            chain.CheckColorSpaceSupport(space).is_ok_and(|flags| {
                flags & DXGI_SWAP_CHAIN_COLOR_SPACE_SUPPORT_FLAG_PRESENT.0 as u32 != 0
            })
        });
        if let Some(chain3) = tagged {
            chain3
                .SetColorSpace1(space)
                .map_err(|_| "DXGI native video color space")?;
        } else if wide {
            return Err("DXGI scRGB swap chain is unavailable");
        }
        let frame: ID3D11Texture2D = chain.GetBuffer(0).map_err(|_| "native video swap buffer")?;
        let mut target = None;
        device
            .CreateRenderTargetView(&frame, None, Some(&mut target))
            .map_err(|_| "native video render target")?;
        target.ok_or("missing native video render target")
    }
}

fn install_shader(
    device: &ID3D11Device,
    context: &ID3D11DeviceContext,
    width: u16,
    height: u16,
    trace: &mut ColdTrace,
) -> Report<ID3D11Buffer> {
    let (mut constants, mut vertex, mut pixel) = (None, None, None);
    // SAFETY: The owned context and initialized descriptors have the same D3D device.
    unsafe {
        device
            .CreateBuffer(
                &D3D11_BUFFER_DESC {
                    ByteWidth: size_of_val(&[0_u32; 16]) as u32,
                    Usage: D3D11_USAGE_DEFAULT,
                    BindFlags: D3D11_BIND_CONSTANT_BUFFER.0 as u32,
                    ..Default::default()
                },
                None,
                Some(&mut constants),
            )
            .map_err(|_| "native video shader constants")?;
        trace.point("shader-buffer");
        let vs = compile(s!("vertex"), s!("vs_5_0"))?;
        trace.point("shader-vertex");
        let ps = compile(s!("color"), s!("ps_5_0"))?;
        trace.point("shader-pixel");
        device
            .CreateVertexShader(blob_bytes(&vs), None, Some(&mut vertex))
            .map_err(|_| "native video vertex shader")?;
        device
            .CreatePixelShader(blob_bytes(&ps), None, Some(&mut pixel))
            .map_err(|_| "native video pixel shader")?;
        context.VSSetShader(vertex.as_ref(), None);
        context.PSSetShader(pixel.as_ref(), None);
        context.IASetPrimitiveTopology(D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST);
        context.RSSetViewports(Some(&[D3D11_VIEWPORT {
            Width: f32::from(width),
            Height: f32::from(height),
            MinDepth: 0.0,
            MaxDepth: 1.0,
            ..Default::default()
        }]));
    }
    constants.ok_or("missing native video constants")
}

fn draw_picture(
    context: &ID3D11DeviceContext,
    constants: &ID3D11Buffer,
    upload: &[u32; 16],
    pixels: &ID3D11ShaderResourceView,
    target: &ID3D11RenderTargetView,
) {
    // SAFETY: The context exclusively holds its input/output bindings on
    // the decoder worker. The caller owns the input texture for D3D use.
    unsafe {
        context.UpdateSubresource(constants, 0, None, upload.as_ptr().cast(), 0, 0);
        context.PSSetConstantBuffers(0, Some(&[Some(constants.clone())]));
        context.PSSetShaderResources(0, Some(&[Some(pixels.clone())]));
        context.OMSetRenderTargets(Some(&[Some(target.clone())]), None);
        context.Draw(3, 0);
        context.PSSetShaderResources(0, Some(&[None]));
    }
}

#[cfg(test)]
#[path = "avc_native/display_test.rs"]
mod display_test;

#[cfg(test)]
mod tests {
    use super::*;

    pub(super) fn half(value: u16) -> f32 {
        let sign = if value & 0x8000 != 0 { -1.0 } else { 1.0 };
        let exponent = i32::from((value >> 10) & 31);
        let fraction = f32::from(value & 1023) / 1024.0;
        assert_ne!(exponent, 31, "non-finite shader output");
        if exponent == 0 {
            return sign * fraction * 2_f32.powi(-14);
        }
        sign * (1.0 + fraction) * 2_f32.powi(exponent - 15)
    }

    #[test]
    #[ignore = "requires a local Direct3D hardware device"]
    fn cursor_readback_crosses_active_stripes_without_chroma_or_padding() {
        use windows::Win32::Graphics::Direct3D::D3D_DRIVER_TYPE_HARDWARE;
        // SAFETY: The test owns the device, immediate context and all the
        // source bytes. Each plane contains exactly 128 rows of 96 bytes.
        unsafe {
            let (mut device, mut context) = (None, None);
            D3D11CreateDevice(
                None::<&IDXGIAdapter>,
                D3D_DRIVER_TYPE_HARDWARE,
                Default::default(),
                D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                None,
                D3D11_SDK_VERSION,
                Some(&mut device),
                None,
                Some(&mut context),
            )
            .unwrap();
            let (device, context) = (device.unwrap(), context.unwrap());
            let mut texture = None;
            let desc = D3D11_TEXTURE2D_DESC {
                Width: 96,
                Height: 128,
                MipLevels: 1,
                ArraySize: 2,
                Format: DXGI_FORMAT_R8_UNORM,
                SampleDesc: DXGI_SAMPLE_DESC {
                    Count: 1,
                    Quality: 0,
                },
                Usage: D3D11_USAGE_DEFAULT,
                BindFlags: D3D11_BIND_SHADER_RESOURCE.0 as u32,
                ..Default::default()
            };
            let arrays = [vec![63_u8; 96 * 128], vec![177_u8; 96 * 128]];
            let sources = arrays.each_ref().map(|data| D3D11_SUBRESOURCE_DATA {
                pSysMem: data.as_ptr().cast(),
                SysMemPitch: 96,
                SysMemSlicePitch: 0,
            });
            device
                .CreateTexture2D(&desc, Some(sources.as_ptr()), Some(&mut texture))
                .unwrap();
            let src = texture.unwrap();
            let layers = [1, 0].map(|layer| {
                Some(Frame {
                    token: 1,
                    layer,
                    rows: 64,
                })
            });
            let mut patch = CursorReadback::default();
            let mut data = vec![];
            patch.copy(&context, &src, &layers, 64, (10, 39)).unwrap();
            for _ in 0..4 {
                std::thread::sleep(Duration::from_millis(16));
                patch.read(&context, &mut data);
                if !data.is_empty() {
                    break;
                }
            }
            assert_eq!(data.len(), 4096);
            assert!(data[..25 * 64].iter().all(|v| *v == 177));
            assert!(data[25 * 64..].iter().all(|v| *v == 63));
            data.clear();
            assert!(patch.copy(&context, &src, &layers, 64, (12, 76)).is_none());
            patch.read(&context, &mut data);
            assert!(data.is_empty());
        }
    }

    #[test]
    fn placement_exposes_every_pixel_except_panels_and_outside_viewport() {
        let placement = Placement {
            image: [-2, 2, 26, 18],
            clip: [0, 3, 20, 16],
            exclusions: vec![[0, 3, 20, 3], [14, 5, 6, 9], [10, 8, 8, 4]],
            rounded_menu: None,
        };
        let rects = placement.regions().unwrap();
        assert!(!rects.is_empty());
        let includes =
            |rect: Bounds, x, y| x >= rect.x && x < rect.right && y >= rect.y && y < rect.bottom;
        let exclusions: Vec<_> = placement
            .exclusions
            .iter()
            .map(|rect| Bounds::from_rect(*rect).unwrap())
            .collect();
        for x in -2..24 {
            for y in 2..20 {
                let uncovered = (0..20).contains(&x)
                    && (3..19).contains(&y)
                    && !exclusions.iter().any(|&rect| includes(rect, x, y));
                assert_eq!(
                    rects.iter().filter(|&&rect| includes(rect, x, y)).count(),
                    usize::from(uncovered)
                );
            }
        }
    }

    #[test]
    fn rounded_menu_keeps_video_at_partial_pixels_and_other_controls_opaque() {
        for dpr in [1.25, 1.5, 2.0] {
            let shape = [32.25, 20.5, 72.75, 74.5, 7.0]
                .map(|value| (value * dpr * SUBPIXEL).round() as i32);
            let rounded = RoundedExclusion::new(shape[..4].try_into().unwrap(), shape[4]).unwrap();
            let placement = Placement {
                image: [0, 0, 200, 180],
                clip: [0, 0, 200, 180],
                exclusions: vec![[0, 0, 200, 15], [17, 38, 60, 12]],
                rounded_menu: Some(rounded),
            };
            let regions = placement.regions().unwrap();
            let [left, top, right, bottom] = rounded.physical_edges();
            let radius = f64::from(rounded.radius) / SUBPIXEL;
            for y in 0..180 {
                for x in 0..200 {
                    let written = regions
                        .iter()
                        .filter(|r| x >= r.x && x < r.right && y >= r.y && y < r.bottom)
                        .count();
                    let opaque = [x, x + 1].into_iter().all(|x| {
                        [y, y + 1].into_iter().all(|y| {
                            let (x, y) = (f64::from(x), f64::from(y));
                            let cx = x.clamp(left + radius, right - radius);
                            let cy = y.clamp(top + radius, bottom - radius);
                            (x - cx).hypot(y - cy) <= radius + 1e-9
                        })
                    });
                    let ordinary = y < 15 || ((17..77).contains(&x) && (38..50).contains(&y));
                    assert_eq!(written, usize::from(!opaque && !ordinary), "{dpr} {x} {y}");
                }
            }
        }
    }

    #[test]
    fn rounded_menu_does_not_consume_rectangular_exclusion_budget() {
        let placement = Placement {
            image: [0, 0, 1000, 720],
            clip: [0, 0, 1000, 720],
            exclusions: (0..MAX_EXCLUSIONS)
                .map(|i| [0, i as i32 * 50, 1000, 2])
                .collect(),
            rounded_menu: Some(
                RoundedExclusion::new([301, 26, 640, 610].map(|n| n * 256), 56 * 256).unwrap(),
            ),
        };
        let regions = placement.regions().unwrap();
        let visible = |x, y| {
            regions
                .iter()
                .any(|r| x >= r.x && x < r.right && y >= r.y && y < r.bottom)
        };
        assert!(visible(301, 26));
        assert!(!visible(320, 50));
        assert!(!visible(500, 192));
        assert!(visible(900, 619));
        assert!((1..=MAX_ROUNDED_REGIONS).contains(&regions.len()));
    }

    #[test]
    fn stale_presenter_never_changes_a_replacement_window_root() {
        assert_eq!(
            root_change(1, true, 2, true, true),
            RootChange::Attach { first: true }
        );
        assert_eq!(root_change(1, true, 2, false, true), RootChange::Unchanged);
        assert_eq!(root_change(2, true, 1, true, true), RootChange::Unchanged);
        assert_eq!(root_change(2, true, 1, false, false), RootChange::Unchanged);
        assert_eq!(root_change(2, true, 2, false, false), RootChange::Detach);
        assert_eq!(root_change(2, true, 2, true, true), RootChange::Reclip);
        assert_eq!(
            root_change(2, false, 2, true, true),
            RootChange::Attach { first: false }
        );
        assert_eq!(root_change(0, false, 1, false, true), RootChange::Unchanged);
    }

    #[test]
    fn failed_replacement_restores_the_live_visible_root() {
        let window = WindowSurface::new(0);
        let _media = window.begin_media().unwrap();
        let previous = window.peer();
        let replacement = window.peer();
        for failure in ["attach commit", "attach wait", "first replay"] {
            let mut roots = RootState {
                active: 1,
                attached: Some(("old", previous.clone())),
            };
            let mut restored = Vec::new();
            assert_eq!(
                roots.finish_attach(
                    2,
                    "new",
                    &replacement,
                    || Err(failure),
                    |root| {
                        restored.push(root.copied());
                        Ok(())
                    }
                ),
                Err(failure)
            );
            assert_eq!(restored, [Some("old")]);
            assert_eq!(roots.active, 1);
            assert_eq!(roots.attached.map(|(root, _)| root), Some("old"));
            assert_eq!(root_change(1, true, 2, false, false), RootChange::Unchanged);
        }
    }

    #[test]
    fn failed_replacement_never_restores_a_hidden_or_closed_root() {
        for condition in [
            "hidden",
            "no media",
            "navigation",
            "media ended",
            "new media",
            "unrelated live media",
            "old socket closed",
            "new socket closed",
        ] {
            let window = WindowSurface::new(0);
            let unrelated_window = WindowSurface::new(0);
            let mut media = (condition != "no media").then(|| window.begin_media().unwrap());
            let _unrelated_media = unrelated_window.begin_media().unwrap();
            let previous = window.peer();
            let mut replacement = window.peer();
            match condition {
                "navigation" => window.navigating(),
                "media ended" => drop(media.take()),
                "new media" => {
                    media = window.begin_media();
                    replacement = window.peer();
                }
                "unrelated live media" => replacement = unrelated_window.peer(),
                "old socket closed" => drop(previous.socket_lifetime()),
                "new socket closed" => drop(replacement.socket_lifetime()),
                _ => {}
            }
            let mut roots = RootState {
                active: 1,
                attached: (condition != "hidden").then_some(("old", previous)),
            };
            let mut restored = Vec::new();
            assert_eq!(
                roots.finish_attach(
                    2,
                    "new",
                    &replacement,
                    || Err("failed"),
                    |root| {
                        restored.push(root.copied());
                        Ok(())
                    }
                ),
                Err("failed")
            );
            assert_eq!(restored, [None], "{condition}");
            assert_eq!(roots.active, 2);
            assert!(roots.attached.is_none());
            drop(media);
        }
    }

    #[test]
    fn successful_replacement_fences_off_old_root_and_failed_cleanup_can_retry() {
        let window = WindowSurface::new(0);
        let _media = window.begin_media().unwrap();
        let new = window.peer();
        let mut roots = RootState {
            active: 1,
            attached: Some(("old", window.peer())),
        };
        assert_eq!(
            roots.finish_attach(2, "new", &new, || Ok(()), |_| panic!("unexpected rollback")),
            Ok(())
        );
        assert_eq!(
            root_change(roots.active, true, 1, true, true),
            RootChange::Unchanged
        );
        let mut replacements = Vec::new();
        assert_eq!(
            roots.finish_attach(
                3,
                "failed",
                &window.peer(),
                || Err("replay"),
                |root| {
                    replacements.push(root.copied());
                    Err("restore/clear failed")
                }
            ),
            Err("replay")
        );
        assert_eq!(replacements, [Some("new"), None]);
        assert_eq!(
            root_change(roots.active, roots.attached.is_some(), 3, false, false),
            RootChange::Detach
        );
    }

    #[test]
    fn atlas_reserves_three_captures_and_retains_the_burst_limit() {
        let limit = atlas_limit(3840, 576);
        assert_eq!(limit, 20);
        assert_eq!(initial_layers(limit, 4), Ok(12));
        assert_eq!(initial_layers(24, 1), Ok(3));
        assert_eq!(initial_layers(16, 4), Ok(12));
        assert!(initial_layers(15, 4).is_err());
        for stripes in 1..=MAX_STRIPES {
            let rows = (MAX_HEIGHT as usize).div_ceil(stripes).next_multiple_of(64);
            let limit = atlas_limit(MAX_WIDTH as usize, rows);
            assert!(initial_layers(limit, stripes).is_ok(), "stripes={stripes}");
        }
        assert_eq!(atlas_limit(1280, 192), MAX_LAYERS);
    }

    #[test]
    fn presentation_transfers_only_the_selected_decoder_planes() {
        let raster = Geometry {
            coded_width: 3840,
            coded_height: 544,
            left: 0,
            top: 0,
            width: 3840,
            height: 544,
        };
        let crop = Geometry {
            top: 2,
            height: 528,
            ..raster
        };
        let copies = |kind, geometry| surface_regions(kind, geometry).collect::<Vec<_>>();
        assert_eq!(copies(NativeFormat::Hevc444, raster), [(0, 0, 1632)]);
        assert_eq!(copies(NativeFormat::Avc420, raster), [(0, 0, 816)]);
        assert_eq!(
            copies(NativeFormat::Hevc444, crop),
            [(2, 0, 528), (546, 528, 528), (1090, 1056, 528)]
        );
        assert_eq!(
            copies(NativeFormat::Avc420, crop),
            [(2, 0, 528), (545, 528, 264)]
        );
    }

    #[test]
    fn nv12_copy_stays_inside_both_surfaces_for_even_conformance_crops() {
        for (coded, top, height) in [
            (16, 0, 2),
            (544, 16, 528),
            (544, 0, 528),
            (544, 0, 544),
            (2304, 2, 2302),
        ] {
            let geometry = Geometry {
                coded_width: 3840,
                coded_height: coded as u32,
                left: 0,
                top,
                width: 3840,
                height: height as u16,
            };
            let mut written = 0;
            for (src, dst, rows) in surface_regions(NativeFormat::Avc420, geometry) {
                assert!(src + rows <= coded * 3 / 2);
                assert_eq!(dst, written);
                written += rows;
            }
            assert_eq!(written, height * 3 / 2);
        }
    }

    #[test]
    fn four_stripes_accept_a_short_bottom_first_and_retain_it_on_sparse_commit() {
        for (height, stride, bottom) in [(2160, 544, 528), (2100, 528, 516)] {
            let frames = [
                (1, bottom),
                (2, stride),
                (3, stride),
                (4, stride),
                (5, stride),
                (6, bottom),
            ];
            let staged = frames
                .into_iter()
                .enumerate()
                .map(|(layer, (token, rows))| (token, Frame { token, layer, rows }))
                .collect();
            let original = select_stripes(
                [None; 4],
                &staged,
                height,
                4,
                stride,
                &[(3, 1), (0, 2), (1, 3), (2, 4)],
            )
            .unwrap();
            assert_eq!(original.map(|frame| frame.unwrap().token), [2, 3, 4, 1]);
            assert_eq!(original[3].unwrap().rows, bottom);
            let next = select_stripes(original, &staged, height, 4, stride, &[(1, 5)]).unwrap();
            assert_eq!(next.map(|frame| frame.unwrap().token), [2, 5, 4, 1]);
            assert!(select_stripes(next, &staged, height, 4, stride, &[(0, 6)]).is_err());
            assert!(select_stripes(original, &staged, height, 4, stride, &[(4, 5)]).is_err());
            assert!(select_stripes([None; 4], &staged, height, 4, stride, &[(1, 5)]).is_err());
        }
    }

    #[test]
    #[ignore = "requires a local Direct3D hardware device"]
    fn shader_bounds_sdr_source_p3_before_retaining_wide_scrgb_in_real_fp16_texture() {
        use windows::Win32::Graphics::Direct3D::D3D_DRIVER_TYPE_HARDWARE;

        // SAFETY: This isolated test owns its hardware device and all
        // tiny initialized synthetic textures, with no window or source.
        unsafe {
            let (mut device, mut context) = (None, None);
            D3D11CreateDevice(
                None::<&IDXGIAdapter>,
                D3D_DRIVER_TYPE_HARDWARE,
                Default::default(),
                D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                None,
                D3D11_SDK_VERSION,
                Some(&mut device),
                None,
                Some(&mut context),
            )
            .unwrap();
            let (device, context) = (device.unwrap(), context.unwrap());
            let (mut source, mut view, mut target, mut target_view, mut staging) =
                (None, None, None, None, None);
            // Full-range BT.709 matrix values for Display-P3 red, cyan,
            // neutral gray and an actual decoded comb sample with B'=1.04829.
            let bytes = [54_u8, 201, 128, 130, 99, 157, 128, 202, 255, 1, 128, 53];
            let atlas = D3D11_TEXTURE2D_DESC {
                Width: 4,
                Height: 3,
                MipLevels: 1,
                ArraySize: 2,
                Format: DXGI_FORMAT_R8_UNORM,
                SampleDesc: DXGI_SAMPLE_DESC {
                    Count: 1,
                    Quality: 0,
                },
                Usage: D3D11_USAGE_DEFAULT,
                BindFlags: D3D11_BIND_SHADER_RESOURCE.0 as u32,
                ..Default::default()
            };
            let source_data = [D3D11_SUBRESOURCE_DATA {
                pSysMem: bytes.as_ptr().cast(),
                SysMemPitch: 4,
                SysMemSlicePitch: 12,
            }; 2];
            device
                .CreateTexture2D(&atlas, Some(source_data.as_ptr()), Some(&mut source))
                .unwrap();
            device
                .CreateShaderResourceView(source.as_ref().unwrap(), None, Some(&mut view))
                .unwrap();
            let texture = D3D11_TEXTURE2D_DESC {
                Height: 1,
                ArraySize: 1,
                Format: DXGI_FORMAT_R16G16B16A16_FLOAT,
                BindFlags: D3D11_BIND_RENDER_TARGET.0 as u32,
                ..atlas
            };
            device
                .CreateTexture2D(&texture, None, Some(&mut target))
                .unwrap();
            device
                .CreateRenderTargetView(target.as_ref().unwrap(), None, Some(&mut target_view))
                .unwrap();
            device
                .CreateTexture2D(
                    &D3D11_TEXTURE2D_DESC {
                        Usage: D3D11_USAGE_STAGING,
                        BindFlags: 0,
                        CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
                        ..texture
                    },
                    None,
                    Some(&mut staging),
                )
                .unwrap();
            let buffer =
                install_shader(&device, &context, 4, 1, &mut ColdTrace::new(false)).unwrap();
            let constants = [
                1,
                1,
                1,
                12,
                13,
                1,
                3.25_f32.to_bits(),
                0,
                0,
                0,
                0,
                0,
                1,
                0,
                0,
                0,
            ];
            draw_picture(
                &context,
                &buffer,
                &constants,
                view.as_ref().unwrap(),
                target_view.as_ref().unwrap(),
            );
            context.OMSetRenderTargets(None, None);
            let staging = staging.unwrap();
            context.CopyResource(&staging, target.as_ref().unwrap());
            let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
            context
                .Map(&staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped))
                .unwrap();
            assert!(mapped.RowPitch >= 32 && !mapped.pData.is_null());
            let pixels: Vec<_> = slice::from_raw_parts(mapped.pData.cast::<u16>(), 16)
                .iter()
                .map(|&value| half(value))
                .collect();
            context.Unmap(&staging, 0);
            println!("scRGB FP16 at 3.25 white (P3 red, cyan, gray, decoded comb): {pixels:?}");
            // Independent software YUV→bounded P3→scRGB conversion at the
            // test display's 260-nit SDR white. The last sample's extended
            // model would give blue 3.8945; bounded source gives 3.4902.
            for (actual, expected) in pixels.into_iter().zip([
                3.94531, -0.13550, -0.06305, 1.0, -0.72998, 3.38672, 3.30859, 1.0, 0.70166,
                0.70166, 0.70166, 1.0, -0.21252, 1.05176, 3.49023, 1.0,
            ]) {
                assert!(
                    (actual - expected).abs() < 0.003,
                    "{actual} versus {expected}"
                );
            }

            // The same four-by-three texture can hold two rows of NV12
            // luma and one interleaved chroma row. A constant Y and Cb
            // isolate the horizontal Cr interpolation and both borders.
            let nv12 = [128_u8, 128, 128, 128, 128, 128, 128, 128, 128, 192, 128, 64];
            context.UpdateSubresource(
                source.as_ref().unwrap(),
                0,
                None,
                nv12.as_ptr().cast(),
                4,
                12,
            );
            let constants = [
                2,
                1,
                1,
                1,
                13,
                0,
                1_f32.to_bits(),
                4,
                0,
                0,
                0,
                0,
                2,
                0,
                0,
                0,
            ];
            draw_picture(
                &context,
                &buffer,
                &constants,
                view.as_ref().unwrap(),
                target_view.as_ref().unwrap(),
            );
            context.OMSetRenderTargets(None, None);
            context.CopyResource(&staging, target.as_ref().unwrap());
            context
                .Map(&staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped))
                .unwrap();
            assert!(mapped.RowPitch >= 32 && !mapped.pData.is_null());
            let pixels: Vec<_> = slice::from_raw_parts(mapped.pData.cast::<u16>(), 16)
                .iter()
                .map(|&value| half(value))
                .collect();
            context.Unmap(&staging, 0);
            for (pixel, cr) in pixels
                .as_chunks::<4>()
                .0
                .iter()
                .zip([64_f32, 38., -38., -64.])
            {
                let red = (128. + 1.5748 * cr) / 255.;
                let green = (128. - 0.468124 * cr) / 255.;
                for (actual, expected) in pixel.iter().zip([red, green, 128. / 255., 1.]) {
                    assert!(
                        (actual - expected).abs() < 0.002,
                        "{actual} versus {expected}"
                    );
                }
            }
        }
    }
}
