//! Read only the identity guards and synthetic seam/text patches of the test HWND.
use serde_json::{Value, json};
use std::{
    io::Read,
    sync::mpsc::{Receiver, sync_channel},
    time::{Duration, Instant},
};
use windows::{
    Foundation::TypedEventHandler,
    Graphics::{
        Capture::{Direct3D11CaptureFramePool, GraphicsCaptureItem, GraphicsCaptureSession},
        DirectX::{Direct3D11::IDirect3DDevice, DirectXPixelFormat},
    },
    Win32::{
        Foundation::{E_POINTER, HMODULE, HWND, RECT},
        Graphics::{
            Direct3D::{D3D_DRIVER_TYPE_HARDWARE, D3D_DRIVER_TYPE_WARP},
            Direct3D11::*,
            Dxgi::{Common::*, IDXGIDevice},
        },
        System::WinRT::{
            Direct3D11::{CreateDirect3D11DeviceFromDXGIDevice, IDirect3DDxgiInterfaceAccess},
            Graphics::Capture::IGraphicsCaptureItemInterop,
            RO_INIT_MULTITHREADED, RoInitialize,
        },
        UI::{
            HiDpi::{
                DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, GetDpiForWindow,
                SetProcessDpiAwarenessContext,
            },
            WindowsAndMessaging::{
                GetClientRect, GetWindowThreadProcessId, IsIconic, IsWindowVisible,
            },
        },
    },
    core::Interface,
};

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;
const CLIENT: [i32; 2] = [3840, 2160];
const MEDIA_HEIGHT: u32 = 2100;
const MEDIA_TOP: u32 = 2;
const TEXT_X: u32 = 640;
const TEXT_Y: u32 = 320;
const GLYPH_W: u32 = 432;
const GLYPH_H: u32 = 288;
const FIRST_NONCE_BIT: u32 = 32;
const NONCE_BITS: u32 = 64;
const NONCE_SCAN_W: u32 = FIRST_NONCE_BIT + (NONCE_BITS - 1) * 8 + 1;
const BAND_ROWS: usize = 7;
const SAMPLE_ROWS: u32 = 3;
const PATCH_WIDTH: u32 = 5;
const RAIL_X: u32 = 3840 - 216;
const PATCH_CENTERS: [u32; 5] = [3231, 3293, 3355, 3417, 3458];
#[derive(Clone, Copy)]
enum Format {
    Fp16,
    Bgra8,
}

#[derive(Clone, Copy)]
enum FixturePhase {
    Static,
    Moving,
}

impl FixturePhase {
    fn name(self) -> &'static str {
        match self {
            Self::Static => "static",
            Self::Moving => "moving",
        }
    }
}

impl Format {
    fn pixel_format(self) -> (DirectXPixelFormat, DXGI_FORMAT) {
        match self {
            Self::Fp16 => (
                DirectXPixelFormat::R16G16B16A16Float,
                DXGI_FORMAT_R16G16B16A16_FLOAT,
            ),
            Self::Bgra8 => (
                DirectXPixelFormat::B8G8R8A8UIntNormalized,
                DXGI_FORMAT_B8G8R8A8_UNORM,
            ),
        }
    }
}

fn guard_window(hwnd: HWND, pid: u32) -> Result<()> {
    let mut actual_pid = 0;
    let mut rect = RECT::default();
    // SAFETY: This validates the OS HWND and only writes local POD output.
    unsafe {
        GetWindowThreadProcessId(hwnd, Some(&mut actual_pid));
        GetClientRect(hwnd, &mut rect)?;
        if actual_pid != pid
            || pid == 0
            || !IsWindowVisible(hwnd).as_bool()
            || IsIconic(hwnd).as_bool()
            || GetDpiForWindow(hwnd) != 144
            || [rect.right, rect.bottom] != CLIENT
        {
            return Err("The expected 3840×2160 Studio test window at 150% was unavailable".into());
        }
    }
    Ok(())
}

struct WindowCapture {
    pool: Direct3D11CaptureFramePool,
    session: GraphicsCaptureSession,
    arrived: Receiver<()>,
    token: i64,
    staging: ID3D11Texture2D,
    ctx: ID3D11DeviceContext,
    format: Format,
    adapter: &'static str,
}

