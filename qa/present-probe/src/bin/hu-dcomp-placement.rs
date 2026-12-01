//! Read only guarded color markers in a disposable viewer window.

use std::{
    sync::mpsc::sync_channel,
    time::{Duration, Instant},
};

use windows::{
    Foundation::TypedEventHandler,
    Graphics::{
        Capture::{Direct3D11CaptureFramePool, GraphicsCaptureItem},
        DirectX::{Direct3D11::IDirect3DDevice, DirectXPixelFormat},
    },
    Win32::{
        Foundation::{HMODULE, HWND, POINT, RECT},
        Graphics::{
            Direct3D::{D3D_DRIVER_TYPE_UNKNOWN, D3D_DRIVER_TYPE_WARP},
            Direct3D11::*,
            Dxgi::{Common::*, *},
            Gdi::{ClientToScreen, MONITOR_DEFAULTTONEAREST, MonitorFromWindow},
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
    core::{HRESULT, Interface},
};

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;
const GUARD: [[u32; 2]; 4] = [[12, 12], [24, 12], [12, 24], [24, 24]];
const DWMWA_EXTENDED_FRAME_BOUNDS: u32 = 9;

#[link(name = "dwmapi")]
unsafe extern "system" {
    fn DwmGetWindowAttribute(hwnd: HWND, attribute: u32, value: *mut RECT, size: u32) -> HRESULT;
}

fn classify([b, g, r, _]: [u8; 4]) -> &'static str {
    if r > 90 && i16::from(r) - i16::from(g.max(b)) > 50 {
        "red"
    } else if g > 90 && i16::from(g) - i16::from(r.max(b)) > 50 {
        "green"
    } else if b > 90 && i16::from(b) - i16::from(r.max(g)) > 50 {
        "blue"
    } else if r.min(g).min(b) > 155 {
        "white"
    } else if r.max(g).max(b) < 65 {
        "dark"
    } else {
        "other"
    }
}

fn capture_adapter(hwnd: HWND) -> Result<IDXGIAdapter1> {
    // SAFETY: DXGI enumeration only queries the adapter for the test window's monitor.
    unsafe {
        let monitor = MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST);
        let factory: IDXGIFactory1 = CreateDXGIFactory1()?;
        for index in 0.. {
            let Ok(adapter) = factory.EnumAdapters1(index) else {
                break;
            };
            for output in 0.. {
                let Ok(output) = adapter.EnumOutputs(output) else {
                    break;
                };
                if output.GetDesc()?.Monitor == monitor {
                    return Ok(adapter);
                }
            }
        }
    }
    Err("No graphics adapter owns the disposable Studio monitor".into())
}

