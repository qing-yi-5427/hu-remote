use std::fs;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use eframe::egui::{self, ColorImage, Event, UserData, ViewportCommand};
use serde::Serialize;

use crate::Viewer;

pub fn window_size() -> Option<egui::Vec2> {
    let value = std::env::var("MACDESK_QA_WINDOW").ok()?;
    let (width, height) = value.split_once('x')?;
    Some(egui::vec2(
        width.parse::<f32>().ok()?.clamp(440.0, 1400.0),
        height.parse::<f32>().ok()?.clamp(320.0, 900.0),
    ))
}

pub fn apply_scale(ctx: &egui::Context) {
    let target = std::env::var("MACDESK_QA_EFFECTIVE_DPI")
        .ok()
        .and_then(|target| target.parse::<f32>().ok());
    let native = ctx
        .input(|input| input.viewport().native_pixels_per_point)
        .unwrap_or(1.0);
    if let Some(target) = target.filter(|target| target.is_finite() && *target > 0.0) {
        let zoom = target / native;
        if (zoom - ctx.zoom_factor()).abs() > 0.001 {
            ctx.set_zoom_factor(zoom);
        }
    }
}

#[derive(Default)]
pub struct Frames {
    applied: u64,
    first: Option<Instant>,
    last: Option<Instant>,
    width: u16,
    height: u16,
}

impl Frames {
    pub fn observe(&mut self, width: u16, height: u16) {
        let now = Instant::now();
        self.applied += 1;
        self.first.get_or_insert(now);
        self.last = Some(now);
        self.width = width;
        self.height = height;
    }
}

#[derive(Default, Serialize)]
struct Metrics {
    language: &'static str,
    home_language_available: Option<bool>,
    home_connect_available: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    licenses_entry_visible: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    licenses_back_visible: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    license_overview_items: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    license_complete_visible: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    licenses_components: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    licenses_text_scrollable: Option<bool>,
    connected_ms: Option<f64>,
    first_frame_applied_ms: Option<f64>,
    last_frame_applied_ms: Option<f64>,
    first_paint_readback_ms: Option<f64>,
    readback_distinct_samples: Option<usize>,
    frame_batches_applied: u64,
    framebuffer_pixels: [u16; 2],
    window_pixels: Option<[usize; 2]>,
    elapsed_ms: f64,
}

pub struct Run {
    output: PathBuf,
    start: Instant,
    duration: Duration,
    capture_after: Duration,
    needs_viewer: bool,
    save_png: bool,
    asked: bool,
    select_language: Option<crate::i18n::Language>,
    licenses_request: Option<bool>,
    update: Option<UpdateProbe>,
    metrics: Metrics,
}

#[derive(PartialEq, Eq)]
enum UpdateMode {
    Show,
    Check,
    Install,
}

struct UpdateProbe {
    mode: UpdateMode,
    opened: bool,
    checked: bool,
    installed: bool,
    events: Vec<UpdateEvent>,
}

#[derive(Serialize)]
struct UpdateEvent {
    phase: &'static str,
    version: Option<String>,
    elapsed_ms: u64,
}

impl UpdateProbe {
    fn from_env() -> Option<Self> {
        let mode = match std::env::var("MACDESK_QA_UPDATE").ok()?.as_str() {
            "show" => UpdateMode::Show,
            "check" => UpdateMode::Check,
            "install" => UpdateMode::Install,
            _ => return None,
        };
        Some(Self {
            mode,
            opened: false,
            checked: false,
            installed: false,
            events: Vec::new(),
        })
    }
}

