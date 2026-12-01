//! Read the row and frame identifiers of the fullscreen 4K synthetic office fixture.
//! Only fixed marker strips and optional nonce columns are copied to CPU memory.
use serde_json::json;
use std::ffi::OsStr;
use std::sync::{
    Arc,
    atomic::{AtomicU64, Ordering},
    mpsc::TrySendError,
};
use std::time::{Duration, Instant};
use windows::{
    Foundation::{TimeSpan, TypedEventHandler},
    Graphics::{
        Capture::{Direct3D11CaptureFramePool, GraphicsCaptureItem, GraphicsCaptureSession},
        DirectX::{Direct3D11::IDirect3DDevice, DirectXPixelFormat},
    },
    Win32::{
        Foundation::{HMODULE, HWND, POINT, RECT},
        Graphics::{
            Direct3D::{
                D3D_DRIVER_TYPE, D3D_DRIVER_TYPE_HARDWARE, D3D_DRIVER_TYPE_UNKNOWN,
                D3D_DRIVER_TYPE_WARP,
            },
            Direct3D11::*,
            Dxgi::{Common::*, *},
            Gdi::ClientToScreen,
        },
        System::WinRT::{
            Direct3D11::{CreateDirect3D11DeviceFromDXGIDevice, IDirect3DDxgiInterfaceAccess},
            Graphics::Capture::IGraphicsCaptureItemInterop,
            RO_INIT_MULTITHREADED, RoInitialize,
        },
        UI::{
            HiDpi::{DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetProcessDpiAwarenessContext},
            WindowsAndMessaging::{GA_ROOT, GetAncestor, GetClientRect, WindowFromPoint},
        },
    },
    core::Interface,
};

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;
const ROWS: [u32; 4] = [173, 801, 1269, 1853];
const GUARD_X: u32 = 3614;
const GUARD_CELL: usize = 8;
const GUARD_HEIGHT: usize = 32 * GUARD_CELL;
const GUARD_RADIUS: i8 = 8;

struct OfficeSample {
    tick: [u16; 4],
    draw: [u16; 4],
    rail: [u16; 4],
    guard: Option<[GuardMatch; 4]>,
}

#[derive(Clone, Copy)]
struct GuardMatch {
    bad_bits: u32,
    alignment: Option<GuardAlignment>,
}

#[derive(Clone, Copy)]
struct GuardAlignment {
    offset: i8,
    best_errors: usize,
    unshifted_errors: usize,
}

fn guard_word(nonce: u32, stripe: usize, tick: u16, draw: u16) -> u32 {
    nonce ^ (stripe as u32 + 1).wrapping_mul(0x9e3779b9) ^ (u32::from(draw) << 16 | u32::from(tick))
}

fn guard_bit(word: u32, row: usize) -> bool {
    word & (1 << (row / GUARD_CELL)) != 0
}

fn guard_alignment(expected: u32, actual: &[bool; GUARD_HEIGHT]) -> GuardAlignment {
    let margin = GUARD_RADIUS as usize;
    let errors = |offset: i8| {
        (margin..GUARD_HEIGHT - margin)
            .filter(|&row| {
                actual[row] != guard_bit(expected, (row as isize - isize::from(offset)) as usize)
            })
            .count()
    };
    let (offset, best_errors) = (-GUARD_RADIUS..=GUARD_RADIUS)
        .map(|offset| (offset, errors(offset)))
        .min_by_key(|(offset, error)| (*error, offset.abs()))
        .expect("nonempty offsets");
    GuardAlignment {
        offset,
        best_errors,
        unshifted_errors: errors(0),
    }
}

fn gray_row(mut gray: u16) -> u32 {
    for shift in [1, 2, 4, 8] {
        gray ^= gray >> shift;
    }
    u32::from(gray)
}

#[derive(Default)]
struct MarkerErrors {
    fine: u32,
    guard: u32,
    fine_with_robust_frame: u32,
    fine_rails: [[u32; 12]; 4],
    fine_max_row_error: [u32; 4],
    guard_matching_masks: [u32; 16],
    guard_center_bad_bits: [u32; 4],
    guard_offsets: [[u32; 17]; 4],
    guard_max_best_errors: [usize; 4],
    guard_max_unshifted_errors: [usize; 4],
}