impl WindowCapture {
    fn open(hwnd: HWND, format: Format) -> Result<Self> {
        // SAFETY: Only the explicitly validated HWND is offered to WGC.
        unsafe {
            RoInitialize(RO_INIT_MULTITHREADED)?;
            let interop: IGraphicsCaptureItemInterop =
                windows::core::factory::<GraphicsCaptureItem, _>()?;
            let item: GraphicsCaptureItem = interop.CreateForWindow(hwnd)?;
            let size = item.Size()?;
            if [size.Width, size.Height] != CLIENT {
                return Err("The WGC content size did not match the guarded client".into());
            }
            let create_device = |driver| -> Result<_> {
                let mut device = None;
                let mut ctx = None;
                D3D11CreateDevice(
                    None,
                    driver,
                    HMODULE::default(),
                    D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                    None,
                    D3D11_SDK_VERSION,
                    Some(&mut device),
                    None,
                    Some(&mut ctx),
                )?;
                let device = device.ok_or("No capture device")?;
                let ctx = ctx.ok_or("No capture context")?;
                let dxgi: IDXGIDevice = device.cast()?;
                let winrt: IDirect3DDevice = CreateDirect3D11DeviceFromDXGIDevice(&dxgi)?.cast()?;
                Ok((device, ctx, winrt))
            };
            // The device is for measurement only; the Studio renderer stays active.
            let ((device, ctx, winrt), adapter) = match create_device(D3D_DRIVER_TYPE_HARDWARE) {
                Ok(devices) => (devices, "hardware"),
                Err(hardware) => (
                    create_device(D3D_DRIVER_TYPE_WARP).map_err(|warp| {
                        format!("WGC device failed (hardware: {hardware}; WARP: {warp})")
                    })?,
                    "WARP",
                ),
            };
            let (pixel_format, texture_format) = format.pixel_format();
            let desc = D3D11_TEXTURE2D_DESC {
                Width: NONCE_SCAN_W,
                Height: GLYPH_H + 3 * (BAND_ROWS as u32),
                MipLevels: 1,
                ArraySize: 1,
                Format: texture_format,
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
            let staging = staging.ok_or("No staging texture")?;
            let pool =
                Direct3D11CaptureFramePool::CreateFreeThreaded(&winrt, pixel_format, 2, size)?;
            let session = pool.CreateCaptureSession(&item)?;
            session.SetIsCursorCaptureEnabled(false)?;
            let (tx, arrived) = sync_channel(2);
            let token = pool.FrameArrived(&TypedEventHandler::new(move |_, _| {
                let _ = tx.try_send(());
                Ok(())
            }))?;
            let capture = Self {
                pool,
                session,
                arrived,
                token,
                staging,
                ctx,
                format,
                adapter,
            };
            capture.session.StartCapture()?;
            Ok(capture)
        }
    }

    fn copy(&self, source: &ID3D11Texture2D, region: [u32; 4], destination: [u32; 2]) {
        let [x, y, w, h] = region;
        let [dx, dy] = destination;
        let area = D3D11_BOX {
            left: x,
            right: x + w,
            top: y + MEDIA_TOP,
            bottom: y + MEDIA_TOP + h,
            front: 0,
            back: 1,
        };
        // SAFETY: Callers specify only the fixed, in-bounds synthetic regions.
        unsafe {
            self.ctx
                .CopySubresourceRegion(&self.staging, 0, dx, dy, 0, source, 0, Some(&area))
        };
    }

    fn read<T>(&self, inspect: impl FnOnce(&Mapped<'_>) -> T) -> Result<T> {
        let mut layout = D3D11_MAPPED_SUBRESOURCE::default();
        // SAFETY: The staging texture is this thread's and remains mapped only for inspect.
        unsafe {
            self.ctx
                .Map(&self.staging, 0, D3D11_MAP_READ, 0, Some(&mut layout))?
        };
        let mapped = Mapped {
            capture: self,
            layout,
        };
        Ok(inspect(&mapped))
    }

    fn identity(
        &self,
        source: &ID3D11Texture2D,
        nonce: u64,
        phase: FixturePhase,
    ) -> Result<Identity> {
        self.copy(source, [356, 124, 97, 1], [0, 0]);
        self.copy(source, [356, 156, 97, 1], [0, 1]);
        self.copy(source, [TEXT_X + 12, TEXT_Y + 12, NONCE_SCAN_W, 1], [0, 2]);
        self.copy(source, [TEXT_X + 12, TEXT_Y + 324, NONCE_SCAN_W, 1], [0, 3]);
        self.read(|pixels| authenticate(|x, y| pixels.rgb(x, y), nonce, phase))
    }

    fn quality(
        &self,
        source: &ID3D11Texture2D,
        stride: u32,
        black: f64,
        white: f64,
        reference: &[u8],
    ) -> Result<Value> {
        self.copy(source, [TEXT_X + 12, TEXT_Y + 24, GLYPH_W, GLYPH_H], [0, 0]);
        for seam in 0..3 {
            let at = stride * (seam + 1);
            let dst = GLYPH_H + seam * BAND_ROWS as u32;
            for (i, x) in PATCH_CENTERS.into_iter().enumerate() {
                self.copy(
                    source,
                    [x - 2, at - SAMPLE_ROWS, PATCH_WIDTH, 2 * SAMPLE_ROWS],
                    [i as u32 * PATCH_WIDTH, dst],
                );
            }
            self.copy(
                source,
                [RAIL_X, at - SAMPLE_ROWS, 192, BAND_ROWS as u32],
                [32, dst],
            );
        }
        let contrast = white - black;
        let observed = |value: f64| srgb(((value - black) / contrast).clamp(0.0, 1.0));
        let threshold = black + contrast * 0.5;
        self.read(|pixels| {
            let band_rows = GLYPH_H / 4;
            let font_metrics = [9, 11, 13, 15].into_iter().enumerate().map(|(group, size)| {
                let mut actual = Vec::new();
                for y in group as u32 * band_rows..(group as u32 + 1) * band_rows {
                    for x in 0..GLYPH_W {
                        let measured = luma(pixels.rgb(x, y));
                        actual.push(measured);
                    }
                }
                let start = group * band_rows as usize * GLYPH_W as usize;
                let source = &reference[start..start + actual.len()];
                let (recall, f1, source_contrast, local_contrast) =
                    glyph_metrics(source, &actual, observed);
                json!({"macLogicalPoints":size,"referenceStrokePixels":source.iter().filter(|&&v| v>127).count(),
                       "strokeRecall":round(recall),"strokeF1":round(f1),
                       "sourceReferenceContrast8bit":round(source_contrast),
                       "windowContrast8bit":round(local_contrast)})
            }).collect::<Vec<_>>();
            let seams = (0..3).map(|seam| {
                let at = (seam + 1) * stride;
                let dst = GLYPH_H + seam * BAND_ROWS as u32;
                let max_row_error = (0..BAND_ROWS as u32).map(|row| {
                    let mut gray = (0..12).fold(0, |code, bit| {
                        let bright = luma(pixels.rgb(32 + bit * 16 + 7, dst + row)) > threshold;
                        code | (u32::from(bright) << bit)
                    });
                    let mut value = 0;
                    while gray != 0 {
                        value ^= gray;
                        gray >>= 1;
                    }
                    value.abs_diff(at - SAMPLE_ROWS + row)
                }).max().unwrap_or_default();
                let colors = PATCH_CENTERS.into_iter().enumerate().map(|(i, x)| {
                    let left = i as u32 * PATCH_WIDTH;
                    let mean = |first| {
                        let mut total = [0.0; 3];
                        for row in first..first + SAMPLE_ROWS {
                            for col in left..left + PATCH_WIDTH {
                                for (sum, value) in total.iter_mut().zip(pixels.rgb(col, row)) {
                                    *sum += (value - black) / contrast;
                                }
                            }
                        }
                        total.map(|value| value / f64::from(PATCH_WIDTH * SAMPLE_ROWS))
                    };
                    let before = mean(dst);
                    let after = mean(dst + SAMPLE_ROWS);
                    let delta = std::array::from_fn::<_, 3, _>(|channel| round(after[channel] - before[channel]));
                    json!({"centerX":x,"fixtureColor":if i < 4 {"sRGB solid"} else {"Display P3 magenta"},
                        "before":before.map(round),"after":after.map(round),"step":delta})
                }).collect::<Vec<_>>();
                json!({"backingRow":at,"maxDecodedRailErrorPixels":max_row_error,"patches":colors})
            }).collect::<Vec<_>>();
            let units = match self.format {
                Format::Fp16 => "WGC RGBA16F, linear scRGB RGB relative to this frame's synthetic black=0 and white=1",
                Format::Bgra8 => "WGC BGRA8, channel values linearized with sRGB for relative same-window comparisons",
            };
            json!({"matchingNonceRows":2,"captureAdapter":self.adapter,"clientPixels":CLIENT,"dpr":1.5,
                   "physicalImage":[0,MEDIA_TOP,3840,MEDIA_HEIGHT],
                   "units":units,"wideGamutMeasurable":matches!(self.format, Format::Fp16),
                   "referenceBlackLuma":round(black),"referenceWhiteLuma":round(white),
                   "seams":seams,"glyphs":font_metrics})
        })
    }
}

impl Drop for WindowCapture {
    fn drop(&mut self) {
        let _ = self.pool.RemoveFrameArrived(self.token);
        let _ = self.session.Close();
        let _ = self.pool.Close();
    }
}

struct Mapped<'a> {
    capture: &'a WindowCapture,
    layout: D3D11_MAPPED_SUBRESOURCE,
}

impl Mapped<'_> {
    fn rgb(&self, x: u32, y: u32) -> [f64; 3] {
        let bytes_per_pixel = match self.capture.format {
            Format::Fp16 => 8,
            Format::Bgra8 => 4,
        };
        let offset = (y * self.layout.RowPitch + x * bytes_per_pixel) as usize;
        // SAFETY: Consumers read only pixels copied into in-bounds staging regions.
        let ptr = unsafe { self.layout.pData.cast::<u8>().add(offset) };
        match self.capture.format {
            Format::Fp16 => std::array::from_fn(|i| {
                let bits = unsafe { ptr.add(i * 2).cast::<u16>().read_unaligned() };
                half(bits)
            }),
            Format::Bgra8 => std::array::from_fn(|i| {
                let code = unsafe { ptr.add(2 - i).read() };
                linear(f64::from(code) / 255.0)
            }),
        }
    }
}

