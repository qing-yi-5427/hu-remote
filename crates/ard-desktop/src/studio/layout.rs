//! A fixed-content viewport is measured in physical pixels. Only the title
//! strip follows DPI. A fixed 4K *remote desktop* still uses normal sizing.
use super::{BAR, Config, MIN, Studio, VirtualResolution};
use ard_links::window_size::{Display, FixedWindowSize, MachineKey, WindowSize};
use eframe::egui::{Context, Vec2, ViewportCommand, vec2};

#[derive(Default)]
pub(super) struct Layout {
    active: Option<FixedWindowSize>,
    last: Option<(f32, Vec2)>,
}

fn client(content: Vec2, scale: f32) -> Vec2 {
    (content + vec2(0., (BAR * scale).round())) / scale
}

fn physical(size: FixedWindowSize) -> Vec2 {
    vec2(size.width as f32, size.height as f32)
}

impl Config {
    fn key(&self) -> Option<MachineKey> {
        MachineKey::new(&self.profile.host, self.profile.port.parse().ok()?)
    }

    pub fn fixed_size(&self) -> Option<FixedWindowSize> {
        (self.is_virtual() && self.profile.virtual_resolution == VirtualResolution::FixedWindow)
            .then_some(self.profile.fixed_window)
    }

    pub fn window_sizes(&self) -> (Vec2, Vec2) {
        let Some(size) = self.fixed_size() else {
            // The first update can submit the login before winit has applied
            // the restored HWND bounds. Start with the same fitted client
            // size as the original Studio to avoid a spurious HP re-offer.
            let key = self.key();
            let saved = key.as_ref().and_then(MachineKey::load);
            let previous = if saved.is_none() {
                key.as_ref().and_then(MachineKey::legacy_size)
            } else {
                None
            };
            let display = Display::target(saved.as_ref(), 0);
            let initial = previous.unwrap_or(WindowSize {
                width: 1120,
                height: 720,
            });
            let minimum = WindowSize {
                width: MIN.x as u32,
                height: MIN.y as u32,
            };
            let [width, height] = display
                .geometry(saved.as_ref(), initial, minimum, None)
                .client;
            let points = vec2(width as f32, height as f32) / display.scale() as f32;
            return (points, MIN);
        };
        let saved = self
            .key()
            .and_then(|key| key.fixed().load().or_else(|| key.load()));
        let scale = Display::target(saved.as_ref(), 0).scale() as f32;
        let logical = client(physical(size), scale);
        (logical, logical.min(MIN))
    }
}

impl Layout {
    pub fn enter(config: &Config, placement: &mut crate::window::Placement, hwnd: isize) -> Self {
        let active = config.fixed_size();
        placement.enter_studio(config.key(), hwnd, MIN, active, BAR);
        Self { active, last: None }
    }

    /// Remember deliberate manual resizing. Ignore transitions from mini,
    /// minimized, maximized and fullscreen. Those restore their own snapshot.
    fn observe(&mut self, points: Vec2, scale: f32, ordinary: bool) -> Option<Vec2> {
        if self.active.is_none() || !ordinary || scale <= 0. || !scale.is_finite() {
            self.last = None;
            return None;
        }
        if let Some((previous, content)) = self.last
            && previous != scale
        {
            self.last = Some((scale, content));
            return Some(client(content, scale));
        }
        let content = (points * scale).round() - vec2(0., (BAR * scale).round());
        if content.min_elem() > 0. {
            self.last = Some((scale, content));
        }
        None
    }
}

impl Studio {
    pub(super) fn minimum(&self, ctx: &Context) -> Vec2 {
        self.layout.active.map_or(MIN, |size| {
            client(physical(size), ctx.pixels_per_point()).min(MIN)
        })
    }

    pub(super) fn layout_window(&mut self, ctx: &Context) {
        let special = self.mode.mini || self.mode.fullscreen;
        if !special && self.layout.active != self.config.fixed_size() {
            self.placement.leave_original(self.hwnd, false);
            self.layout = Layout::enter(&self.config, &mut self.placement, self.hwnd);
            ctx.send_viewport_cmd(ViewportCommand::MinInnerSize(self.minimum(ctx)));
        }
        let ordinary = !special
            && ctx.input(|i| {
                let v = i.viewport();
                v.minimized == Some(false)
                    && v.maximized == Some(false)
                    && v.fullscreen == Some(false)
            });
        if let Some(next) =
            self.layout
                .observe(ctx.content_rect().size(), ctx.pixels_per_point(), ordinary)
        {
            ctx.send_viewport_cmd(ViewportCommand::MinInnerSize(self.minimum(ctx)));
            ctx.send_viewport_cmd(ViewportCommand::InnerSize(next));
            self.placement.changed(ctx);
        }
        self.placement
            .observe(ctx, self.hwnd, special, self.minimum(ctx));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_caption_pixels_scale_during_a_monitor_move() {
        let mut mode = Layout {
            active: Some(FixedWindowSize::default()),
            last: None,
        };
        let manual = vec2(1592., 932.);
        assert_eq!(mode.observe(client(manual, 1.5), 1.5, true), None);
        let new = mode.observe(vec2(1061., 659.), 1., true).unwrap();
        assert_eq!(new, vec2(1592., 970.));
        assert_eq!(mode.observe(new, 1., true), None);
        assert_eq!(
            mode.observe(new, 1.25, true).unwrap() * 1.25,
            vec2(1592., 980.)
        );
        assert!(mode.observe(vec2(640., 480.), 2., false).is_none());
        assert!(mode.observe(new, 1., true).is_none());
    }

    #[test]
    fn custom_size_smaller_than_the_regular_minimum_at_high_dpi_is_permitted() {
        let logical = client(vec2(640., 480.), 2.);
        assert_eq!(logical.min(MIN), vec2(320., 278.));
        assert_eq!(logical * 2., vec2(640., 556.));
    }
}