impl MarkerErrors {
    fn record(&mut self, sample: &OfficeSample, expected: [u16; 4], consistent: bool) {
        if sample.rail != expected {
            self.fine += 1;
            for (i, got) in sample.rail.into_iter().enumerate() {
                let bits = expected[i] ^ got;
                for bit in 0..12 {
                    self.fine_rails[i][bit] += u32::from(bits & (1 << bit) != 0);
                }
                let distance = gray_row(got).abs_diff(ROWS[i]);
                self.fine_max_row_error[i] = self.fine_max_row_error[i].max(distance);
            }
        }
        if let Some(guard) = &sample.guard {
            let mut mask = 0;
            for (i, stripe) in guard.iter().enumerate() {
                self.guard_center_bad_bits[i] += stripe.bad_bits;
                mask |= usize::from(stripe.bad_bits == 0) << i;
                if let Some(alignment) = stripe.alignment {
                    self.guard_offsets[i][(alignment.offset + GUARD_RADIUS) as usize] += 1;
                    self.guard_max_best_errors[i] =
                        self.guard_max_best_errors[i].max(alignment.best_errors);
                    self.guard_max_unshifted_errors[i] =
                        self.guard_max_unshifted_errors[i].max(alignment.unshifted_errors);
                }
            }
            self.guard_matching_masks[mask] += 1;
            self.guard += u32::from(mask != 15);
            self.fine_with_robust_frame +=
                u32::from(mask == 15 && consistent && sample.rail != expected);
        }
    }
}

fn screen_rect(hwnd: HWND) -> Result<RECT> {
    let mut rect = RECT::default();
    let mut origin = POINT::default();
    unsafe {
        GetClientRect(hwnd, &mut rect)?;
        ClientToScreen(hwnd, &mut origin).ok()?;
    }
    if rect.right != 3840 || rect.bottom != 2160 {
        return Err("the guarded viewer does not cover a 3840 x 2160 client area".into());
    }
    Ok(RECT {
        left: origin.x,
        top: origin.y,
        right: origin.x + 3840,
        bottom: origin.y + 2160,
    })
}

fn attached_output(rect: RECT) -> Result<(IDXGIAdapter1, IDXGIOutput1)> {
    unsafe {
        let factory: IDXGIFactory1 = CreateDXGIFactory1()?;
        for a in 0.. {
            let Ok(adapter) = factory.EnumAdapters1(a) else {
                break;
            };
            for n in 0.. {
                let Ok(output) = adapter.EnumOutputs(n) else {
                    break;
                };
                let desc = output.GetDesc()?;
                if desc.AttachedToDesktop.as_bool()
                    && desc.DesktopCoordinates == rect
                    && desc.Rotation == DXGI_MODE_ROTATION_IDENTITY
                {
                    return Ok((adapter, output.cast()?));
                }
            }
        }
    }
    Err("no unrotated display matches the fullscreen viewer".into())
}

fn capture_device(
    adapter: Option<&IDXGIAdapter>,
    driver: D3D_DRIVER_TYPE,
) -> Result<(ID3D11Device, ID3D11DeviceContext)> {
    let mut device = None;
    let mut ctx = None;
    unsafe {
        D3D11CreateDevice(
            adapter,
            driver,
            HMODULE::default(),
            D3D11_CREATE_DEVICE_BGRA_SUPPORT,
            None,
            D3D11_SDK_VERSION,
            Some(&mut device),
            None,
            Some(&mut ctx),
        )?;
    }
    Ok((
        device.ok_or("missing D3D11 device")?,
        ctx.ok_or("no D3D11 context")?,
    ))
}

struct Reader {
    source: Source,
    staging: ID3D11Texture2D,
    ctx: ID3D11DeviceContext,
    fp16: bool,
    capture_device: &'static str,
    office_wgc_cadence: Option<OfficeWgcCadence>,
}

struct OfficeWgcCadence {
    default_interval: windows::core::Result<TimeSpan>,
    zero_requested: bool,
    set_zero: Option<windows::core::Result<()>>,
    read_back: Option<windows::core::Result<TimeSpan>>,
    full_notifications: Arc<AtomicU64>,
}

impl OfficeWgcCadence {
    fn configure(session: &GraphicsCaptureSession) -> Self {
        let default_interval = session.MinUpdateInterval();
        let zero_requested =
            std::env::var_os("HU_QA_WGC_INTERVAL_100NS").as_deref() == Some(OsStr::new("0"));
        let (set_zero, read_back) = if zero_requested && default_interval.is_ok() {
            let set_zero = session.SetMinUpdateInterval(TimeSpan { Duration: 0 });
            (Some(set_zero), Some(session.MinUpdateInterval()))
        } else {
            (None, None)
        };
        Self {
            default_interval,
            zero_requested,
            set_zero,
            read_back,
            full_notifications: Arc::new(AtomicU64::new(0)),
        }
    }

    fn report(&self) -> serde_json::Value {
        let interval =
            |value: &windows::core::Result<TimeSpan>| value.as_ref().ok().map(|span| span.Duration);
        let effective = interval(self.read_back.as_ref().unwrap_or(&self.default_interval));
        json!({
            "minUpdateIntervalSupported": self.default_interval.is_ok(),
            "defaultMinUpdateInterval100ns": interval(&self.default_interval),
            "effectiveMinUpdateInterval100ns": effective,
            "zeroIntervalRequested": self.zero_requested,
            "zeroIntervalApplied": self.set_zero.as_ref().is_some_and(|status| status.is_ok()) && effective == Some(0),
            "defaultGetHresult": self.default_interval.as_ref().err().map(|error| error.code().0),
            "setZeroHresult": self.set_zero.as_ref().and_then(|status| status.as_ref().err()).map(|error| error.code().0),
            "readBackHresult": self.read_back.as_ref().and_then(|status| status.as_ref().err()).map(|error| error.code().0),
            "frameArrivedQueueFullNotifications": self.full_notifications.load(Ordering::Relaxed),
        })
    }
}

