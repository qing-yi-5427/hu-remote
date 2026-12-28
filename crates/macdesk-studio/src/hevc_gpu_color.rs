//! Wide-color capability for the actual monitor hosting the Studio window.

use std::mem::size_of;
use windows::Win32::{
    Devices::Display::*,
    Foundation::{ERROR_INSUFFICIENT_BUFFER, ERROR_SUCCESS, HWND},
    Graphics::Gdi::{GetMonitorInfoW, MONITOR_DEFAULTTONEAREST, MONITORINFOEXW, MonitorFromWindow},
};

/// Match the legacy I444 Canvas 2D fallback for unspecified components.
/// A partially tagged VideoFrame uses a different transfer fallback from
/// an explicit BT.709 inverse OETF. Never discard a supplied field, even
/// where the legacy browser lost a range or gamut when matrix was absent.
pub(super) fn presentation_tags(
    raw: [u8; 4],
    previous: Option<[u8; 4]>,
    native_hevc: bool,
) -> super::Report<[u8; 4]> {
    // Compare the original decoder descriptions before applying defaults.
    // A replacement VUI must not be mixed with previously staged stripes.
    if previous.is_some_and(|value| value != raw) {
        return Err("unsupported native video CICP");
    }
    let [mut primaries, mut transfer, mut matrix, range] = raw;
    if native_hevc {
        if primaries == 2 {
            primaries = 1;
        }
        if transfer == 2 {
            transfer = 13;
        }
        if matrix == 2 {
            matrix = 6;
        }
    }
    if !matches!(primaries, 1 | 12)
        || !matches!(transfer, 1 | 13)
        || !matches!(matrix, 1 | 6 | 9)
        || range > 1
    {
        return Err("unsupported native video CICP");
    }
    Ok([primaries, transfer, matrix, range])
}

/// The legacy bridge negotiates a fixed format and needs an error if that
/// format is lost. A native window can retain the same YUV atlas and change
/// just the presentation format when moving between monitors.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Policy {
    Sdr,
    LegacyWide,
    FollowDisplay,
}

impl Policy {
    pub(super) fn new(native: bool, wide: bool) -> Self {
        match (native, wide) {
            (_, false) => Self::Sdr,
            (false, true) => Self::LegacyWide,
            (true, true) => Self::FollowDisplay,
        }
    }

    pub(super) fn read(self, hwnd: isize) -> super::Report<Option<f32>> {
        self.select(|| {
            display_white(
                HWND(hwnd as *mut std::ffi::c_void),
                self == Self::FollowDisplay,
            )
        })
    }

    fn select(self, read: impl FnOnce() -> Option<f32>) -> super::Report<Option<f32>> {
        match self {
            Self::Sdr => Ok(None),
            Self::LegacyWide => read()
                .map(Some)
                .ok_or("Windows Advanced Color is inactive on the video display"),
            Self::FollowDisplay => Ok(read()),
        }
    }
}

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

fn display_white(hwnd: HWND, allow_v1: bool) -> Option<f32> {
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
                let next = target_white(&path.targetInfo, allow_v1)?;
                if white.is_some_and(|previous| previous != next) {
                    // A clone driving different output modes cannot have
                    // one correct scene-referred SDR reference white.
                    return None;
                }
                white = Some(next);
            }
            return white;
        }
        None
    }
}

fn v1_mode(flags: u32) -> Option<i32> {
    const WIDE_ENFORCED: u32 = 1 << 2;
    const FORCE_DISABLED: u32 = 1 << 3;
    if flags & (ADVANCED_COLOR_ACTIVE | FORCE_DISABLED) != ADVANCED_COLOR_ACTIVE {
        return None;
    }
    Some(if flags & WIDE_ENFORCED != 0 { WCG } else { HDR })
}

fn sdr_multiplier(level: u32) -> Option<f32> {
    (1..=125000)
        .contains(&level)
        .then_some(level as f32 / 1000.0)
}

