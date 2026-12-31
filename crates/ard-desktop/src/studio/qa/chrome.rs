//! Drive egui events only in the disposable desktop of the local synthetic
//! peer. Never synthesize system input or capture a LAN session.
use super::{BAR, Config, Studio, config::Session, egui, json};
use egui::{Context, Event, Key, Modifiers, PointerButton, Pos2, RawInput, Response};
use std::{
    collections::HashMap,
    path::Path,
    time::{Duration, Instant},
};

enum Step {
    Capture(&'static str),
    Click(&'static str),
    Hover(&'static str),
    TopEdge,
    Screens(usize, Option<u32>),
    Scroll,
    Key(Key),
    End,
}

const HP_DIAGNOSTICS: &[Step] = &[
    Step::Click("tools"),
    Step::Click("diagnostics"),
    Step::Capture("diagnostics"),
    Step::Key(Key::Escape),
    Step::End,
];

// Exercise menu entries only. The fixture disables both clipboard directions
// and each dialog is closed with Escape without activating its contents.
const PANELS: &[Step] = &[
    Step::Click("tools"),
    Step::Click("upload"),
    Step::Capture("upload"),
    Step::Key(Key::Escape),
    Step::Click("tools"),
    Step::Click("download"),
    Step::Capture("download"),
    Step::Key(Key::Escape),
    Step::Click("tools"),
    Step::Click("clipboard"),
    Step::Capture("clipboard"),
    Step::Key(Key::Escape),
    Step::Click("tools"),
    Step::Click("input"),
    Step::Capture("input"),
    Step::Key(Key::Escape),
    Step::Capture("panels-closed"),
    Step::End,
];

const STEPS: &[Step] = &[
    Step::Capture("toolbar"),
    Step::Click("tools"),
    Step::Capture("menu"),
    Step::Scroll,
    Step::Capture("menu-end"),
    Step::Click("display"),
    Step::Capture("settings"),
    Step::Key(Key::Escape),
    Step::Capture("settings-closed"),
    Step::Click("tools"),
    Step::Capture("reopened"),
    Step::Click("diagnostics"),
    Step::Capture("diagnostics"),
    Step::Key(Key::Escape),
    Step::Click("mini"),
    Step::Capture("mini"),
    Step::Click("mini"),
    Step::Capture("restored"),
    Step::Key(Key::F11),
    Step::TopEdge,
    Step::Click("tools"),
    Step::Capture("fullscreen-menu"),
    Step::Key(Key::Escape),
    Step::Key(Key::F10),
    Step::Capture("pinned"),
    Step::Key(Key::F10),
    Step::Key(Key::F11),
    Step::Capture("returned"),
    Step::End,
];

// Same encrypted display and selection sequence as native_startup.Monitors.
// Select by visible position. The peer independently checks wire IDs.
const MONITORS: &[Step] = &[
    Step::Screens(3, Some(31)),
    Step::Click("tools"),
    Step::Hover("monitors"),
    Step::Capture("screens-initial"),
    Step::Click("monitor-left"),
    Step::Screens(3, Some(150)),
    Step::Click("tools"),
    Step::Hover("monitors"),
    Step::Capture("screens-replaced"),
    Step::Click("monitor-right"),
    Step::Screens(2, Some(231)),
    Step::Click("tools"),
    Step::Hover("monitors"),
    Step::Capture("screens-unplugged"),
    Step::Click("monitor-all"),
    Step::Screens(1, None),
    Step::Click("tools"),
    Step::Capture("screens-single"),
    Step::End,
];

#[derive(Default)]
pub(super) struct Chrome {
    steps: &'static [Step],
    targets: HashMap<&'static str, (egui::Rect, bool)>,
    pending: Vec<Event>,
    up: Option<Event>,
    moved: Option<&'static str>,
    step: usize,
    after: Option<Instant>,
    sent: bool,
    report: Vec<serde_json::Value>,
    drag: f32,
    scrolls: u32,
    wheel_targets: Vec<[f32; 3]>,
}

fn fixture(config: &Config) -> bool {
    config.profile.host == "127.0.0.1"
        && config.profile.username == "fixture"
        && *config.password == "fixture-pass"
        && config.profile.fallback.is_empty()
        && config.discovery.is_none()
        && !config.profile.ssh
        && !config.profile.clipboard
        && !config.profile.clipboard_to_mac
        && !config.profile.clipboard_to_windows
        && (config.session == Session::Virtual
            || (matches!(config.session, Session::Share | Session::HighPerformance)
                && config.profile.read_only))
}

pub(in crate::studio) fn target(
    qa: &mut Option<super::Probe>,
    name: &'static str,
    response: &Response,
) {
    if let Some(c) = qa.as_mut().and_then(|p| p.chrome.as_mut()) {
        let visible = response.interact_rect.contains(response.rect.center());
        c.targets.insert(name, (response.rect, visible));
    }
}

pub(in crate::studio) fn drag(qa: &mut Option<super::Probe>, available: f32) {
    if let Some(c) = qa.as_mut().and_then(|p| p.chrome.as_mut()) {
        c.drag = available;
    }
}

impl Chrome {
    pub(super) fn new(cfg: &Config) -> Option<Self> {
        let desktop = std::env::var("HU_QA_PRIVATE_DESKTOP").ok()?;
        let tag = desktop.strip_prefix("HuAB_")?;
        let steps = match (std::env::var("HU_QA_CHROME").as_deref(), cfg.session) {
            (Ok("1"), Session::Virtual) => STEPS,
            (Ok("panels"), Session::Virtual) if !cfg.profile.read_only => PANELS,
            (Ok("monitors"), Session::Share) => MONITORS,
            (Ok("diagnostics"), Session::HighPerformance) => HP_DIAGNOSTICS,
            _ => return None,
        };
        (tag.len() == 32 && tag.bytes().all(|ch| ch.is_ascii_hexdigit()) && fixture(cfg)).then(
            || Self {
                steps,
                ..Default::default()
            },
        )
    }

    pub(super) fn report(&self) -> serde_json::Value {
        json!({"done":matches!(self.steps[self.step],Step::End), "step":self.step, "samples":self.report, "wheel":self.scrolls, "wheel_targets":self.wheel_targets})
    }

    pub(super) fn input(&mut self, raw: &mut RawInput) {
        // This private desktop never receives OS focus. Exercise the same
        // local and remote input routes as a focused viewer for this gesture.
        if self.steps[..self.step]
            .iter()
            .any(|s| matches!(s, Step::TopEdge))
        {
            raw.focused = true;
        }
        if matches!(
            self.steps.first(),
            Some(Step::Screens(..) | Step::Click("tools"))
        ) {
            self.targets.clear();
        }
        if self.pending.is_empty() {
            raw.events.extend(self.up.take());
        } else {
            raw.events.append(&mut self.pending);
        }
    }

    pub(super) fn tick(&mut self, app: &Studio, ctx: &Context, root: &Path) {
        let Some(viewer) = app.viewer.as_ref() else {
            return;
        };
        let hp = app.config.session == Session::HighPerformance;
        if !fixture(&app.config)
            || !viewer.has_frame()
            || viewer.control.display_size() != (if hp { (3840, 2160) } else { (960, 600) })
            || (hp && viewer.player.is_none())
            || !viewer
                .control
                .peer_addr()
                .is_ok_and(|p| p.ip().is_loopback())
            || matches!(self.steps[self.step], Step::End)
        {
            return;
        }
        let now = Instant::now();
        // HP needs two complete one-second reports before the interval is meaningful.
        let after = self
            .after
            .get_or_insert(now + Duration::from_millis(if hp { 3000 } else { 300 }));
        ctx.request_repaint_after(Duration::from_millis(16));
        if *after > now {
            return;
        }
        match self.steps[self.step] {
            Step::Screens(count, selected) => {
                if viewer.monitors.len() != count || viewer.selected != selected {
                    return;
                }
            }
            Step::TopEdge => {
                self.targets.clear();
                self.pending.push(Event::PointerMoved(Pos2::new(3., 1.)));
                self.pending.push(Event::MouseWheel {
                    unit: egui::MouseWheelUnit::Line,
                    delta: egui::vec2(0., 1.),
                    modifiers: Modifiers::NONE,
                });
            }
            Step::Hover(name) => {
                let Some((rect, true)) = self.targets.get(name) else {
                    return;
                };
                self.pending.push(Event::PointerMoved(rect.center()));
            }
            Step::Click(_) | Step::Scroll => {
                let (name, scroll_only) = match self.steps[self.step] {
                    Step::Click(name) => (name, false),
                    _ => ("display", true),
                };
                let Some(&(rect, visible)) = self.targets.get(name) else {
                    return;
                };
                let pos = rect.center();
                if matches!(
                    name,
                    "display" | "diagnostics" | "upload" | "download" | "clipboard" | "input"
                ) && (!visible || !ctx.content_rect().contains(pos))
                {
                    let Some((tools, _)) = self.targets.get("tools") else {
                        return;
                    };
                    if !egui::Popup::is_any_open(ctx) || self.scrolls > 8 {
                        return;
                    }
                    // Aim into the visible menu body. A nested submenu can
                    // legitimately consume scroll events over its own items.
                    let at = Pos2::new(tools.center().x, ctx.content_rect().center().y + BAR * 0.5);
                    self.wheel_targets.push([at.x, at.y, pos.y]);
                    self.pending.extend([
                        Event::PointerMoved(at),
                        Event::MouseWheel {
                            unit: egui::MouseWheelUnit::Point,
                            delta: egui::vec2(0., if pos.y < at.y { 140. } else { -140. }),
                            modifiers: Modifiers::NONE,
                        },
                    ]);
                    self.scrolls += 1;
                    self.after = Some(now + Duration::from_millis(300));
                    return;
                }
                if !ctx.content_rect().contains(pos) {
                    return;
                }
                if !scroll_only {
                    // Move into the new layer before pressing. A real cursor
                    // also produces motion between the pop-up and toolbar.
                    if self.moved != Some(name) {
                        self.moved = Some(name);
                        self.pending.push(Event::PointerMoved(pos));
                        self.after = Some(now + Duration::from_millis(70));
                        return;
                    }
                    self.moved = None;
                    let button = |pressed| Event::PointerButton {
                        pos,
                        button: PointerButton::Primary,
                        pressed,
                        modifiers: Modifiers::NONE,
                    };
                    self.pending
                        .extend([Event::PointerMoved(pos), button(true)]);
                    self.up = Some(button(false));
                }
            }
            Step::Key(key) => {
                let key = |pressed| Event::Key {
                    key,
                    physical_key: Some(key),
                    pressed,
                    repeat: false,
                    modifiers: Modifiers::NONE,
                };
                self.pending.extend([Event::PointerGone, key(true)]);
                self.up = Some(key(false));
            }
            Step::Capture(label) => {
                if matches!(
                    label,
                    "upload" | "download" | "clipboard" | "input" | "panels-closed"
                ) {
                    let exchange = viewer
                        .exchange
                        .as_ref()
                        .and_then(|panel| panel.current_panel());
                    let expected =
                        matches!(label, "upload" | "download" | "clipboard").then_some(label);
                    if exchange != expected
                        || app.controls.editing() != (label == "input")
                        || app.controls.blocking() != app.controls.editing()
                        || egui::Popup::is_any_open(ctx)
                        || app.diagnostics.is_some()
                        || app.display.is_some()
                    {
                        return;
                    }
                }
                let image = ctx.input(|i| {
                    i.raw.events.iter().find_map(|e| match e {
                        Event::Screenshot { image, .. } => Some(image.clone()),
                        _ => None,
                    })
                });
                if !self.sent {
                    ctx.send_viewport_cmd(egui::ViewportCommand::Screenshot(egui::UserData::new(
                        "chrome",
                    )));
                    self.sent = true;
                    return;
                }
                let Some(shot) = image else { return };
                if label == "diagnostics" {
                    use std::io::Write;
                    let Some(preview) = app.diagnostics.as_ref().and_then(|p| p.preview()) else {
                        return;
                    };
                    if std::fs::File::create_new(root.join("session.json"))
                        .and_then(|mut file| file.write_all(preview.as_bytes()))
                        .is_err()
                    {
                        return;
                    }
                }
                let h = if label.starts_with("screens-")
                    || matches!(
                        label,
                        "settings"
                            | "menu"
                            | "menu-end"
                            | "diagnostics"
                            | "reopened"
                            | "upload"
                            | "download"
                            | "clipboard"
                            | "input"
                            | "panels-closed"
                    ) {
                    shot.height()
                } else {
                    ((BAR * ctx.pixels_per_point()).round() as usize).min(shot.height())
                };
                let rgba = shot.pixels[..h * shot.width()]
                    .iter()
                    .flat_map(|p| p.to_srgba_unmultiplied())
                    .collect::<Vec<_>>();
                let ok = image::save_buffer(
                    root.join(format!("{label}.png")),
                    &rgba,
                    shot.width() as u32,
                    h as u32,
                    image::ColorType::Rgba8,
                )
                .is_ok();
                self.report
                    .push(json!({"name":label,"ok":ok,"size":shot.size,
                    "popup":egui::Popup::is_any_open(ctx),"display":app.display.is_some(),
                    "exchange":viewer.exchange.as_ref().and_then(|panel| panel.current_panel()),
                    "input":app.controls.editing(), "input_blocked":app.controls.blocking(),
                    "diagnostics":app.diagnostics.is_some(),"avatar":app.diagnostics.as_ref().is_some_and(|panel| panel.has_icon()),
                    "mini":app.mode.mini,"full":app.mode.fullscreen,"pin":app.bar_pinned,
                    "monitors":viewer.monitors.iter().map(|d|d.id).collect::<Vec<_>>(),
                    "selected":viewer.selected,
                    "monitor_menu":self.targets.contains_key("monitors"),
                    "monitor_rows":self.targets.contains_key("monitor-all"),
                    "drag":self.drag}));
                self.sent = false;
                if !label.starts_with("screens-") {
                    self.pending.push(Event::PointerMoved(Pos2::new(3., 3.)));
                }
            }
            Step::End => return,
        }
        self.step += 1;
        self.after = Some(now + Duration::from_millis(260));
    }
}