enum Source {
    Desktop(IDXGIOutputDuplication),
    Window(
        Direct3D11CaptureFramePool,
        GraphicsCaptureSession,
        std::sync::mpsc::Receiver<()>,
        i64,
    ),
}

impl Drop for Source {
    fn drop(&mut self) {
        if let Self::Window(pool, session, _, token) = self {
            let _ = pool.RemoveFrameArrived(*token);
            let _ = session.Close();
            let _ = pool.Close();
        }
    }
}

impl Reader {
    fn open(
        hwnd: HWND,
        rect: RECT,
        window_only: bool,
        fp16: bool,
        office_guard: bool,
    ) -> Result<Self> {
        let (device, ctx, capture_device, output) = if window_only {
            // Keep the window's attached adapter on working setups. A window
            // capture does not otherwise require a matching desktop output.
            let hardware = match attached_output(rect) {
                Ok((adapter, _)) => adapter
                    .cast::<IDXGIAdapter>()
                    .map_err(Into::into)
                    .and_then(|adapter| capture_device(Some(&adapter), D3D_DRIVER_TYPE_UNKNOWN)),
                Err(_) => capture_device(None, D3D_DRIVER_TYPE_HARDWARE),
            };
            match hardware {
                Ok((device, ctx)) => (device, ctx, "hardware", None),
                Err(hardware_error) => {
                    let (device, ctx) = capture_device(None, D3D_DRIVER_TYPE_WARP).map_err(|warp_error| {
                        format!("WGC D3D11 device creation failed (hardware: {hardware_error}; WARP: {warp_error})")
                    })?;
                    (device, ctx, "warp", None)
                }
            }
        } else {
            let (adapter, output) = attached_output(rect)?;
            let (device, ctx) = capture_device(Some(&adapter.cast()?), D3D_DRIVER_TYPE_UNKNOWN)?;
            (device, ctx, "hardware", Some(output))
        };
        let mut office_wgc_cadence = None;
        unsafe {
            let source = if let Some(output) = output {
                Source::Desktop(output.DuplicateOutput(&device)?)
            } else {
                RoInitialize(RO_INIT_MULTITHREADED)?;
                let interop: IGraphicsCaptureItemInterop =
                    windows::core::factory::<GraphicsCaptureItem, _>()?;
                let item: GraphicsCaptureItem = interop.CreateForWindow(hwnd)?;
                let size = item.Size()?;
                if (size.Width, size.Height) != (3840, 2160) {
                    return Err("unexpected WGC window size".into());
                }
                let dxgi: IDXGIDevice = device.cast()?;
                let winrt: IDirect3DDevice = CreateDirect3D11DeviceFromDXGIDevice(&dxgi)?.cast()?;
                let pool = Direct3D11CaptureFramePool::CreateFreeThreaded(
                    &winrt,
                    if fp16 {
                        DirectXPixelFormat::R16G16B16A16Float
                    } else {
                        DirectXPixelFormat::B8G8R8A8UIntNormalized
                    },
                    3,
                    size,
                )?;
                let session = pool.CreateCaptureSession(&item)?;
                session.SetIsCursorCaptureEnabled(false)?;
                office_wgc_cadence = office_guard.then(|| OfficeWgcCadence::configure(&session));
                let full_notifications = office_wgc_cadence
                    .as_ref()
                    .map(|cadence| Arc::clone(&cadence.full_notifications));
                let (tx, rx) = std::sync::mpsc::sync_channel(3);
                let token = pool.FrameArrived(&TypedEventHandler::new(move |_, _| {
                    let sent = tx.try_send(());
                    if let (Err(TrySendError::Full(())), Some(count)) = (sent, &full_notifications)
                    {
                        // The channel carries wake-up tokens, never captured frames.
                        count.fetch_add(1, Ordering::Relaxed);
                    }
                    Ok(())
                }))?;
                session.StartCapture()?;
                Source::Window(pool, session, rx, token)
            };
            let desc = D3D11_TEXTURE2D_DESC {
                Width: 432,
                Height: 12 + if office_guard { GUARD_HEIGHT as u32 } else { 0 },
                MipLevels: 1,
                ArraySize: 1,
                Format: if fp16 {
                    DXGI_FORMAT_R16G16B16A16_FLOAT
                } else {
                    DXGI_FORMAT_B8G8R8A8_UNORM
                },
                SampleDesc: DXGI_SAMPLE_DESC {
                    Count: 1,
                    Quality: 0,
                },
                Usage: D3D11_USAGE_STAGING,
                CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
                ..Default::default()
            };
            let mut staging = None;
            device.CreateTexture2D(&desc, None, Some(&mut staging))?;
            Ok(Self {
                source,
                staging: staging.ok_or("no staging texture")?,
                ctx,
                fp16,
                capture_device,
                office_wgc_cadence,
            })
        }
    }