impl Run {
    pub fn from_args() -> Option<Self> {
        let mut args = std::env::args_os().skip(1);
        while let Some(arg) = args.next() {
            if arg == "--qa-dir" {
                let output = PathBuf::from(args.next()?);
                fs::create_dir_all(&output).ok()?;
                let seconds = std::env::var("MACDESK_QA_SECONDS")
                    .ok()
                    .and_then(|arg| arg.parse::<f64>().ok())
                    .filter(|duration| duration.is_finite())
                    .unwrap_or(12.0)
                    .clamp(0.4, 180.0);
                return Some(Self {
                    output,
                    start: Instant::now(),
                    duration: Duration::from_secs_f64(seconds),
                    capture_after: std::env::var("MACDESK_QA_CAPTURE_AFTER_MS")
                        .ok()
                        .and_then(|value| value.parse::<u64>().ok())
                        .map_or(Duration::ZERO, Duration::from_millis),
                    needs_viewer: false,
                    save_png: std::env::var_os("MACDESK_QA_SCREENSHOT").is_some(),
                    asked: false,
                    select_language: std::env::var("MACDESK_QA_SELECT_LANGUAGE")
                        .ok()
                        .and_then(|tag| crate::i18n::Language::from_tag(&tag)),
                    licenses_request: std::env::var("MACDESK_QA_LICENSES")
                        .ok()
                        .map(|mode| mode == "complete"),
                    update: UpdateProbe::from_env(),
                    metrics: Metrics::default(),
                });
            }
        }
        None
    }

    pub fn language_to_select(&mut self) -> Option<crate::i18n::Language> {
        self.select_language.take()
    }

    pub fn home_language_control(&mut self, response: &egui::Response, clip: egui::Rect) {
        self.metrics.home_language_available =
            Some(response.enabled() && clip.contains_rect(response.rect));
    }

    pub fn home_connect_control(&mut self, response: &egui::Response, clip: egui::Rect) {
        self.metrics.home_connect_available =
            Some(response.enabled() && clip.contains_rect(response.rect));
    }

    pub fn open_licenses(&mut self, response: &egui::Response, clip: egui::Rect) -> Option<bool> {
        self.licenses_request?;
        let visible = response.enabled() && clip.contains_rect(response.rect);
        self.metrics.licenses_entry_visible = Some(visible);
        if visible {
            self.licenses_request.take()
        } else {
            None
        }
    }

    pub fn licenses_view(&mut self, view: &crate::licenses::ViewState) {
        self.metrics.licenses_back_visible = Some(view.back_visible);
        if view.showing_complete {
            self.metrics.licenses_components = Some(view.components);
            self.metrics.licenses_text_scrollable = Some(view.text_scrollable);
        } else {
            self.metrics.license_overview_items = Some(view.overview_items);
            self.metrics.license_complete_visible = Some(view.complete_visible);
        }
    }

    pub fn update_action(
        &mut self,
        view: &crate::settings::View,
    ) -> Option<crate::settings::Action> {
        use crate::settings::Action;

        let probe = self.update.as_mut()?;
        if !probe.opened && view.entry_visible {
            probe.opened = true;
            // Preserve the report phase understood by existing update acceptance runners.
            self.update_phase(("settings_entry", None));
        }
        let probe = self.update.as_mut()?;
        if !probe.opened || probe.mode == UpdateMode::Show {
            return None;
        }
        if view.check_visible && !probe.checked {
            probe.checked = true;
            self.update_phase(("check_clicked", None));
            return Some(Action::Check);
        }
        if view.install_visible && probe.mode == UpdateMode::Install && !probe.installed {
            probe.installed = true;
            self.update_phase(("install_clicked", None));
            return Some(Action::Install);
        }
        None
    }

    pub fn update_phase(&mut self, (phase, version): (&'static str, Option<&str>)) {
        let Some(probe) = &mut self.update else {
            return;
        };
        if phase == "interrupted" {
            probe.opened = true;
        }
        if !probe.opened
            || probe
                .events
                .last()
                .is_some_and(|event| event.phase == phase && event.version.as_deref() == version)
        {
            return;
        }
        probe.events.push(UpdateEvent {
            phase,
            version: version.map(str::to_owned),
            elapsed_ms: self.start.elapsed().as_millis() as u64,
        });
        #[derive(Serialize)]
        struct UpdateReport<'a> {
            current_version: &'static str,
            events: &'a [UpdateEvent],
        }
        let report = UpdateReport {
            current_version: crate::settings::VERSION,
            events: &probe.events,
        };
        if let Err(error) = crate::profiles::store(&self.output.join("update.json"), &report) {
            eprintln!("QA update report could not be written: {error}");
        }
    }

