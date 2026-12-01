//! GPU-resident HEVC presentation for the opt-in Windows viewer.
//! The decoder worker owns its CUDA context, D3D device and swap chain.

use std::{
    collections::BTreeMap,
    ffi::c_void,
    mem::size_of_val,
    ptr, slice,
    sync::{Arc, Mutex},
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

#[path = "hevc_gpu_color.rs"]
mod display_color;

#[path = "hevc_gpu_trace.rs"]
mod trace;
pub(super) use trace::{ColdTrace, PerfTrace, Phase};

const MAX_STRIPES: usize = 4;
const MAX_REGIONS: usize = 32;
const MAX_EXCLUSIONS: usize = 8;
const MAX_TEXTURE_BYTES: usize = 128 * 1024 * 1024;
const MAX_LAYERS: usize = 24;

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
            let factory: IDXGIFactory1 = CreateDXGIFactory1().map_err(|_| "DXGI factory")?;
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
                let (mut graphics, mut context) = (None, None);
                D3D11CreateDevice(
                    &adapter,
                    D3D_DRIVER_TYPE_UNKNOWN,
                    Default::default(),
                    D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                    None,
                    D3D11_SDK_VERSION,
                    Some(&mut graphics),
                    None,
                    Some(&mut context),
                )
                .map_err(|_| "D3D11 device")?;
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
    _target: IDCompositionTarget,
    root: IDCompositionVisual,
    next: u64,
    active: u64,
}

// DirectComposition documents that its objects are thread-safe. All mutation
// of this shared device and its target is serialized by WindowSurface::state.
// Each Presenter's D3D immediate context remains on its decoder thread.
unsafe impl Send for WindowState {}

pub(crate) struct WindowSurface {
    hwnd: isize,
    state: Mutex<Option<WindowState>>,
}

impl WindowSurface {
    pub(crate) fn new(hwnd: isize) -> Arc<Self> {
        Arc::new(Self {
            hwnd,
            state: Mutex::new(None),
        })
    }

    fn reserve(&self) -> Report<u64> {
        let mut state = self.state.lock().map_err(|_| "native video window state")?;
        if state.is_none() {
            // SAFETY: The Studio UI owns this HWND, and the shared device
            // only manages the top-level target, never per-worker buffers.
            let device: IDCompositionDevice =
                unsafe { DCompositionCreateDevice(None::<&IDXGIDevice>) }
                    .map_err(|_| "DirectComposition unavailable")?;
            let target =
                unsafe { device.CreateTargetForHwnd(HWND(self.hwnd as *mut c_void), true) }
                    .map_err(|_| "DirectComposition window target")?;
            // A root from this device retains child visuals from each
            // decoder device. Cross-device AddVisual is supported explicitly.
            let root =
                unsafe { device.CreateVisual() }.map_err(|_| "DirectComposition window root")?;
            unsafe { target.SetRoot(&root) }.map_err(|_| "DirectComposition set window root")?;
            unsafe { device.Commit() }.map_err(|_| "DirectComposition initialize target")?;
            *state = Some(WindowState {
                device,
                _target: target,
                root,
                next: 1,
                active: 0,
            });
        }
        let state = state.as_mut().ok_or("missing native video window state")?;
        let generation = state.next;
        state.next = generation
            .checked_add(1)
            .ok_or("native video generation overflow")?;
        Ok(generation)
    }

    fn show(&self, generation: u64, root: Option<&IDCompositionVisual>) -> Report<()> {
        let mut state = self.state.lock().map_err(|_| "native video window state")?;
        let state = state.as_mut().ok_or("missing native video window state")?;
        if can_change_root(generation, state.active, root.is_some()) {
            // SAFETY: The target is alive and the mutex orders visual updates
            // and Commit against any newer worker swapping or clearing it.
            unsafe {
                state
                    .root
                    .RemoveAllVisuals()
                    .map_err(|_| "DirectComposition clear window visual")?;
                if let Some(root) = root {
                    state
                        .root
                        .AddVisual(root, false, None::<&IDCompositionVisual>)
                        .map_err(|_| "DirectComposition add window visual")?;
                }
                state
                    .device
                    .Commit()
                    .map_err(|_| "DirectComposition commit window")?;
            }
            state.active = generation;
        }
        Ok(())
    }
}