    fn read(&self, surface: IDXGIResource, nonce: Option<u32>) -> Result<OfficeSample> {
        let texture: ID3D11Texture2D = surface.cast()?;
        let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
        unsafe {
            for row in 0..12u32 {
                let (x, y, width) = match row {
                    0..8 => (
                        0,
                        (row / 2) * 540 + if row % 2 == 0 { 246 } else { 284 },
                        375,
                    ),
                    _ => (3840 - 216, ROWS[(row - 8) as usize], 192),
                };
                let area = D3D11_BOX {
                    left: x,
                    top: y,
                    right: x + width,
                    bottom: y + 1,
                    front: 0,
                    back: 1,
                };
                self.ctx.CopySubresourceRegion(
                    &self.staging,
                    0,
                    0,
                    row,
                    0,
                    &texture,
                    0,
                    Some(&area),
                );
            }
            if nonce.is_some() {
                for (stripe, center) in ROWS.into_iter().enumerate() {
                    let top = center - GUARD_HEIGHT as u32 / 2;
                    let area = D3D11_BOX {
                        left: GUARD_X,
                        right: GUARD_X + 1,
                        top,
                        bottom: top + GUARD_HEIGHT as u32,
                        front: 0,
                        back: 1,
                    };
                    self.ctx.CopySubresourceRegion(
                        &self.staging,
                        0,
                        stripe as u32,
                        12,
                        0,
                        &texture,
                        0,
                        Some(&area),
                    );
                }
            }
            self.ctx
                .Map(&self.staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped))?;
        }
        let mut tick = [0; 4];
        let mut draw = [0; 4];
        let mut rail = [0; 4];
        for index in 0..4 {
            tick[index] = self.word(&mapped, index * 2, 40, 21, 16, 440.0);
            draw[index] = self.word(&mapped, index * 2 + 1, 40, 21, 16, 440.0);
            rail[index] = self.word(&mapped, index + 8, 7, 16, 12, 440.0);
        }
        let fine_rail_failed = rail != ROWS.map(|y| (y ^ (y >> 1)) as u16);
        let guard = nonce.map(|nonce| {
            std::array::from_fn(|stripe| {
                let word = guard_word(nonce, stripe, tick[stripe], draw[stripe]);
                let threshold = if self.fp16 { 1.2 } else { 440.0 };
                let bit_at = |row| {
                    self.pixel(&mapped, 12 + row, stripe)
                        .into_iter()
                        .sum::<f32>()
                        > threshold
                };
                let bad_bits = (0..32)
                    .filter(|&bit| {
                        let row = bit * GUARD_CELL + GUARD_CELL / 2;
                        bit_at(row) != guard_bit(word, row)
                    })
                    .count() as u32;
                let alignment = (fine_rail_failed || bad_bits != 0)
                    .then(|| guard_alignment(word, &std::array::from_fn(bit_at)));
                GuardMatch {
                    bad_bits,
                    alignment,
                }
            })
        });
        unsafe { self.ctx.Unmap(&self.staging, 0) };
        Ok(OfficeSample {
            tick,
            draw,
            rail,
            guard,
        })
    }

    fn read_synthetic(&self, surface: IDXGIResource, read_color: bool) -> Result<SyntheticSample> {
        let texture: ID3D11Texture2D = surface.cast()?;
        let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
        unsafe {
            for stripe in 0..4 {
                let rows = stripe * 544;
                let regions = [
                    (0, rows + 42, 432, stripe),
                    (516, rows + 84, 16, stripe + 4),
                ];
                for (x, y, width, slot) in regions.into_iter().take(if read_color { 2 } else { 1 })
                {
                    let area = D3D11_BOX {
                        left: x,
                        top: y,
                        right: x + width,
                        bottom: y + 1,
                        front: 0,
                        back: 1,
                    };
                    self.ctx.CopySubresourceRegion(
                        &self.staging,
                        0,
                        0,
                        slot,
                        0,
                        &texture,
                        0,
                        Some(&area),
                    );
                }
            }
            self.ctx
                .Map(&self.staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped))?;
        }
        let words = std::array::from_fn(|stripe| self.word(&mapped, stripe, 20, 32, 13, 400.0));
        let colors = read_color.then(|| SyntheticColors {
            comb: std::array::from_fn(|stripe| {
                std::array::from_fn(|x| self.pixel(&mapped, stripe + 4, x))
            }),
            black: std::array::from_fn(|stripe| self.pixel(&mapped, stripe, 4)),
            white: std::array::from_fn(|stripe| {
                (words[stripe] != 0).then(|| {
                    self.pixel(
                        &mapped,
                        stripe,
                        20 + 32 * words[stripe].trailing_zeros() as usize,
                    )
                })
            }),
        });
        unsafe { self.ctx.Unmap(&self.staging, 0) };
        Ok(SyntheticSample { words, colors })
    }

    fn pixel(&self, mapped: &D3D11_MAPPED_SUBRESOURCE, row: usize, x: usize) -> [f32; 3] {
        let pixel_bytes = if self.fp16 { 8 } else { 4 };
        let offset = row * mapped.RowPitch as usize + x * pixel_bytes;
        // The two readers call this only while mapped, using the fixed regions they copied above.
        let bytes = unsafe {
            std::slice::from_raw_parts(mapped.pData.cast::<u8>().add(offset), pixel_bytes)
        };
        if self.fp16 {
            std::array::from_fn(|channel| {
                half(u16::from_le_bytes([
                    bytes[2 * channel],
                    bytes[2 * channel + 1],
                ]))
            })
        } else {
            [
                f32::from(bytes[2]),
                f32::from(bytes[1]),
                f32::from(bytes[0]),
            ]
        }
    }

    fn word(
        &self,
        mapped: &D3D11_MAPPED_SUBRESOURCE,
        row: usize,
        start: usize,
        step: usize,
        bits: usize,
        bgra_threshold: f32,
    ) -> u16 {
        let threshold = if self.fp16 { 1.2 } else { bgra_threshold };
        (0..bits).fold(0, |word, bit| {
            let sum = self
                .pixel(mapped, row, start + step * bit)
                .into_iter()
                .sum::<f32>();
            word | (u16::from(sum > threshold) << bit)
        })
    }
}

