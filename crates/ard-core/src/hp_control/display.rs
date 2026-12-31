// SPDX-License-Identifier: MPL-2.0
// Ported from vendor/viewer/ard. See vendor/viewer/LICENSE.

//! ARD 0x1d virtual-display records and point/backing-pixel conversion.
//! The area limit is a 4K *pixel budget*. A portrait or ultrawide desktop
//! may exceed one of the 3840×2160 axes while staying within that budget.

use crate::Error;

const MAX_PIXELS: u32 = 3840 * 2160;
const ROOM: (u16, u16) = (7680, 4320);
const MIN_WIDTH: u32 = 800;
const MIN_HEIGHT: u32 = 480;
const MIN_RETINA_HEIGHT: u32 = 540;
const DISPLAY_NAME: &str = "Screen Sharing Virtual Display";
const BAD_SIZE: Error = Error::Input("虚拟屏幕尺寸无效。");

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DisplayRequest {
    /// Mac points before alignment and the encoder's area/axis caps.
    pub width: u32,
    pub height: u32,
    pub scale: u8,
    pub high_dpi: Option<bool>,
    pub native_pixels: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DisplayMode {
    pub width: u16,
    pub height: u16,
    pub pixel_width: u16,
    pub pixel_height: u16,
}

impl DisplayMode {
    const fn retina(width: u16, height: u16) -> Self {
        Self {
            width,
            height,
            pixel_width: width * 2,
            pixel_height: height * 2,
        }
    }

    pub fn points(self) -> (u16, u16) {
        (self.width, self.height)
    }

    pub fn pixels(self) -> (u16, u16) {
        (self.pixel_width, self.pixel_height)
    }
}

impl DisplayRequest {
    pub const fn new(width: u32, height: u32, scale: u8) -> Self {
        Self {
            width,
            height,
            scale,
            high_dpi: None,
            native_pixels: false,
        }
    }

    pub fn mode(self) -> Result<DisplayMode, Error> {
        if self.width == 0 || self.height == 0 || !matches!(self.scale, 1 | 2) {
            return Err(BAD_SIZE);
        }
        let min_height = if self.scale == 2 {
            MIN_RETINA_HEIGHT
        } else {
            MIN_HEIGHT
        };
        let (w, h) = (f64::from(self.width), f64::from(self.height));
        let scale = u32::from(self.scale);
        let grow = 1.0_f64
            .max(f64::from(MIN_WIDTH) / w)
            .max(f64::from(min_height) / h);
        let pw = w * grow * f64::from(scale);
        let ph = h * grow * f64::from(scale);
        let fit = 1.0_f64
            .min((f64::from(MAX_PIXELS) / (pw * ph)).sqrt())
            .min(f64::from(ROOM.0) / pw)
            .min(f64::from(ROOM.1) / ph);
        let even = |points: f64| ((points / 2.0).round() as u32).max(1) * 2;
        let (mut width, mut height) = (even(w * grow * fit), even(h * grow * fit));
        // Rounding to whole even points can exceed the area by a row.
        while width * height * scale * scale > MAX_PIXELS
            || width * scale > u32::from(ROOM.0)
            || height * scale > u32::from(ROOM.1)
        {
            if width >= height {
                width -= 2;
            } else {
                height -= 2;
            }
        }
        Ok(DisplayMode {
            width: width as u16,
            height: height as u16,
            pixel_width: (width * scale) as u16,
            pixel_height: (height * scale) as u16,
        })
    }

    /// Compare the actual mode sent after scaling and clipping. Near a native
    /// fit a single change in backing pixels is significant.
    pub fn changed_from(self, previous: Option<Self>, minimum_change: u16) -> Result<bool, Error> {
        let after = self.mode()?;
        let Some(previous) = previous else {
            return Ok(true);
        };
        if previous.scale != self.scale
            && (previous.high_dpi.is_none() || previous.high_dpi != self.high_dpi)
        {
            return Ok(true);
        }
        let before = previous.mode()?;
        Ok(if self.native_pixels {
            before.pixels() != after.pixels()
        } else {
            before.width.abs_diff(after.width) >= minimum_change
                || before.height.abs_diff(after.height) >= minimum_change
        })
    }
}

/// Logical dimensions. Supply screen dimensions in the same units as the
/// viewport. Zero for a screen dimension means the host did not report it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Viewport {
    pub width: f64,
    pub height: f64,
    pub dpr: f64,
    pub screen_width: f64,
    pub screen_height: f64,
    pub physical: bool,
}

