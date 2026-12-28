use super::Report;
use windows::Win32::Graphics::{
    Direct3D::{
        D3D_DRIVER_TYPE_HARDWARE, D3D_DRIVER_TYPE_UNKNOWN, D3D_DRIVER_TYPE_WARP,
        D3D_FEATURE_LEVEL_11_0,
    },
    Direct3D11::*,
    Dxgi::IDXGIAdapter,
};
use windows_core::Interface;

pub(super) fn device(
    adapter: Option<&IDXGIAdapter>,
    video: bool,
    warp: bool,
) -> Report<ID3D11Device> {
    let driver = if warp {
        D3D_DRIVER_TYPE_WARP
    } else if adapter.is_some() {
        D3D_DRIVER_TYPE_UNKNOWN
    } else {
        D3D_DRIVER_TYPE_HARDWARE
    };
    let mut flags = D3D11_CREATE_DEVICE_BGRA_SUPPORT;
    if video {
        flags |= D3D11_CREATE_DEVICE_VIDEO_SUPPORT;
    }
    let mut device = None;
    // SAFETY: All requested objects belong to this worker. The MF decoder
    // may issue calls from its own threads, so enable context protection.
    unsafe {
        D3D11CreateDevice(
            adapter,
            driver,
            Default::default(),
            flags,
            Some(&[D3D_FEATURE_LEVEL_11_0]),
            D3D11_SDK_VERSION,
            Some(&mut device),
            None,
            None,
        )
        .map_err(|_| "D3D11 AVC adapter")?;
        let device = device.ok_or("missing D3D11 AVC device")?;
        if video {
            let guard: ID3D11Multithread = device
                .GetImmediateContext()
                .and_then(|context| context.cast())
                .map_err(|_| "D3D11 multithread protection")?;
            let _ = guard.SetMultithreadProtected(true);
            if !guard.GetMultithreadProtected().as_bool() {
                return Err("D3D11 context protection");
            }
        }
        Ok(device)
    }
}

pub(super) fn choose() -> Report<(ID3D11Device, bool, bool)> {
    if let Ok(device) = device(None, true, false) {
        return Ok((device, true, false));
    }
    if let Ok(device) = device(None, false, false) {
        return Ok((device, false, false));
    }
    Ok((device(None, false, true)?, false, true))
}