fn half(bits: u16) -> f32 {
    let sign = if bits & 0x8000 == 0 { 1.0 } else { -1.0 };
    let exponent = i32::from((bits >> 10) & 31);
    let fraction = f32::from(bits & 1023) / 1024.0;
    match exponent {
        0 => sign * fraction * 2.0f32.powi(-14),
        31 => f32::NAN,
        _ => sign * (1.0 + fraction) * 2.0f32.powi(exponent - 15),
    }
}

type ChromaComb = [[[f32; 3]; 16]; 4];

struct SyntheticColors {
    comb: ChromaComb,
    black: [[f32; 3]; 4],
    white: [Option<[f32; 3]>; 4],
}

struct SyntheticSample {
    words: [u16; 4],
    colors: Option<SyntheticColors>,
}

fn synthetic_window(reader: &Reader, seconds: u64, captures: u16) -> Result<()> {
    let Source::Window(pool, _, arrived, _) = &reader.source else {
        return Err("the synthetic probe requires capture of the named window".into());
    };
    let started = Instant::now();
    let end = Duration::from_secs(seconds);
    let mut first = None::<Instant>;
    let mut color = None;
    let mut colors_by_id = std::collections::BTreeMap::new();
    let color_limit = 64;
    let mut captured = 0u32;
    let mut marker_matches = 0u32;
    let mut comb_matches = 0u32;
    let mut seen = 0u32;
    let mut mixed = 0u32;
    let mut other = 0u32;
    let mut last = None;
    let mut timestamps = Vec::new();
    let mut window_events = Vec::new();
    let first_deadline = Duration::from_secs(8.max(seconds + 1));
    while first.map_or(started.elapsed() < first_deadline, |value| {
        value.elapsed() < end
    }) {
        if arrived.recv_timeout(Duration::from_millis(50)).is_err() {
            continue;
        }
        let frame = match pool.TryGetNextFrame() {
            Ok(frame) => frame,
            Err(error) if error.code() == windows::Win32::Foundation::E_POINTER => continue,
            Err(error) => return Err(error.into()),
        };
        let size = frame.ContentSize()?;
        if (size.Width, size.Height) != (3840, 2160) {
            return Err("WGC synthetic window resized".into());
        }
        let tick = frame.SystemRelativeTime()?.Duration;
        window_events.push(tick);
        let access: IDirect3DDxgiInterfaceAccess = frame.Surface()?.cast()?;
        let resource = unsafe { access.GetInterface::<IDXGIResource>()? };
        let SyntheticSample { words, colors } =
            reader.read_synthetic(resource, colors_by_id.len() < color_limit)?;
        captured += 1;
        let source = words[0] / 4;
        let complete = words[0] % 4 == 0 && words == std::array::from_fn(|i| 4 * source + i as u16);
        if let Some(sample) = colors {
            let comb = sample.comb.iter().all(|row| {
                row.windows(2).all(|pair| {
                    pair[0]
                        .into_iter()
                        .zip(pair[1])
                        .any(|(a, b)| (a - b).abs() > if reader.fp16 { 0.25 } else { 100.0 })
                })
            });
            marker_matches += u32::from(complete && source < captures);
            comb_matches += u32::from(comb);
            if color.is_none() && (!comb || !complete || source >= captures) {
                continue;
            }
            if complete && source < captures {
                color.get_or_insert(sample.comb);
                colors_by_id.entry(source).or_insert_with(|| json!({
                    "chromaGuard":comb,"comb":sample.comb,"black":sample.black,"white":sample.white
                }));
            }
        }
        let t = *first.get_or_insert_with(Instant::now);
        seen += 1;
        if words.iter().any(|word| *word / 4 >= captures) {
            other += 1;
            continue;
        }
        if !complete {
            mixed += 1;
            continue;
        }
        if last != Some(source) {
            timestamps.push((t.elapsed().as_micros(), tick, source));
            last = Some(source);
        }
    }
    if first.is_none() {
        println!(
            "{}",
            json!({"probeAuthenticated":false,"totalWindowSamples":captured,
            "captureDevice":reader.capture_device,"observedWindowEvents":window_events,
            "markerMatches":marker_matches,"chromaMatches":comb_matches})
        );
        return Err(format!("WGC reported {captured} window samples, {marker_matches} matching marker guards and {comb_matches} chroma guards; none passed both").into());
    }
    println!(
        "{}",
        json!({"probeAuthenticated":true,"seconds":first.unwrap().elapsed().as_secs_f64(),"windowSamples":seen,"totalWindowSamples":captured,
        "mixedStripeSamples":mixed,"outOfRangeSamples":other,"visibleCaptures":timestamps,
        "syntheticChromaRgb":color,"syntheticColorsBySourceId":colors_by_id,
        "captureDevice":reader.capture_device,"observedWindowEvents":window_events})
    );
    Ok(())
}