impl Default for Viewport {
    fn default() -> Self {
        Self {
            width: 0.,
            height: 0.,
            dpr: 1.,
            screen_width: 0.,
            screen_height: 0.,
            physical: false,
        }
    }
}

pub fn parse_display_request(text: &str, viewport: Option<Viewport>) -> Option<DisplayRequest> {
    let (size, preset) = match text.split_once('@') {
        Some((size, preset)) if !preset.is_empty() => (size, Some(preset)),
        Some(_) => return None,
        None => (text, None),
    };
    if !size.eq_ignore_ascii_case("window") {
        let (w, h) = size.split_once(['x', 'X'])?;
        let dimension = |s: &str| {
            ((3..=5).contains(&s.len()) && s.bytes().all(|b| b.is_ascii_digit()))
                .then(|| s.parse::<u32>().ok())
                .flatten()
        };
        let scale = match preset {
            Some("1") => 1,
            Some("2") | None => 2,
            _ => return None,
        };
        return Some(DisplayRequest::new(dimension(w)?, dimension(h)?, scale));
    }
    let view = viewport?;
    let dpr = view.dpr;
    if ![view.width, view.height]
        .iter()
        .all(|n| n.is_finite() && n.round() >= 1.0)
        || !dpr.is_finite()
        || dpr <= 0.0
    {
        return None;
    }
    let physical = view.physical && matches!(preset, None | Some("1"));
    let factor = if physical { dpr } else { 1.0 };
    let width = (view.width * factor).round() as u32;
    let height = (view.height * factor).round() as u32;
    match preset {
        None | Some("1") => return Some(DisplayRequest::new(width, height, 1)),
        Some("2") => return Some(DisplayRequest::new(width, height, 2)),
        Some(s) if s.eq_ignore_ascii_case("auto") || s.eq_ignore_ascii_case("logical") => (),
        _ => return None,
    }
    let high_dpi = dpr >= 1.125;
    let mut request = DisplayRequest::new(width, height, if high_dpi { 2 } else { 1 });
    request.high_dpi = Some(high_dpi);
    if high_dpi {
        let retina = request.mode().ok()?;
        if u32::from(retina.width) < width.saturating_sub(1)
            || u32::from(retina.height) < height.saturating_sub(1)
        {
            if preset.is_some_and(|s| s.eq_ignore_ascii_case("logical")) {
                request.scale = 1;
            } else {
                let (pw, ph) = (view.width * dpr, view.height * dpr);
                let available = |pixels: f64, screen: f64| {
                    if screen > 0.0 {
                        pixels.max(screen * dpr)
                    } else {
                        f64::INFINITY
                    }
                };
                let (w, h) = (
                    f64::from(retina.pixel_width),
                    f64::from(retina.pixel_height),
                );
                let fit = 1.0_f64
                    .min(available(pw, view.screen_width) / w)
                    .min(available(ph, view.screen_height) / h);
                request.native_pixels =
                    (w * fit - pw).abs() <= 16.0 && (h * fit - ph).abs() <= 16.0;
                let points = |pixels: f64| ((pixels / 4.0).floor() as u32).max(1) * 2;
                request.width = points(if request.native_pixels { pw } else { w * fit });
                request.height = points(if request.native_pixels { ph } else { h * fit });
            }
        }
    }
    Some(request)
}