impl Drop for Mapped<'_> {
    fn drop(&mut self) {
        // SAFETY: Matches the unique successful Map by WindowCapture::read.
        unsafe { self.capture.ctx.Unmap(&self.capture.staging, 0) };
    }
}

fn half(bits: u16) -> f64 {
    let sign = u32::from(bits & 0x8000) << 16;
    let exponent = u32::from((bits >> 10) & 31);
    let mantissa = u32::from(bits & 1023);
    if exponent == 0 {
        return if sign == 0 { 1.0 } else { -1.0 } * f64::from(mantissa) / 16_777_216.0;
    }
    let exponent = if exponent == 31 { 255 } else { exponent + 112 };
    f64::from(f32::from_bits(sign | (exponent << 23) | (mantissa << 13)))
}

fn luma([r, g, b]: [f64; 3]) -> f64 {
    0.2126 * r + 0.7152 * g + 0.0722 * b
}

fn srgb(v: f64) -> f64 {
    if v <= 0.0031308 {
        v * 12.92
    } else {
        v.powf(1.0 / 2.4) * 1.055 - 0.055
    }
}

fn linear(v: f64) -> f64 {
    if v <= 0.04045 {
        v / 12.92
    } else {
        ((v + 0.055) / 1.055).powf(2.4)
    }
}