fn can_change_root(generation: u64, active: u64, showing: bool) -> bool {
    generation == active || (showing && generation > active)
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Placement {
    pub(crate) image: [i32; 4],
    pub(crate) clip: [i32; 4],
    pub(crate) exclusions: Vec<[i32; 4]>,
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

impl Placement {
    fn regions(&self) -> Report<Vec<Bounds>> {
        if self.exclusions.len() > MAX_EXCLUSIONS {
            return Err("too many native video exclusions");
        }
        let image = Bounds::from_rect(self.image)?;
        let window = Bounds::from_rect(self.clip)?;
        let mut regions: Vec<_> = image.intersection(window).into_iter().collect();
        for exclude in &self.exclusions {
            let exclusion = Bounds::from_rect(*exclude)?;
            let mut remaining = Vec::new();
            for region in regions {
                region.subtract(exclusion, &mut remaining);
            }
            if remaining.len() > MAX_REGIONS {
                // Only hide in the bounded pathological case; never paint
                // over an excluded control or allocate unbounded visuals.
                return Ok(Vec::new());
            }
            regions = remaining;
        }
        Ok(regions)
    }
}

struct Visuals {
    device: IDCompositionDevice,
    root: IDCompositionVisual,
    scale: IDCompositionScaleTransform,
    panels: Vec<(IDCompositionVisual, IDCompositionVisual)>,
}

impl Visuals {
    fn new(device: &ID3D11Device) -> Report<Self> {
        // SAFETY: A live driver-owned device and a private composition tree.
        unsafe {
            let dxgi: IDXGIDevice = device.cast().map_err(|_| "DXGI video interface")?;
            let device: IDCompositionDevice =
                DCompositionCreateDevice(&dxgi).map_err(|_| "DirectComposition decoder device")?;
            let root = device
                .CreateVisual()
                .map_err(|_| "DirectComposition video root")?;
            let scale = device
                .CreateScaleTransform()
                .map_err(|_| "DirectComposition video scale")?;
            Ok(Self {
                device,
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
        // SAFETY: Only this Presenter mutates these private visuals. Each
        // rectangle shows the same swap chain through the same transform.
        // None of the visuals creates an input window or takes focus.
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
                self.device.Commit()
            };
            configure().map_err(|_| "DirectComposition video placement")?;
        }
        Ok(!regions.is_empty())
    }
}

struct Atlas {
    _texture: ID3D11Texture2D,
    view: ID3D11ShaderResourceView,
    resource: Resource,
    unregister: unsafe extern "C" fn(Resource) -> CUresult,
    rows: usize,
    layers: usize,
}

impl Atlas {
    fn new(device: &ID3D11Device, api: &Interop, width: usize, rows: usize) -> Report<Self> {
        let layers = (MAX_TEXTURE_BYTES / (3 * width * rows)).min(MAX_LAYERS);
        if layers < 2 {
            return Err("native video surface pool too small");
        }
        let desc = D3D11_TEXTURE2D_DESC {
            Width: width as u32,
            Height: (3 * rows) as u32,
            MipLevels: 1,
            ArraySize: layers as u32,
            Format: DXGI_FORMAT_R8_UNORM,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Usage: D3D11_USAGE_DEFAULT,
            BindFlags: D3D11_BIND_SHADER_RESOURCE.0 as u32,
            ..Default::default()
        };
        // SAFETY: D3D and the active CUDA context are on the same adapter.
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
            let mut resource = ptr::null_mut();
            check(
                (api.register)(&mut resource, texture.as_raw(), 0),
                "CUDA register native video texture",
            )?;
            Ok(Self {
                _texture: texture,
                view,
                resource,
                unregister: api.unregister,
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
            let mut resource = self.resource;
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
        unsafe { (self.unregister)(self.resource) };
    }
}

#[derive(Clone, Copy)]
struct Frame {
    token: i64,
    layer: usize,
    rows: usize,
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

pub(super) struct Presenter {
    window: Arc<WindowSurface>,
    generation: u64,
    api: Interop,
    context: ID3D11DeviceContext,
    visuals: Visuals,
    chain: IDXGISwapChain1,
    target: ID3D11RenderTargetView,
    constants: ID3D11Buffer,
    atlas: Atlas,
    placement: Option<Placement>,
    regions_visible: bool,
    attached: bool,
    color: Option<[u8; 4]>,
    wide_white: Option<f32>,
    check_color_at: Instant,
    width: u16,
    height: u16,
    stripes: usize,
    stride: Option<u16>,
    active: [Option<Frame>; MAX_STRIPES],
    staged: BTreeMap<i64, Frame>,
}

impl Presenter {
    pub(super) fn new(
        driver: &Driver,
        ordinal: CUdevice,
        target: GpuTarget,
        trace: &mut ColdTrace,
    ) -> Report<Self> {
        let GpuTarget {
            window,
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
        let wide_white = if wide {
            Some(
                display_color::display_white(HWND(window.hwnd as *mut c_void))
                    .ok_or("Windows Advanced Color is inactive on the video display")?,
            )
        } else {
            None
        };
        trace.point("display-color");
        let generation = window.reserve()?;
        trace.point("dcomp-target");
        let (api, device, context) = Interop::open(driver, ordinal)?;
        trace.point("d3d-device");
        let visuals = Visuals::new(&device)?;
        let (chain, target, constants) = init_graphics(&device, &context, width, height, wide)?;
        trace.point("swap-chain-shader");
        // Allocate encoder-aligned rows from the negotiated extent before
        // advertising ready. A short edge stripe can still arrive first.
        let capacity = usize::from(height).div_ceil(stripes).next_multiple_of(64);
        let atlas = Atlas::new(&device, &api, usize::from(width), capacity)?;
        if atlas.layers < 2 * stripes {
            return Err("native video surface pool too small");
        }
        trace.point("atlas-register");
        atlas.warm(driver, &api)?;
        trace.point("interop-warm");
        Ok(Self {
            window,
            generation,
            api,
            context,
            visuals,
            chain,
            target,
            constants,
            atlas,
            placement: None,
            regions_visible: false,
            attached: false,
            color: None,
            wide_white,
            check_color_at: Instant::now() + Duration::from_secs(1),
            width,
            height,
            stripes,
            stride: None,
            active: [None; MAX_STRIPES],
            staged: BTreeMap::new(),
        })
    }

    pub(super) fn place(
        &mut self,
        placement: Option<Placement>,
        perf: &mut PerfTrace,
    ) -> Report<()> {
        self.check_output_mode(perf)?;
        if self.placement != placement {
            self.regions_visible = if let Some(ref placement) = placement {
                self.visuals
                    .configure(&self.chain, (self.width, self.height), placement)?
            } else {
                false
            };
            self.placement = placement;
        }
        self.attach()
    }

    fn attach(&mut self) -> Report<()> {
        let show = self.stride.is_some() && self.regions_visible;
        if show != self.attached {
            self.window
                .show(self.generation, show.then_some(&self.visuals.root))?;
            self.attached = show;
        }
        Ok(())
    }

    fn check_output_mode(&mut self, perf: &mut PerfTrace) -> Report<()> {
        let now = Instant::now();
        if self.wide_white.is_some() && now >= self.check_color_at {
            self.check_color_at = now + Duration::from_secs(1);
            self.wide_white = Some(
                perf.time(Phase::DisplayColorRefresh, || {
                    display_color::display_white(HWND(self.window.hwnd as *mut c_void))
                })
                .ok_or("Windows Advanced Color is inactive on the video display")?,
            );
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
        let [primaries, transfer, matrix, range] = color;
        if !matches!(primaries, 1 | 12)
            || !matches!(transfer, 1 | 13)
            || !matches!(matrix, 1 | 6 | 9)
            || range > 1
            || self.color.is_some_and(|previous| previous != color)
        {
            return Err("unsupported native video CICP");
        }
        let rows = usize::from(geometry.height);
        if geometry.width < self.width || rows == 0 || self.staged.contains_key(&info.timestamp) {
            return Err("invalid native video stripe");
        }
        let atlas = &self.atlas;
        if rows > atlas.rows {
            return Err("invalid native video surface layout");
        }
        let layer = (0..atlas.layers)
            .find(|layer| {
                !self
                    .staged
                    .values()
                    .chain(self.active.iter().flatten())
                    .any(|frame| frame.layer == *layer)
            })
            .ok_or("native video surface pool exhausted")?;
        self.copy_stripe(driver, decoder, info.picture_index, geometry, layer, perf)?;
        self.color = Some(color);
        self.staged.insert(
            info.timestamp,
            Frame {
                token: info.timestamp,
                layer,
                rows,
            },
        );
        Ok(())
    }

    pub(super) fn commit(
        &mut self,
        stripe_rows: u16,
        stripes: &[(u8, i64)],
        perf: &mut PerfTrace,
    ) -> Report<()> {
        self.check_output_mode(perf)?;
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
        self.active = next;
        self.stride = Some(stripe_rows);
        self.attach()
    }

    fn copy_stripe(
        &self,
        driver: &Driver,
        decoder: CUvideodecoder,
        index: c_int,
        geometry: Geometry,
        layer: usize,
        perf: &mut PerfTrace,
    ) -> Report<()> {
        let atlas = &self.atlas;
        let width = usize::from(self.width);
        let rows = usize::from(geometry.height);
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
            let copied = (|| {
                let mut status: CUVIDGETDECODESTATUS = std::mem::zeroed();
                check(
                    perf.time(Phase::NvdecStatus, || {
                        (driver.status)(decoder, index, &mut status)
                    }),
                    "native video decode status",
                )?;
                if status.decodeStatus != cuvidDecodeStatus::SUCCESS
                    || device == 0
                    || pitch < geometry.coded_width
                {
                    return Err("NVDEC rejected or concealed a native video picture");
                }
                atlas.with_array(&self.api, layer, perf, |array, perf| {
                    let full_height = geometry.top == 0 && rows == geometry.coded_height as usize;
                    let planes = if full_height { 1 } else { 3 };
                    for plane in 0..planes {
                        let copy = CUDA_MEMCPY2D_st {
                            srcXInBytes: geometry.left,
                            srcY: plane * geometry.coded_height as usize + geometry.top,
                            srcMemoryType: CUmemorytype::CU_MEMORYTYPE_DEVICE,
                            srcHost: ptr::null(),
                            srcDevice: device,
                            srcArray: ptr::null_mut(),
                            srcPitch: pitch as usize,
                            dstXInBytes: 0,
                            dstY: plane * rows,
                            dstMemoryType: CUmemorytype::CU_MEMORYTYPE_ARRAY,
                            dstHost: ptr::null_mut(),
                            dstDevice: 0,
                            dstArray: array,
                            dstPitch: 0,
                            WidthInBytes: width,
                            Height: if full_height { 3 * rows } else { rows },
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
            copied?;
            check(unmapped, "unmap native video surface")
        }
    }

    fn render(
        &self,
        stride: usize,
        active: &[Option<Frame>; MAX_STRIPES],
        perf: &mut PerfTrace,
    ) -> Report<()> {
        let atlas = &self.atlas;
        let color = self.color.ok_or("missing native video color")?;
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
        for (index, frame) in active.iter().enumerate() {
            if let Some(frame) = frame {
                constants[8 + index] = frame.layer as u32;
                constants[12 + index] = frame.rows as u32;
            }
        }
        perf.time(Phase::D3dDraw, || {
            draw_picture(
                &self.context,
                &self.constants,
                &constants,
                &atlas.view,
                &self.target,
            )
        });
        // SAFETY: The worker owns its chain and submitted the final draw.
        perf.time(Phase::D3dPresent, || unsafe {
            self.chain.Present(0, DXGI_PRESENT(0))
        })
        .ok()
        .map_err(|_| "native video present")
    }
}

impl Drop for Presenter {
    fn drop(&mut self) {
        let _ = self.window.show(self.generation, None);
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
) -> Report<(IDXGISwapChain1, ID3D11RenderTargetView, ID3D11Buffer)> {
    // SAFETY: The swap chain is attached only as a DirectComposition
    // bitmap, with one render context and fixed media dimensions.
    unsafe {
        let dxgi: IDXGIDevice = device.cast().map_err(|_| "DXGI native video device")?;
        let adapter = dxgi.GetAdapter().map_err(|_| "DXGI native video adapter")?;
        let factory: IDXGIFactory2 = adapter
            .GetParent()
            .map_err(|_| "DXGI native video factory")?;
        let chain = factory
            .CreateSwapChainForComposition(
                device,
                &DXGI_SWAP_CHAIN_DESC1 {
                    Width: u32::from(width),
                    Height: u32::from(height),
                    Format: if wide {
                        DXGI_FORMAT_R16G16B16A16_FLOAT
                    } else {
                        DXGI_FORMAT_R8G8B8A8_UNORM
                    },
                    SampleDesc: DXGI_SAMPLE_DESC {
                        Count: 1,
                        Quality: 0,
                    },
                    BufferUsage: DXGI_USAGE_RENDER_TARGET_OUTPUT,
                    BufferCount: 3,
                    Scaling: DXGI_SCALING_STRETCH,
                    SwapEffect: DXGI_SWAP_EFFECT_FLIP_SEQUENTIAL,
                    AlphaMode: DXGI_ALPHA_MODE_IGNORE,
                    ..Default::default()
                },
                None::<&IDXGIOutput>,
            )
            .map_err(|_| "DXGI native video swap chain")?;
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
        Ok((
            chain,
            target.ok_or("missing native video render target")?,
            install_shader(device, context, width, height)?,
        ))
    }
}

fn install_shader(
    device: &ID3D11Device,
    context: &ID3D11DeviceContext,
    width: u16,
    height: u16,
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
        let vs = compile(s!("vertex"), s!("vs_5_0"))?;
        let ps = compile(s!("color"), s!("ps_5_0"))?;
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
mod tests {
    use super::*;

    #[test]
    fn placement_exposes_every_pixel_except_panels_and_outside_viewport() {
        let placement = Placement {
            image: [-2, 2, 26, 18],
            clip: [0, 3, 20, 16],
            exclusions: vec![[0, 3, 20, 3], [14, 5, 6, 9], [10, 8, 8, 4]],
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
    fn stale_presenter_never_changes_a_replacement_window_root() {
        assert!(can_change_root(2, 1, true));
        assert!(!can_change_root(2, 1, false));
        assert!(!can_change_root(1, 2, true));
        assert!(!can_change_root(1, 2, false));
        assert!(can_change_root(2, 2, false));
        assert!(can_change_root(2, 2, true));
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
    fn shader_keeps_display_p3_primaries_outside_srgb_in_real_fp16_texture() {
        use windows::Win32::Graphics::Direct3D::D3D_DRIVER_TYPE_HARDWARE;

        fn half(value: u16) -> f32 {
            let sign = if value & 0x8000 != 0 { -1.0 } else { 1.0 };
            let exponent = i32::from((value >> 10) & 31);
            let fraction = f32::from(value & 1023) / 1024.0;
            assert_ne!(exponent, 31, "non-finite shader output");
            if exponent == 0 {
                return sign * fraction * 2_f32.powi(-14);
            }
            sign * (1.0 + fraction) * 2_f32.powi(exponent - 15)
        }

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
            // Full-range BT.709 matrix values representing approximately
            // encoded Display-P3 red and cyan, plus a neutral mid-gray.
            let bytes = [54_u8, 201, 128, 99, 157, 128, 255, 1, 128];
            let atlas = D3D11_TEXTURE2D_DESC {
                Width: 3,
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
                SysMemPitch: 3,
                SysMemSlicePitch: 9,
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
            let buffer = install_shader(&device, &context, 3, 1).unwrap();
            let constants = [
                1,
                1,
                1,
                12,
                13,
                1,
                1.0_f32.to_bits(),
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
                &view.unwrap(),
                &target_view.unwrap(),
            );
            context.OMSetRenderTargets(None, None);
            let staging = staging.unwrap();
            context.CopyResource(&staging, target.as_ref().unwrap());
            let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
            context
                .Map(&staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped))
                .unwrap();
            assert!(mapped.RowPitch >= 24 && !mapped.pData.is_null());
            let pixels: Vec<_> = slice::from_raw_parts(mapped.pData.cast::<u16>(), 12)
                .iter()
                .map(|&value| half(value))
                .collect();
            context.Unmap(&staging, 0);
            println!("linear scRGB FP16 (Display-P3 red, cyan, neutral): {pixels:?}");
            // Independent ideal Display-P3 red/cyan converted to linear
            // sRGB. 8-bit coded YUV introduces a small quantization error.
            for (actual, expected) in pixels.into_iter().zip([
                1.22494, -0.04206, -0.01964, 1.0, -0.22494, 1.04206, 1.01964, 1.0, 0.21586,
                0.21586, 0.21586, 1.0,
            ]) {
                assert!(
                    (actual - expected).abs() < 0.018,
                    "{actual} versus {expected}"
                );
            }
        }
    }
}