/// A fixed custom Windows window is specified in physical pixels. Constrain
/// its initial raster to the native HEVC limits, then seek a nearby exact
/// aspect ratio to avoid introducing a one-pixel letterbox.
pub fn fixed_window_display(
    size: (u32, u32),
    dpr: f64,
    screen: (f64, f64),
) -> Option<DisplayRequest> {
    let (sw, sh) = size;
    let mut request = parse_display_request(
        "window@auto",
        Some(Viewport {
            width: f64::from(sw) / dpr,
            height: f64::from(sh) / dpr,
            dpr,
            screen_width: screen.0,
            screen_height: screen.1,
            physical: false,
        }),
    )?;
    let mut mode = request.mode().ok()?;
    let fit = 1.0_f64
        .min(4096. / f64::from(mode.pixel_width))
        .min(2304. / f64::from(mode.pixel_height));
    if fit < 1.0 {
        let (w, h) = (
            f64::from(mode.pixel_width) * fit,
            f64::from(mode.pixel_height) * fit,
        );
        let retina = request.scale == 2
            && w >= 2. * f64::from(MIN_WIDTH)
            && h >= 2. * f64::from(MIN_RETINA_HEIGHT);
        request.scale = if retina { 2 } else { 1 };
        let even_points =
            |pixels: f64| (pixels / f64::from(request.scale) / 2.0).floor() as u32 * 2;
        request.width = even_points(w).max(MIN_WIDTH);
        request.height = even_points(h).max(if retina {
            MIN_RETINA_HEIGHT
        } else {
            MIN_HEIGHT
        });
        mode = request.mode().ok()?;
    }
    if u64::from(mode.width) * u64::from(sh) == u64::from(mode.height) * u64::from(sw) {
        return Some(request);
    }
    let (mut divisor, mut remainder) = (sw, sh);
    while remainder != 0 {
        (divisor, remainder) = (remainder, divisor % remainder);
    }
    let (step_w, step_h) = (2. * f64::from(sw / divisor), 2. * f64::from(sh / divisor));
    let (w, h) = (f64::from(mode.width), f64::from(mode.height));
    let steps = (w / step_w).min(h / step_h).round();
    let (width, height) = (step_w * steps, step_h * steps);
    if (width - w).abs() > w * 0.01 || (height - h).abs() > h * 0.01 {
        return Some(request);
    }
    let exact = DisplayRequest {
        width: width as u32,
        height: height as u32,
        ..request
    };
    let legal = exact.mode().ok()?;
    Some(
        if u32::from(legal.width) == exact.width
            && u32::from(legal.height) == exact.height
            && legal.pixel_width <= 4096
            && legal.pixel_height <= 2304
        {
            exact
        } else {
            request
        },
    )
}

pub struct VirtualDisplay<'a> {
    pub name: &'a str,
    pub largest: (u16, u16),
    pub modes: &'a [DisplayMode],
}

pub fn virtual_display_message(request: Option<DisplayRequest>) -> Result<Vec<u8>, Error> {
    const DEFAULT_MODES: [DisplayMode; 5] = [
        DisplayMode::retina(1920, 1080),
        DisplayMode::retina(1440, 900),
        DisplayMode::retina(1920, 1080),
        DisplayMode::retina(1440, 810),
        DisplayMode::retina(1312, 848),
    ];
    let custom = request.map(DisplayRequest::mode).transpose()?;
    virtual_displays_message(&[VirtualDisplay {
        name: DISPLAY_NAME,
        largest: if custom.is_some() { ROOM } else { (0, 0) },
        modes: custom
            .as_ref()
            .map_or(&DEFAULT_MODES[..], std::slice::from_ref),
    }])
}