    pub fn wait_for_connection(&mut self) {
        self.needs_viewer = true;
        self.start = Instant::now();
    }

    pub fn session_connected(&mut self) {
        self.metrics
            .connected_ms
            .get_or_insert(self.start.elapsed().as_secs_f64() * 1000.0);
    }

    pub fn update(&mut self, ctx: &egui::Context, viewer: Option<&Viewer>) {
        let elapsed = self.start.elapsed();
        let milliseconds =
            |when: Instant| when.saturating_duration_since(self.start).as_secs_f64() * 1000.0;
        if let Some(viewer) = viewer {
            let frames = viewer.qa_frames();
            self.metrics.frame_batches_applied = frames.applied;
            // Reconnection replaces the Viewer. Keep the first wait and
            // the last applied frame while the new route is still empty.
            if let Some(first) = frames.first {
                self.metrics
                    .first_frame_applied_ms
                    .get_or_insert_with(|| milliseconds(first));
                self.metrics.last_frame_applied_ms = frames.last.map(milliseconds);
            }
            self.metrics.framebuffer_pixels = [frames.width, frames.height];
        }
        let screenshot = ctx.input(|input| {
            input.raw.events.iter().find_map(|event| match event {
                Event::Screenshot {
                    user_data, image, ..
                } if user_data
                    .data
                    .as_ref()
                    .and_then(|data| data.downcast_ref::<&'static str>())
                    == Some(&"macdesk-qa") =>
                {
                    Some(image.clone())
                }
                _ => None,
            })
        });
        if let Some(image) = screenshot {
            self.metrics.first_paint_readback_ms = Some(elapsed.as_secs_f64() * 1000.0);
            self.metrics.window_pixels = Some(image.size);
            self.metrics.readback_distinct_samples = Some(distinct_samples(&image));
            if self.save_png {
                let bytes: Vec<_> = image
                    .pixels
                    .iter()
                    .flat_map(|pixel| pixel.to_srgba_unmultiplied())
                    .collect();
                if let Err(error) = image::save_buffer(
                    self.output.join("capture.png"),
                    &bytes,
                    image.width() as u32,
                    image.height() as u32,
                    image::ColorType::Rgba8,
                ) {
                    eprintln!("QA capture could not be written: {error}");
                }
            }
        }
        let settling =
            std::env::var_os("MACDESK_QA_MINI").is_some() && elapsed < Duration::from_millis(600);
        let update_ready = self.update.as_ref().is_none_or(|probe| match probe.mode {
            UpdateMode::Show => probe.opened,
            UpdateMode::Check => probe.events.last().is_some_and(|event| {
                matches!(event.phase, "current" | "available" | "check_failed")
            }),
            UpdateMode::Install => false,
        });
        let ready = (self.metrics.frame_batches_applied > 0 && !settling)
            || (!self.needs_viewer && update_ready && elapsed >= Duration::from_millis(400));
        if !self.asked && ready && elapsed >= self.capture_after {
            self.asked = true;
            ctx.send_viewport_cmd(ViewportCommand::Screenshot(UserData::new("macdesk-qa")));
        }
        if elapsed >= self.duration
            && (!self.asked
                || self.metrics.first_paint_readback_ms.is_some()
                || elapsed >= self.duration + Duration::from_secs(2))
        {
            self.metrics.language = crate::i18n::current().tag();
            self.metrics.elapsed_ms = elapsed.as_secs_f64() * 1000.0;
            if let Err(error) = serde_json::to_vec_pretty(&self.metrics)
                .map_err(std::io::Error::from)
                .and_then(|bytes| fs::write(self.output.join("metrics.json"), bytes))
            {
                eprintln!("QA metrics could not be written: {error}");
            }
            ctx.send_viewport_cmd(ViewportCommand::Close);
        } else {
            ctx.request_repaint_after(Duration::from_millis(33));
        }
    }
}

fn distinct_samples(image: &ColorImage) -> usize {
    let stride = (image.pixels.len() / 4096).max(1);
    image
        .pixels
        .iter()
        .step_by(stride)
        .map(|pixel| pixel.to_array())
        .collect::<std::collections::BTreeSet<_>>()
        .len()
}
