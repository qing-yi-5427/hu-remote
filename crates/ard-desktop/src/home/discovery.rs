//! Local, user-initiated discovery. Selecting a service edits a profile, never starts a session.
use super::{Auth, Profile, ScreenMode};
use crate::{
    App, background,
    i18n::{t, tf},
    poll_background, theme,
};
use ard_links::Discovered;
use eframe::egui;
use std::{
    sync::{Arc, Mutex, mpsc::Receiver},
    time::Duration,
};

pub(crate) struct DiscoveryScan {
    latest: Arc<Mutex<Option<Vec<Discovered>>>>,
    finished: Receiver<Result<Vec<Discovered>, String>>,
}

fn new_connection(device: &Discovered) -> Profile {
    let hostname = device.hostname.trim_end_matches('.');
    Profile {
        name: device.name.clone(),
        host: if hostname.is_empty() {
            device.host.clone()
        } else {
            hostname.to_owned()
        },
        port: device.port.to_string(),
        ..Profile::default()
    }
}

impl App {
    pub(super) fn scan(&mut self, ctx: &egui::Context) {
        if self.scanning.is_some() {
            return;
        }
        self.filter.clear();
        // The previous scan must not supply rows or connection hints if this one fails.
        self.discovered.clear();
        self.discovery_message.clear();
        self.discovery_started = true;
        let latest = Arc::new(Mutex::new(None));
        let output = latest.clone();
        let ui = ctx.clone();
        let finished = background(ctx, move || {
            ard_links::discover_with_updates(Duration::from_secs(3), |devices| {
                // Coalesce bursts while the window is minimized or busy.
                *output.lock().unwrap() = Some(devices);
                ui.request_repaint();
            })
            .map_err(|error| error.to_string())
        });
        self.scanning = Some(DiscoveryScan { latest, finished });
    }

    pub(crate) fn poll_discovery(&mut self) {
        if let Some(scan) = &self.scanning {
            if let Some(result) = poll_background(&scan.finished) {
                self.scanning = None;
                match result {
                    Ok(devices) => self.discovered = devices,
                    Err(error) => self.discovery_message = tf("局域网查找失败。{}", &[&error]),
                }
            } else if let Some(devices) = scan.latest.lock().unwrap().take() {
                self.discovered = devices;
            }
        }
    }

    pub(super) fn select_discovered(&mut self, index: usize) {
        let device = &self.discovered[index];
        let mut saved = self
            .profiles
            .iter()
            .filter(|p| device.matches(&p.host, &p.port));
        let profile = match (saved.next(), saved.next()) {
            (_, Some(_)) => {
                // A scan can add, reorder or remove services while the chooser is open.
                self.discovery_choice = Some(device.clone());
                return;
            }
            (Some(profile), None) => profile.clone(),
            (None, None)
                if self.profile.id.is_empty()
                    && device.matches(&self.profile.host, &self.profile.port) =>
            {
                return self.resume_draft();
            }
            (None, None) => new_connection(device),
        };
        self.choose_profile(profile);
    }

    pub(super) fn show_discovery_choice(&mut self, ctx: &egui::Context) {
        let Some(device) = &self.discovery_choice else {
            return;
        };
        let mut choice = None;
        let dialog = egui::Modal::new(egui::Id::new("choose-connection")).show(ctx, |ui| {
            theme::modal_body(ui, 430., t("选择连接配置"), |ui| {
                theme::hint(ui, tf("这台 Mac 有多个已保存的连接。{}", &[&device.name]));
                ui.add_space(6.);
                for p in self
                    .profiles
                    .iter()
                    .filter(|p| device.matches(&p.host, &p.port))
                {
                    let login = match p.auth {
                        Auth::Vnc => t("VNC 密码"),
                        Auth::Mac if p.username.is_empty() => t("Mac 账户"),
                        Auth::Mac => p.username.as_str(),
                    };
                    let mut details = vec![
                        login,
                        &p.host,
                        t(if p.screen == ScreenMode::Original {
                            "使用 Mac 原屏"
                        } else {
                            "创建虚拟屏"
                        }),
                    ];
                    if p.ssh {
                        details.push("SSH");
                    }
                    if p.read_only {
                        details.push(t("仅查看"));
                    }
                    let text = format!("{}\n{}", p.title(), details.join(" · "));
                    let button = egui::Button::new(text)
                        .wrap()
                        .min_size(egui::vec2(ui.available_width(), 52.));
                    if ui.push_id(&p.id, |ui| ui.add(button)).inner.clicked() {
                        choice = Some(p.clone());
                    }
                }
            });
            theme::modal_actions(ui, |ui| {
                let cancel = theme::button(ui, t("取消"), false).clicked();
                if theme::button(ui, t("新建连接"), false).clicked() {
                    choice = Some(new_connection(device));
                }
                cancel
            })
        });
        if dialog.inner || dialog.should_close() {
            self.discovery_choice = None;
        } else if let Some(p) = choice {
            self.discovery_choice = None;
            self.choose_profile(p);
        }
    }
}