fn round(v: f64) -> f64 {
    (v * 100_000.0).round() / 100_000.0
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum GuardMiss {
    PatchContrast,
    SeamColors,
    Phase,
    Nonce,
}

type Identity = std::result::Result<(f64, f64), GuardMiss>;

fn authenticate(pixel: impl Fn(u32, u32) -> [f64; 3], nonce: u64, phase: FixturePhase) -> Identity {
    let black = luma(pixel(0, 2));
    let white = luma(pixel(16, 2));
    let contrast = white - black;
    if !contrast.is_finite() || contrast < 0.1 {
        return Err(GuardMiss::PatchContrast);
    }
    let relative = |value| (value - black) / contrast;
    for (i, low) in [1, 0, 2, 2, 1, 0].into_iter().enumerate() {
        if !pixel((i % 3) as u32 * 32, (i / 3) as u32)
            .into_iter()
            .enumerate()
            .all(|(c, v)| {
                let value = relative(v);
                if c == low { value < 0.24 } else { value > 0.32 }
            })
        {
            return Err(GuardMiss::SeamColors);
        }
    }
    let [dark_row, light_row] = match phase {
        FixturePhase::Static => [0, 1],
        FixturePhase::Moving => [1, 0],
    };
    let dark = relative(luma(pixel(96, dark_row)));
    let light = relative(luma(pixel(96, light_row)));
    if !dark.is_finite() || !light.is_finite() || dark > 0.2 || light < 0.7 {
        return Err(GuardMiss::Phase);
    }
    for row in 0..2 {
        let mut decoded = 0_u64;
        for i in 0..NONCE_BITS {
            let value = relative(luma(pixel(FIRST_NONCE_BIT + 8 * i, row + 2)));
            let bit = if value < 0.35 {
                1
            } else if value > 0.65 {
                0
            } else {
                return Err(GuardMiss::Nonce);
            };
            decoded = (decoded << 1) | bit;
        }
        if decoded != if row == 0 { nonce } else { !nonce } {
            return Err(GuardMiss::Nonce);
        }
    }
    Ok((black, white))
}

fn glyph_metrics(
    reference: &[u8],
    observed: &[f64],
    normalize: impl Fn(f64) -> f64,
) -> (f64, f64, f64, f64) {
    let mut true_stroke = 0;
    let mut actual_stroke = 0;
    let mut reference_levels = Vec::new();
    let mut actual_levels = Vec::new();
    for (&expected, &value) in reference.iter().zip(observed) {
        let measured = normalize(value);
        let stroke = measured > 0.5;
        actual_stroke += usize::from(stroke);
        if expected > 127 {
            true_stroke += usize::from(stroke);
            reference_levels.push(f64::from(expected));
            actual_levels.push(255.0 * measured);
        }
    }
    let total = reference_levels.len();
    fn median(levels: &mut [f64]) -> f64 {
        levels.sort_by(f64::total_cmp);
        if levels.is_empty() {
            return 0.0;
        }
        (levels[(levels.len() - 1) / 2] + levels[levels.len() / 2]) * 0.5
    }
    (
        true_stroke as f64 / total.max(1) as f64,
        2.0 * true_stroke as f64 / (total + actual_stroke).max(1) as f64,
        median(&mut reference_levels),
        median(&mut actual_levels),
    )
}

fn run() -> Result<Value> {
    let args: Vec<_> = std::env::args().skip(1).collect();
    let [hwnd, pid, stride, nonce, format, phase @ ..] = args.as_slice() else {
        return Err(
            "Expected Studio test HWND, PID, seam row stride, fixture nonce and capture format"
                .into(),
        );
    };
    let phase = match phase {
        [] => FixturePhase::Static,
        [value] if value == "static" => FixturePhase::Static,
        [value] if value == "moving" => FixturePhase::Moving,
        _ => return Err("Expected moving or static fixture phase".into()),
    };
    let format = match format.as_str() {
        "fp16" => Format::Fp16,
        "bgra8" => Format::Bgra8,
        _ => return Err("Unknown WGC capture format".into()),
    };
    let hwnd = HWND(hwnd.parse::<usize>()? as *mut _);
    let pid = pid.parse::<u32>()?;
    let stride = stride.parse::<u32>()?;
    if !(525..=695).contains(&stride) {
        return Err("Invalid stripe stride for this fixture".into());
    }
    let nonce = u64::from_str_radix(nonce, 16)?;
    let length = (GLYPH_W * GLYPH_H) as usize;
    let mut reference = Vec::new();
    std::io::stdin()
        .take((length + 1) as u64)
        .read_to_end(&mut reference)?;
    if reference.len() != length {
        return Err("Invalid synthetic glyph reference size".into());
    }
    unsafe { SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2)? };
    guard_window(hwnd, pid)?;
    let capture = WindowCapture::open(hwnd, format)?;
    let deadline = Instant::now() + Duration::from_secs(8);
    let mut misses = [0; 4];
    while Instant::now() < deadline {
        if capture
            .arrived
            .recv_timeout(Duration::from_millis(100))
            .is_err()
        {
            continue;
        }
        guard_window(hwnd, pid)?;
        let frame = match capture.pool.TryGetNextFrame() {
            Ok(frame) => frame,
            Err(error) if error.code() == E_POINTER => continue,
            Err(error) => return Err(error.into()),
        };
        let size = frame.ContentSize()?;
        if [size.Width, size.Height] != CLIENT {
            return Err("WGC window changed size".into());
        }
        let access: IDirect3DDxgiInterfaceAccess = frame.Surface()?.cast()?;
        let texture: ID3D11Texture2D = unsafe { access.GetInterface()? };
        let (black, white) = match capture.identity(&texture, nonce, phase)? {
            Ok(patches) => patches,
            Err(reason) => {
                misses[reason as usize] += 1;
                continue;
            }
        };
        let mut result = capture.quality(&texture, stride, black, white, &reference)?;
        result["fixturePhase"] = json!(phase.name());
        result["staticFixtureMarker"] = json!(matches!(phase, FixturePhase::Static));
        guard_window(hwnd, pid)?;
        return Ok(result);
    }
    let [contrast, colors, phase, nonce] = misses;
    Err(format!("The scoped WGC frame did not authenticate (contrast {contrast}, seam colors {colors}, phase {phase}, nonce {nonce})").into())
}