fn run() -> Result<()> {
    let args: Vec<_> = std::env::args().skip(1).collect();
    let synthetic = args.len() == 4
        && ["window-synthetic", "window-synthetic-fp16"].contains(&args[2].as_str());
    let office = match args.as_slice() {
        [_, _, mode] => ["window", "window-fp16", "desktop"].contains(&mode.as_str()),
        [_, _, mode, _] => ["window", "window-fp16"].contains(&mode.as_str()),
        _ => false,
    };
    if !synthetic && !office {
        return Err(
            "expected viewer HWND, seconds, capture backend, and optional office nonce for window capture"
                .into(),
        );
    }
    let nonce = if office && args.len() == 4 {
        let token = &args[3];
        if token.len() != 8 || !token.bytes().all(|byte| byte.is_ascii_hexdigit()) {
            return Err("invalid office presentation nonce".into());
        }
        Some(u32::from_str_radix(token, 16)?)
    } else {
        None
    };
    let hwnd = HWND(args[0].parse::<usize>()? as *mut _);
    let seconds = args[1].parse::<u64>()?;
    if !(2..=60).contains(&seconds) {
        return Err("sample length out of range".into());
    }
    unsafe {
        SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2)?;
    }
    let rect = screen_rect(hwnd)?;
    let window_only = args[2].starts_with("window");
    let reader = Reader::open(
        hwnd,
        rect,
        window_only,
        args[2].ends_with("-fp16"),
        nonce.is_some(),
    )?;
    if synthetic {
        let captures = args[3].parse::<u16>()?;
        if !(2..2048).contains(&captures) {
            return Err("synthetic source count out of range".into());
        }
        return synthetic_window(&reader, seconds, captures);
    }
    let mut events = Vec::new();
    let mut same_draw_captures = Vec::new();
    let mut same_draw_capture_count = 0_u64;
    const SAME_DRAW_CAPTURE_LIMIT: usize = 4096;
    let mut mixed_stripe_captures = Vec::new();
    const MIXED_STRIPE_CAPTURE_LIMIT: usize = 256;
    let mut invalid = 0;
    let mut invalid_row_masks = [0u32; 16];
    let mut invalid_consistent = 0u32;
    let mut marker_errors = MarkerErrors::default();
    let mut first_invalid_us = None;
    let mut last_invalid_us = None;
    let mut mixed = 0;
    let mut accumulated = 0;
    let mut observations = 0;
    let mut desktops = 0;
    let mut best_matching_rows = 0;
    let mut nearest_max_row_error = u32::MAX;
    let mut flat_rails = 0;
    let mut last_word = None;
    let mut first_valid = None;
    let start = Instant::now();
    let expected = ROWS.map(|y| (y ^ (y >> 1)) as u16);
    while first_valid.map_or(start.elapsed() < Duration::from_secs(8), |t: Instant| {
        t.elapsed() < Duration::from_secs(seconds)
    }) {
        let mut info = DXGI_OUTDUPL_FRAME_INFO::default();
        let mut surface = None;
        let held_window_frame;
        match &reader.source {
            Source::Window(pool, _, rx, _) => {
                if rx.recv_timeout(Duration::from_millis(50)).is_err() {
                    continue;
                }
                held_window_frame = match pool.TryGetNextFrame() {
                    Ok(frame) => frame,
                    Err(e) if e.code() == windows::Win32::Foundation::E_POINTER => continue,
                    Err(e) => return Err(e.into()),
                };
                let size = held_window_frame.ContentSize()?;
                if (size.Width, size.Height) != (3840, 2160) {
                    return Err("WGC window resized during sample".into());
                }
                info.LastPresentTime = held_window_frame.SystemRelativeTime()?.Duration;
                info.AccumulatedFrames = 1;
                let access: IDirect3DDxgiInterfaceAccess = held_window_frame.Surface()?.cast()?;
                surface = Some(unsafe { access.GetInterface::<IDXGIResource>()? });
            }
            Source::Desktop(output) => {
                match unsafe { output.AcquireNextFrame(50, &mut info, &mut surface) } {
                    Err(e) if e.code() == DXGI_ERROR_WAIT_TIMEOUT => continue,
                    other => other?,
                }
            }
        };
        let sample = if info.LastPresentTime == 0 {
            Ok(None)
        } else {
            // Verify that the named window still covers both marker columns before readback.
            let visible = screen_rect(hwnd)? == rect
                && (window_only
                    || [40, 3624, 3800].iter().all(|x| {
                        [173, 801, 1269, 1853].iter().all(|y| unsafe {
                            GetAncestor(
                                WindowFromPoint(POINT {
                                    x: rect.left + x,
                                    y: rect.top + y,
                                }),
                                GA_ROOT,
                            ) == hwnd
                        })
                    }));
            if !visible {
                Err("the viewer's physical marker area is occluded".into())
            } else {
                reader
                    .read(surface.ok_or("empty duplication surface")?, nonce)
                    .map(Some)
            }
        };
        if let Source::Desktop(output) = &reader.source {
            unsafe { output.ReleaseFrame()? };
        }
        let Some(sample) = sample? else {
            continue;
        };
        let OfficeSample {
            tick,
            draw,
            rail,
            guard,
        } = &sample;
        desktops += 1;
        if rail.iter().all(|r| *r == rail[0]) {
            flat_rails += 1;
        }
        best_matching_rows =
            best_matching_rows.max(rail.iter().zip(expected).filter(|(a, b)| **a == *b).count());
        let errors = rail
            .iter()
            .zip(ROWS)
            .map(|(&gray, y)| y.abs_diff(gray_row(gray)));
        nearest_max_row_error = nearest_max_row_error.min(errors.max().unwrap());
        let consistent = tick.iter().all(|v| *v == tick[0]) && draw.iter().all(|v| *v == draw[0]);
        let fine_rail_valid = *rail == expected;
        // Start at the same first exact fine rail as before. The new guard
        // cannot delay the clock and thereby hide early failures.
        if fine_rail_valid {
            first_valid.get_or_insert_with(Instant::now);
        }
        let guard_valid = guard
            .as_ref()
            .is_none_or(|guard| guard.iter().all(|stripe| stripe.bad_bits == 0));
        if !fine_rail_valid || !guard_valid {
            if let Some(first) = first_valid {
                invalid += 1;
                let mask = rail
                    .iter()
                    .zip(expected)
                    .enumerate()
                    .fold(0, |mask, (index, (got, want))| {
                        mask | (usize::from(*got == want) << index)
                    });
                invalid_row_masks[mask] += 1;
                invalid_consistent += u32::from(consistent);
                marker_errors.record(&sample, expected, consistent);
                let time = first.elapsed().as_micros() as u64;
                first_invalid_us.get_or_insert(time);
                last_invalid_us = Some(time);
            }
            continue;
        }
        let t = first_valid.expect("fine rail valid");
        observations += 1;
        accumulated += info.AccumulatedFrames.saturating_sub(1);
        if !consistent {
            mixed += 1;
            if nonce.is_some() && mixed_stripe_captures.len() < MIXED_STRIPE_CAPTURE_LIMIT {
                mixed_stripe_captures.push((
                    t.elapsed().as_micros() as u64,
                    info.LastPresentTime,
                    *tick,
                    *draw,
                ));
            }
        } else if last_word.is_none_or(|v| v != draw[0]) {
            events.push((
                t.elapsed().as_micros() as u64,
                info.LastPresentTime,
                tick[0],
                draw[0],
            ));
            last_word = Some(draw[0]);
        } else if window_only && guard.is_some() {
            // Repeated source IDs are evidence only after the full nonce
            // and coherent-stripe checks. Capture timestamps use the same
            // 100-nanosecond QPC clock as the distinct visible captures.
            same_draw_capture_count += 1;
            if same_draw_captures.len() < SAME_DRAW_CAPTURE_LIMIT {
                same_draw_captures.push((
                    t.elapsed().as_micros() as u64,
                    info.LastPresentTime,
                    tick[0],
                    draw[0],
                ));
            }
        }
    }
    let elapsed = first_valid
        .ok_or_else(|| format!("the physical screen did not authenticate the office fixture: {desktops} desktop updates, {flat_rails} constant rails, at most {best_matching_rows}/4 exact rows; smallest max row error {nearest_max_row_error}"))?
        .elapsed()
        .as_secs_f64();
    let mut report = json!({"seconds":elapsed,"surfaceSamples":observations,"unverifiedAfterStart":invalid,
        "unverifiedMatchingRowMasks":invalid_row_masks,"unverifiedConsistentDrawTick":invalid_consistent,
        "fineRailFailuresAfterStart":marker_errors.fine,
        "fineRailBitErrorsByStripeLowToHigh":marker_errors.fine_rails,
        "fineRailMaxAbsRowErrorByStripe":marker_errors.fine_max_row_error,
        "officeGuard":nonce.map(|_|json!({
            "guardFailuresAfterStart":marker_errors.guard,
            "fineRailFailuresWithMatchingGuardAndConsistentFrame":marker_errors.fine_with_robust_frame,
            "guardMatchingStripeMasksAmongUnverified":marker_errors.guard_matching_masks,
            "guardCenterBitErrorsByStripe":marker_errors.guard_center_bad_bits,
            "bestVerticalOffsetHistogramByStripeMinus8To8":marker_errors.guard_offsets,
            "maxBestFitMismatchedRowsByStripe":marker_errors.guard_max_best_errors,
            "maxUnshiftedMismatchedRowsByStripe":marker_errors.guard_max_unshifted_errors,
        })),
        "firstUnverifiedElapsedUs":first_invalid_us,"lastUnverifiedElapsedUs":last_invalid_us,
        "captureDevice":reader.capture_device,
        "capturePixelFormat":if reader.fp16 {"RGBA16F scRGB"} else {"BGRA8"},
        "sameDrawCaptures":same_draw_captures,"sameDrawCaptureCount":same_draw_capture_count,
        "sameDrawCapturesTruncated":same_draw_capture_count > same_draw_captures.len() as u64,
        "mixedStripeSamples":mixed,"coalescedDesktopUpdates":if window_only {None} else {Some(accumulated)},"visibleCaptures":events});
    if nonce.is_some() {
        report["mixedStripeCaptures"] = json!(mixed_stripe_captures);
        report["mixedStripeCapturesTruncated"] =
            json!(mixed as usize > mixed_stripe_captures.len());
    }
    if let Some(cadence) = &reader.office_wgc_cadence {
        report["wgcCadence"] = cadence.report();
    }
    println!("{report}");
    Ok(())
}