pub fn virtual_displays_message(displays: &[VirtualDisplay<'_>]) -> Result<Vec<u8>, Error> {
    const PREFIX: usize = 156;
    const MODE_BYTES: usize = 28;
    if displays.is_empty() {
        return Err(BAD_SIZE);
    }
    let mut out = vec![0x1d, 0, 0, 0, 0, 1, 0, 0, 0, 0, 0, 0];
    for display in displays {
        let name = display.name.as_bytes();
        if name.len() >= 128 || !name.iter().all(|b| (0x20..=0x7e).contains(b)) {
            return Err(Error::Input("虚拟屏幕名称无效。"));
        }
        let first = display.modes.first().ok_or(BAD_SIZE)?;
        if display.modes.len() > u16::MAX as usize / MODE_BYTES {
            return Err(BAD_SIZE);
        }
        let length = PREFIX + display.modes.len() * MODE_BYTES;
        if out.len() - 4 + length > u16::MAX as usize {
            return Err(BAD_SIZE);
        }
        let (max_w, max_h) = display.modes.iter().fold(display.largest, |(w, h), mode| {
            (w.max(mode.pixel_width), h.max(mode.pixel_height))
        });
        let pos = out.len();
        out.resize(pos + PREFIX, 0);
        let record = &mut out[pos..];
        record[..2].copy_from_slice(&(length as u16).to_be_bytes());
        record[2..2 + name.len()].copy_from_slice(name);
        let mm = |points: u16| ((f64::from(points) * 25.4 / 132.0) as f32).to_be_bytes();
        record[130..134].copy_from_slice(&mm(first.width));
        record[134..138].copy_from_slice(&mm(first.height));
        record[138..142].copy_from_slice(&u32::from(max_w).to_be_bytes());
        record[142..146].copy_from_slice(&u32::from(max_h).to_be_bytes());
        record[153] = 7;
        record[154..156].copy_from_slice(&(display.modes.len() as u16).to_be_bytes());
        for m in display.modes {
            for n in [m.pixel_width, m.pixel_height, m.width, m.height] {
                if n == 0 {
                    return Err(BAD_SIZE);
                }
                out.extend_from_slice(&u32::from(n).to_be_bytes());
            }
            out.extend_from_slice(&60.0_f64.to_be_bytes());
            out.extend_from_slice(&[0; 4]);
        }
    }
    let length = (out.len() - 4) as u16;
    out[2..4].copy_from_slice(&length.to_be_bytes());
    out[6..8].copy_from_slice(&(displays.len() as u16).to_be_bytes());
    Ok(out)
}

/// Position and dimensions within the Mac framebuffer, in its current units
/// (points or backing pixels) as reported by DisplayInfo2.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct DisplayView {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
    pub fb_width: f64,
    pub fb_height: f64,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct NativeVideoFit {
    pub scale: f64,
    pub left: Option<f64>,
    pub top: Option<f64>,
}

impl DisplayView {
    /// Input uses backing pixels, including during a Retina resize. Keep
    /// fractional coordinates until the last conversion to ARD wire values.
    pub fn pointer(self, x: f64, y: f64, scale: f64, backing: (u16, u16)) -> (u16, u16) {
        if !(scale > 0. && self.fb_width > 0. && self.fb_height > 0.) {
            return (0, 0);
        }
        let edge = |value: f64, origin: f64, length: f64, extent: f64, limit: u16| {
            let px = f64::from(limit) / extent;
            let upper = ((origin + length) * px).ceil() - 1.;
            let lower = (origin * px).floor();
            (((origin + value / scale) * px)
                .floor()
                .max(lower)
                .min(upper) as u16)
                .min(limit.saturating_sub(1))
        };
        (
            edge(x, self.x, self.width, self.fb_width, backing.0),
            edge(y, self.y, self.height, self.fb_height, backing.1),
        )
    }

    /// Return a whole-pixel video placement only when the entire viewport
    /// would otherwise be resampled by at most four physical pixels.
    pub fn native_fit(
        self,
        origin: (f64, f64),
        screen: (f64, f64),
        backing: (u16, u16),
        scale: f64,
        dpr: f64,
    ) -> Option<NativeVideoFit> {
        let (w, h) = (f64::from(backing.0), f64::from(backing.1));
        if !(scale > 0. && dpr > 0. && w > 0. && h > 0. && self.width > 0. && self.height > 0.)
            || self.x != 0.
            || self.y != 0.
            || self.width != self.fb_width
            || self.height != self.fb_height
            || w * self.height != h * self.width
            || w > screen.0 * dpr
            || h > screen.1 * dpr
            || (self.width * scale * dpr - w).abs() > 4.
            || (self.height * scale * dpr - h).abs() > 4.
        {
            return None;
        }
        let margin = |origin: f64, space: f64, content: f64| {
            let first = origin * dpr;
            let last = first + space * dpr - content;
            let (min, max) = (first.ceil(), last.floor());
            if min > max {
                return None;
            }
            let centered = ((first + last) * 0.5 + 0.5).floor();
            Some((centered.max(min).min(max) - first) / dpr)
        };
        Some(NativeVideoFit {
            scale: w / (self.width * dpr),
            left: margin(origin.0, screen.0, w),
            top: margin(origin.1, screen.1, h),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn even_modes_never_exceed_budget_or_break_retina_ratio() {
        for width in [
            1,
            320,
            641,
            974,
            1365,
            1478,
            1921,
            2000,
            2560,
            5000,
            u32::MAX,
        ] {
            for height in [1, 300, 480, 767, 1081, 1440, 2160, 5000, u32::MAX] {
                for scale in [1, 2] {
                    let m = DisplayRequest::new(width, height, scale).mode().unwrap();
                    assert_eq!(m.width % 2 + m.height % 2, 0);
                    assert_eq!(
                        m.pixels(),
                        (m.width * u16::from(scale), m.height * u16::from(scale))
                    );
                    assert!(
                        m.pixel_width <= ROOM.0
                            && m.pixel_height <= ROOM.1
                            && u32::from(m.pixel_width) * u32::from(m.pixel_height) <= MAX_PIXELS
                    );
                }
            }
        }
        assert_eq!(
            DisplayRequest::new(2560, 1440, 2).mode().unwrap().pixels(),
            (3840, 2160)
        );
        assert_eq!(
            DisplayRequest::new(1200, 1600, 2).mode().unwrap().pixels(),
            (2400, 3200)
        );
        assert_eq!(
            DisplayRequest::new(1478, 480, 2).mode().unwrap().pixels(),
            (3324, 1080)
        );
        assert!(DisplayRequest::new(0, 640, 2).mode().is_err());
        assert!(DisplayRequest::new(800, 600, 3).mode().is_err());
    }

    #[test]
    fn records_preserve_names_maximum_modes_and_offsets() {
        let mode = DisplayMode::retina(1280, 720);
        let modes = [mode];
        let display = |name| VirtualDisplay {
            name,
            largest: (1000, 3000),
            modes: &modes,
        };
        let two = virtual_displays_message(&[display("A"), display("B")]).unwrap();
        assert_eq!(&two[..8], &[29, 0, 1, 120, 0, 1, 0, 2]);
        assert_eq!(&two[12..15], &[0, 184, b'A']);
        assert_eq!(&two[196..199], &[0, 184, b'B']);
        assert_eq!(&two[150..158], &[0, 0, 10, 0, 0, 0, 11, 184]);
        assert!(virtual_displays_message(&[display("é")]).is_err());
        let long_name = "x".repeat(128);
        assert!(virtual_displays_message(&[display(&long_name)]).is_err());
        assert!(
            virtual_displays_message(&[VirtualDisplay {
                modes: &[],
                ..display("empty")
            }])
            .is_err()
        );
        assert!(
            virtual_displays_message(&[VirtualDisplay {
                modes: &vec![mode; 3000],
                ..display("large")
            }])
            .is_err()
        );
    }

    #[test]
    fn text_modes_and_native_fit_preserve_backing_edges() {
        let view = DisplayView {
            x: 0.,
            y: 0.,
            width: 1918.,
            height: 1050.,
            fb_width: 1918.,
            fb_height: 1050.,
        };
        let fit = view
            .native_fit(
                (0.25, 38.),
                (2560., 1402.),
                (3836, 2100),
                2560. / 1918.,
                1.5,
            )
            .unwrap();
        assert_eq!(((0.25 + fit.left.unwrap()) * 1.5).round(), 2.);
        assert_eq!(((38. + fit.top.unwrap()) * 1.5).round(), 59.);
        assert_eq!(view.pointer(313.5, 327.5, 1., (3836, 2100)), (627, 655));
        let crop = DisplayView {
            x: 90.,
            y: 70.,
            width: 600.,
            height: 400.,
            ..view
        };
        assert_eq!(crop.pointer(-1., -1., 1., (3836, 2100)), (180, 140));
        assert_eq!(crop.pointer(600., 400., 1., (3836, 2100)), (1379, 939));
        assert!(
            crop.native_fit((0., 0.), (2560., 1402.), (3836, 2100), 2560. / 1918., 1.5)
                .is_none()
        );
        for text in [
            "window",
            "window@3",
            "window@",
            "320x24",
            "123456x800",
            "2560x1440@",
            "1x-1",
            "1920 x1080",
        ] {
            assert!(parse_display_request(text, None).is_none(), "{text}");
        }
        assert_eq!(
            parse_display_request("1920x1080", None),
            Some(DisplayRequest::new(1920, 1080, 2))
        );
    }
}