fn main() {
    match run() {
        Ok(result) => println!("{result}"),
        Err(error) => {
            eprintln!("{error}");
            std::process::exit(1);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fp16_retains_out_of_gamut_colors() {
        assert_eq!(half(0xbc00), -1.0);
        assert_eq!(half(0x4000), 2.0);
        assert_eq!(half(1), 1.0 / 16_777_216.0);
        assert!(half(0x7e00).is_nan());
    }

    #[test]
    fn identity_requires_both_nonce_strips_and_static_color_marker() {
        let nonce = 0x0123_4567_89ab_cdef_u64;
        let synthetic = |x, y| {
            assert!(x < NONCE_SCAN_W);
            match (x, y) {
                (0, 2) | (96, 0) => [0.0; 3],
                (16, 2) | (96, 1) => [1.0; 3],
                (_, 0 | 1) => {
                    let mut color = [1.0; 3];
                    color[[1, 0, 2, 2, 1, 0][(y * 3 + x / 32) as usize]] = 0.0;
                    color
                }
                (_, 2 | 3) => {
                    let word = if y == 2 { nonce } else { !nonce };
                    let bit = (word >> (63 - (x - 32) / 8)) & 1;
                    [if bit == 1 { 0.0 } else { 1.0 }; 3]
                }
                _ => unreachable!(),
            }
        };
        assert_eq!(
            authenticate(synthetic, nonce, FixturePhase::Static),
            Ok((0.0, 1.0))
        );
        assert_eq!(
            authenticate(synthetic, nonce ^ 1, FixturePhase::Static),
            Err(GuardMiss::Nonce)
        );
        assert!(
            authenticate(
                |x, y| if y == 3 { [0.0; 3] } else { synthetic(x, y) },
                nonce,
                FixturePhase::Static,
            )
            .is_err()
        );
        let moving = |x, y| match (x, y) {
            (96, 0) => [1.0; 3],
            (96, 1) => [0.0; 3],
            _ => synthetic(x, y),
        };
        assert_eq!(
            authenticate(moving, nonce, FixturePhase::Moving),
            Ok((0.0, 1.0))
        );
        assert_eq!(
            authenticate(moving, nonce, FixturePhase::Static),
            Err(GuardMiss::Phase)
        );
        assert_eq!(
            authenticate(synthetic, nonce, FixturePhase::Moving),
            Err(GuardMiss::Phase)
        );
    }

    #[test]
    fn normalized_glyph_metrics_detect_stroke_loss() {
        assert_eq!(
            glyph_metrics(&[0, 140, 255], &[0.0, 0.55, 1.0], |v| v).0,
            1.0
        );
        assert_eq!(
            glyph_metrics(&[0, 140, 255], &[0.0, 0.45, 1.0], |v| v).0,
            0.5
        );
    }
}