fn main() {
    if let Err(error) = run() {
        eprintln!("{error}");
        std::process::exit(1);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn guard_binds_each_stripe_to_both_current_frame_markers() {
        let baseline = guard_word(0x1234_5678, 0, 0x005a, 0xfe01);
        assert_eq!(baseline, 0x7202_2f9b);
        assert_ne!(baseline, guard_word(0x1234_5678, 3, 0x005a, 0xfe01));
        assert_ne!(baseline, guard_word(0x1234_5678, 0, 0x005b, 0xfe01));
        assert_ne!(baseline, guard_word(0x1234_5678, 0, 0x005a, 0xfe02));
    }

    #[test]
    fn tall_guard_can_measure_shift_even_with_unchanged_center_bits() {
        let expected = 0x93f2_2ca5;
        for shift in [-2_i8, 0, 2] {
            let observed = std::array::from_fn(|row| {
                let source =
                    (row as isize - isize::from(shift)).clamp(0, GUARD_HEIGHT as isize - 1);
                guard_bit(expected, source as usize)
            });
            assert!((0..32).all(|bit| {
                let row = bit * GUARD_CELL + GUARD_CELL / 2;
                observed[row] == guard_bit(expected, row)
            }));
            let result = guard_alignment(expected, &observed);
            assert_eq!(result.offset, shift);
            assert_eq!(result.best_errors, 0);
            assert_eq!(result.unshifted_errors == 0, shift == 0);
        }
    }

    #[test]
    fn separately_reports_fine_row_error_even_when_every_tall_guard_matches() {
        let expected = ROWS.map(|y| (y ^ (y >> 1)) as u16);
        let mut changed = expected;
        changed[0] ^= 1;
        changed[3] ^= 1;
        let sample = OfficeSample {
            tick: [100; 4],
            draw: [98; 4],
            rail: changed,
            guard: Some(
                [GuardMatch {
                    bad_bits: 0,
                    alignment: Some(GuardAlignment {
                        offset: 0,
                        best_errors: 0,
                        unshifted_errors: 0,
                    }),
                }; 4],
            ),
        };
        let mut info = MarkerErrors::default();
        info.record(&sample, expected, true);
        assert_eq!(info.fine, 1);
        assert_eq!(info.fine_rails[0][0], 1);
        assert_eq!(info.fine_rails[3][0], 1);
        assert_eq!(info.fine_max_row_error, [1, 0, 0, 1]);
        assert_eq!(info.guard, 0);
        assert_eq!(info.fine_with_robust_frame, 1);
        assert_eq!(info.guard_matching_masks[15], 1);
        assert!(
            info.guard_offsets
                .iter()
                .all(|offsets| offsets[GUARD_RADIUS as usize] == 1)
        );
    }
}