unsafe fn target_white(target: &DISPLAYCONFIG_PATH_TARGET_INFO, allow_v1: bool) -> Option<f32> {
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
    let mode = if unsafe { DisplayConfigGetDeviceInfo(&mut color.header) } == 0 {
        if color.flags & ADVANCED_COLOR_ACTIVE == 0 {
            return None;
        }
        color.mode
    } else if allow_v1 {
        // Windows 10 exposes only the first packet. An active non-WCG
        // path still requires a valid target SDR white measurement below.
        let mut old = DISPLAYCONFIG_GET_ADVANCED_COLOR_INFO {
            header: DISPLAYCONFIG_DEVICE_INFO_HEADER {
                r#type: DISPLAYCONFIG_DEVICE_INFO_GET_ADVANCED_COLOR_INFO,
                size: size_of::<DISPLAYCONFIG_GET_ADVANCED_COLOR_INFO>() as u32,
                ..color.header
            },
            ..Default::default()
        };
        // SAFETY: The OS initializes the union on a successful query.
        unsafe {
            if DisplayConfigGetDeviceInfo(&mut old.header) != 0 {
                return None;
            }
            v1_mode(old.Anonymous.value)?
        }
    } else {
        return None;
    };
    match mode {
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
            if unsafe { DisplayConfigGetDeviceInfo(&mut white.header) } == 0 {
                sdr_multiplier(white.SDRWhiteLevel)
            } else {
                None
            }
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unspecified_hevc_fields_preserve_all_explicit_tags_and_raw_stream_identity() {
        for p in [1, 2, 12] {
            for t in [1, 2, 13] {
                for m in [1, 2, 6, 9] {
                    for r in [0, 1] {
                        let raw = [p, t, m, r];
                        let expected = [
                            if p == 2 { 1 } else { p },
                            if t == 2 { 13 } else { t },
                            if m == 2 { 6 } else { m },
                            r,
                        ];
                        assert_eq!(presentation_tags(raw, None, true), Ok(expected));
                        assert_eq!(presentation_tags(raw, Some(raw), true), Ok(expected));
                        assert_eq!(presentation_tags(raw, None, false).is_ok(), raw == expected);
                        if raw != expected {
                            assert!(presentation_tags(raw, Some(expected), true).is_err());
                            assert!(presentation_tags(expected, Some(raw), true).is_err());
                        }
                    }
                }
            }
        }
        for index in 0..4 {
            let allowed: [&[u8]; 4] = [&[1, 2, 12], &[1, 2, 13], &[1, 2, 6, 9], &[0, 1]];
            for tag in 0..=u8::MAX {
                let mut raw = [1, 13, 1, 0];
                raw[index] = tag;
                assert_eq!(
                    presentation_tags(raw, None, true).is_ok(),
                    allowed[index].contains(&tag)
                );
            }
        }
    }

    #[test]
    fn native_display_follows_sdr_wcg_and_hdr_without_changing_legacy_contract() {
        for native in [false, true] {
            assert_eq!(Policy::new(native, false).select(|| panic!()), Ok(None));
        }
        let old = Policy::new(false, true);
        assert!(old.select(|| None).is_err());
        assert_eq!(old.select(|| Some(3.25)), Ok(Some(3.25)));
        let native = Policy::new(true, true);
        for white in [None, Some(1.0), Some(3.25), Some(2.5), None] {
            assert_eq!(native.select(|| white), Ok(white));
        }
    }

    #[test]
    fn old_packet_requires_active_color_and_a_bounded_hdr_white_level() {
        assert_eq!(v1_mode(1), None);
        assert_eq!(v1_mode(5), None);
        assert_eq!(v1_mode(3), Some(HDR));
        assert_eq!(v1_mode(7), Some(WCG));
        assert_eq!(v1_mode(11), None);
        assert_eq!(sdr_multiplier(0), None);
        assert_eq!(sdr_multiplier(1_000), Some(1.0));
        assert_eq!(sdr_multiplier(3_250), Some(3.25));
        assert_eq!(sdr_multiplier(125_001), None);
    }
}