fn sample() -> Result<()> {
    let args: Vec<_> = std::env::args().skip(1).collect();
    let [hwnd, pid, selection] = args.as_slice() else {
        return Err("Expected a test HWND, PID, and JSON points or original-center".into());
    };
    let hwnd = HWND(hwnd.parse::<usize>()? as *mut _);
    let pid: u32 = pid.parse()?;
    let original_center = selection == "original-center";
    // SAFETY: The PID and layout guards bind capture to the disposable fixture.
    unsafe {
        SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2)?;
        let mut actual_pid = 0;
        let mut rect = RECT::default();
        GetWindowThreadProcessId(hwnd, Some(&mut actual_pid));
        GetClientRect(hwnd, &mut rect)?;
        if pid == 0
            || actual_pid != pid
            || IsIconic(hwnd).as_bool()
            || !IsWindowVisible(hwnd).as_bool()
        {
            return Err("The guarded viewer test HWND is not visible".into());
        }
        let (guard, points) = if original_center {
            (
                &[][..],
                vec![[rect.right as u32 / 2, rect.bottom as u32 / 2]],
            )
        } else {
            let points: Vec<[u32; 2]> = serde_json::from_str(selection)?;
            if points.is_empty() || points.len() > 12 {
                return Err("Invalid bounded test sample list".into());
            }
            (&GUARD[..], points)
        };
        let dpi = GetDpiForWindow(hwnd);
        RoInitialize(RO_INIT_MULTITHREADED).map_err(|e| format!("WinRT initialization: {e}"))?;
        let interop: IGraphicsCaptureItemInterop =
            windows::core::factory::<GraphicsCaptureItem, _>()?;
        let item: GraphicsCaptureItem = interop
            .CreateForWindow(hwnd)
            .map_err(|e| format!("Scoped capture item: {e}"))?;
        let size = item.Size()?;
        let mut client_origin = POINT::default();
        let mut frame_bounds = RECT::default();
        DwmGetWindowAttribute(
            hwnd,
            DWMWA_EXTENDED_FRAME_BOUNDS,
            &mut frame_bounds,
            size_of::<RECT>() as u32,
        )
        .ok()?;
        if !ClientToScreen(hwnd, &mut client_origin).as_bool()
            || [size.Width, size.Height]
                != [
                    frame_bounds.right - frame_bounds.left,
                    frame_bounds.bottom - frame_bounds.top,
                ]
        {
            return Err(format!(
                "Capture extent {size:?} does not match the test window {frame_bounds:?}"
            )
            .into());
        }
        let dx = client_origin.x - frame_bounds.left;
        let dy = client_origin.y - frame_bounds.top;
        let projected: Vec<_> = guard
            .iter()
            .chain(&points)
            .map(|&[x, y]| {
                let projected = [i64::from(x) + i64::from(dx), i64::from(y) + i64::from(dy)];
                if x >= rect.right as u32
                    || y >= rect.bottom as u32
                    || projected[0] < 0
                    || projected[1] < 0
                    || projected[0] >= i64::from(size.Width)
                    || projected[1] >= i64::from(size.Height)
                {
                    return Err("A fixture marker falls outside the guarded client");
                }
                Ok(projected.map(|position| position as u32))
            })
            .collect::<std::result::Result<_, _>>()?;
        let adapter = capture_adapter(hwnd)?;
        let mut device = None;
        let mut context = None;
        let graphics = D3D11CreateDevice(
            &adapter,
            D3D_DRIVER_TYPE_UNKNOWN,
            HMODULE::default(),
            D3D11_CREATE_DEVICE_BGRA_SUPPORT,
            None,
            D3D11_SDK_VERSION,
            Some(&mut device),
            None,
            Some(&mut context),
        );
        if graphics.is_err() {
            D3D11CreateDevice(
                None,
                D3D_DRIVER_TYPE_WARP,
                HMODULE::default(),
                D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                None,
                D3D11_SDK_VERSION,
                Some(&mut device),
                None,
                Some(&mut context),
            )
            .map_err(|e| format!("D3D11 capture device (WARP): {e}"))?;
        }
        let device = device.ok_or("No D3D11 capture device")?;
        let context = context.ok_or("No D3D11 capture context")?;
        let dxgi: IDXGIDevice = device.cast()?;
        let winrt: IDirect3DDevice = CreateDirect3D11DeviceFromDXGIDevice(&dxgi)?.cast()?;
        let description = D3D11_TEXTURE2D_DESC {
            Width: projected.len() as u32,
            Height: 1,
            MipLevels: 1,
            ArraySize: 1,
            Format: DXGI_FORMAT_B8G8R8A8_UNORM,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Usage: D3D11_USAGE_STAGING,
            CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
            ..Default::default()
        };
        let mut staging = None;
        device
            .CreateTexture2D(&description, None, Some(&mut staging))
            .map_err(|e| format!("Staging pixels: {e}"))?;
        let staging = staging.ok_or("No staging texture")?;
        let pool = Direct3D11CaptureFramePool::CreateFreeThreaded(
            &winrt,
            DirectXPixelFormat::B8G8R8A8UIntNormalized,
            2,
            size,
        )
        .map_err(|e| format!("WGC pool: {e}"))?;
        let session = pool
            .CreateCaptureSession(&item)
            .map_err(|e| format!("WGC session: {e}"))?;
        session.SetIsCursorCaptureEnabled(false)?;
        let (send, arrive) = sync_channel(2);
        let _token = pool.FrameArrived(&TypedEventHandler::new(move |_, _| {
            let _ = send.try_send(());
            Ok(())
        }))?;
        session
            .StartCapture()
            .map_err(|e| format!("WGC start: {e}"))?;
        let deadline = Instant::now() + Duration::from_secs(3);
        let mut sampled_center = 0;
        let mut nontransparent_center = 0;
        while let Some(left) = deadline.checked_duration_since(Instant::now()) {
            if arrive.recv_timeout(left).is_err() {
                break;
            }
            let frame = pool.TryGetNextFrame()?;
            if frame.ContentSize()? != size {
                return Err("Test window resized while sampling".into());
            }
            let access: IDirect3DDxgiInterfaceAccess = frame.Surface()?.cast()?;
            let source: ID3D11Texture2D = access.GetInterface()?;
            for (index, &[x, y]) in projected.iter().enumerate() {
                let area = D3D11_BOX {
                    left: x,
                    top: y,
                    front: 0,
                    right: x + 1,
                    bottom: y + 1,
                    back: 1,
                };
                context.CopySubresourceRegion(
                    &staging,
                    0,
                    index as u32,
                    0,
                    0,
                    &source,
                    0,
                    Some(&area),
                );
            }
            let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
            context.Map(&staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped))?;
            let pixels =
                std::slice::from_raw_parts(mapped.pData.cast::<[u8; 4]>(), projected.len());
            if original_center {
                // BGR order in the capture texture. Report only test success,
                // never the captured pixel if the fixture cannot authenticate.
                let center = pixels[0];
                sampled_center += 1;
                nontransparent_center += usize::from(center[3] != 0);
                let matches = center == [180, 40, 240, 255];
                context.Unmap(&staging, 0);
                if matches {
                    println!("{}", serde_json::json!({"centerMatches":true}));
                    return Ok(());
                }
                continue;
            }
            let labels: Vec<_> = pixels.iter().copied().map(classify).collect();
            context.Unmap(&staging, 0);
            if labels[..4] == ["white", "red", "green", "blue"] {
                println!(
                    "{}",
                    serde_json::json!({"dpi":dpi,"client":[rect.right,rect.bottom],
                                          "capture":[size.Width,size.Height],"clientOriginInCapture":[dx,dy],"colors":labels[4..]})
                );
                return Ok(());
            }
        }
        if original_center {
            return Err(format!(
                "WGC did not verify the exact synthetic original-viewer center pixel ({nontransparent_center} nontransparent of {sampled_center} frames)"
            ).into());
        }
    }
    Err("The isolated fixture did not pass its WGC color guard".into())
}

fn main() -> Result<()> {
    sample()
}
