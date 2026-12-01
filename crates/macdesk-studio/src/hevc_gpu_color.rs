//! Wide-color capability for the actual monitor hosting the Studio window.

use std::mem::size_of;
use windows::Win32::{
    Devices::Display::*,
    Foundation::{ERROR_INSUFFICIENT_BUFFER, ERROR_SUCCESS, HWND},
    Graphics::Gdi::{GetMonitorInfoW, MONITOR_DEFAULTTONEAREST, MONITORINFOEXW, MonitorFromWindow},
};

// The installed bindings predate this packet. Its source is wingdi.h in
// the Microsoft Windows SDK. The anonymous union is backed by one UINT32.
#[repr(C)]
struct AdvancedColorInfo2 {
    header: DISPLAYCONFIG_DEVICE_INFO_HEADER,
    flags: u32,
    encoding: i32,
    bits_per_color_channel: u32,
    mode: i32,
}

const ADVANCED_COLOR_INFO_2: DISPLAYCONFIG_DEVICE_INFO_TYPE = DISPLAYCONFIG_DEVICE_INFO_TYPE(15);
const WCG: i32 = 1;
const HDR: i32 = 2;
const ADVANCED_COLOR_ACTIVE: u32 = 1 << 1;

pub(super) fn display_white(hwnd: HWND) -> Option<f32> {
    // SAFETY: Studio owns the HWND. All Win32 requests are read-only and
    // each output array is sized for the previous buffer-size result.
    unsafe {
        let monitor = MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST);
        let mut info = MONITORINFOEXW::default();
        info.monitorInfo.cbSize = size_of::<MONITORINFOEXW>() as u32;
        if !GetMonitorInfoW(monitor, &mut info.monitorInfo).as_bool() {
            return None;
        }
        let flags = QDC_ONLY_ACTIVE_PATHS;
        for _ in 0..3 {
            let (mut paths, mut modes) = (0, 0);
            if GetDisplayConfigBufferSizes(flags, &mut paths, &mut modes) != ERROR_SUCCESS
                || paths == 0
                || paths > 64
                || modes > 256
            {
                return None;
            }
            let mut path_list = vec![DISPLAYCONFIG_PATH_INFO::default(); paths as usize];
            let mut mode_list = vec![DISPLAYCONFIG_MODE_INFO::default(); modes as usize];
            let result = QueryDisplayConfig(
                flags,
                &mut paths,
                path_list.as_mut_ptr(),
                &mut modes,
                mode_list.as_mut_ptr(),
                None,
            );
            if result == ERROR_INSUFFICIENT_BUFFER {
                continue;
            }
            if result != ERROR_SUCCESS {
                return None;
            }
            let mut white = None;
            for path in path_list.get(..paths as usize)? {
                let mut source = DISPLAYCONFIG_SOURCE_DEVICE_NAME {
                    header: DISPLAYCONFIG_DEVICE_INFO_HEADER {
                        r#type: DISPLAYCONFIG_DEVICE_INFO_GET_SOURCE_NAME,
                        size: size_of::<DISPLAYCONFIG_SOURCE_DEVICE_NAME>() as u32,
                        adapterId: path.sourceInfo.adapterId,
                        id: path.sourceInfo.id,
                    },
                    ..Default::default()
                };
                if DisplayConfigGetDeviceInfo(&mut source.header) != 0
                    || source.viewGdiDeviceName != info.szDevice
                {
                    continue;
                }
                let next = target_white(&path.targetInfo)?;
                if white.is_some_and(|previous| previous != next) {
                    // A clone driving different output modes is safer on the
                    // browser's display-managed path.
                    return None;
                }
                white = Some(next);
            }
            return white;
        }
        None
    }
}

unsafe fn target_white(target: &DISPLAYCONFIG_PATH_TARGET_INFO) -> Option<f32> {
    let mut color = AdvancedColorInfo2 {
        header: DISPLAYCONFIG_DEVICE_INFO_HEADER {
            r#type: ADVANCED_COLOR_INFO_2,
            size: size_of::<AdvancedColorInfo2>() as u32,
            adapterId: target.adapterId,
            id: target.id,
        },
        flags: 0,
        encoding: 0,
        bits_per_color_channel: 0,
        mode: 0,
    };
    // SAFETY: The header describes the whole stack-allocated SDK packet.
    if unsafe { DisplayConfigGetDeviceInfo(&mut color.header) } != 0
        || color.flags & ADVANCED_COLOR_ACTIVE == 0
    {
        return None;
    }
    match color.mode {
        WCG => Some(1.0),
        HDR => {
            let mut white = DISPLAYCONFIG_SDR_WHITE_LEVEL {
                header: DISPLAYCONFIG_DEVICE_INFO_HEADER {
                    r#type: DISPLAYCONFIG_DEVICE_INFO_GET_SDR_WHITE_LEVEL,
                    size: size_of::<DISPLAYCONFIG_SDR_WHITE_LEVEL>() as u32,
                    ..color.header
                },
                SDRWhiteLevel: 0,
            };
            // SAFETY: The HDR path reads the selected target's white level
            // in thousandths of the 80-nit scRGB reference white.
            (unsafe { DisplayConfigGetDeviceInfo(&mut white.header) } == 0
                && (1..=125000).contains(&white.SDRWhiteLevel))
            .then_some(white.SDRWhiteLevel as f32 / 1000.0)
        }
        _ => None,
    }
}
