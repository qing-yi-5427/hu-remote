//! Merge launcher preferences and commit profile/credential transactions.
use crate::i18n::{t, tf};
use crate::{
    App, FixedWindowSize, Profile, ScreenMode, VirtualResolution, background, connection,
    poll_background, profiles,
};
use eframe::egui;
use std::path::{Path, PathBuf};
use std::sync::mpsc::Receiver;
use zeroize::{Zeroize, Zeroizing};

impl App {
    pub(super) fn save_profile(&mut self) {
        if self.rebinding() {
            self.confirm_rebind = true;
            return;
        }
        self.save_confirmed();
    }

    fn rebinding(&self) -> bool {
        self.profiles.iter().any(|row| {
            row.id == self.profile.id && row.remember && !self.profile.matches_credential(row)
        })
    }

    pub(super) fn save_confirmed(&mut self) {
        if let Err(error) = self.save_profile_inner() {
            self.fail(error);
        } else {
            self.inform(t("连接配置已保存。"));
        }
    }

    pub(super) fn record_preferences(&mut self, before: Profile) {
        if self.preference_base.is_none() && profiles::preferences_changed(&before, &self.profile) {
            self.preference_base = Some(before);
        }
    }

    pub(super) fn save_viewer_preferences(&mut self, ctx: &egui::Context) {
        let Some(plan) = &self.plan else { return };
        // An automatic login save owns the original draft until it returns.
        // The plan already carries the live choices through reconnects.
        if self.profile_save.is_some()
            || !self.profile.matches_credential(&plan.profile)
            || (self.profile.viewer_theme == plan.profile.viewer_theme
                && self.profile.reverse_scroll == plan.profile.reverse_scroll)
        {
            return;
        }
        let before = self.profile.clone();
        self.profile.viewer_theme = plan.profile.viewer_theme;
        self.profile.reverse_scroll = plan.profile.reverse_scroll;
        if self.preferences_have_saved_host() {
            self.record_preferences(before);
            if let Err(error) = self.flush_preferences() {
                if let Some(viewer) = &mut self.viewer {
                    viewer.show_notice(ctx, error);
                } else {
                    self.fail(error);
                }
            }
        }
    }

    pub(super) fn preferences_have_saved_host(&self) -> bool {
        self.profiles.iter().any(|saved| {
            saved.id == self.profile.id
                && saved
                    .host
                    .trim()
                    .trim_end_matches('.')
                    .eq_ignore_ascii_case(self.profile.host.trim().trim_end_matches('.'))
        })
    }

    pub(super) fn flush_preferences(&mut self) -> Result<(), String> {
        let result = self.commit_preferences();
        self.preference_error = if self.preference_base.is_some() {
            result.as_ref().err().cloned()
        } else {
            None
        };
        result
    }

    pub(super) fn discard_preferences(&mut self) {
        let id = self.profile.id.clone();
        if let Some(path) = &self.path {
            match profiles::load(path) {
                Ok(rows) => self.profiles = rows,
                Err(e) => {
                    self.fail(tf("无法读取已保存的连接。{}", &[&e]));
                    return;
                }
            }
        }
        self.preference_base = None;
        self.preference_error = None;
        self.status = None;
        self.select_profile(
            self.profiles
                .iter()
                .find(|p| p.id == id)
                .cloned()
                .unwrap_or_default(),
        );
    }

    fn commit_preferences(&mut self) -> Result<(), String> {
        let Some(before) = self.preference_base.clone() else {
            return Ok(());
        };
        if !profiles::preferences_changed(&before, &self.profile) {
            self.preference_base = None;
            return Ok(());
        }
        let Some(path) = self.path.as_ref() else {
            return Err(t("找不到 Windows 本地数据目录。").into());
        };
        let mut draft = self.profile.clone();
        if draft.host.trim().is_empty() && draft.id.is_empty() {
            return Ok(());
        }
        connection::validate(&draft)?;
        if draft.screen == ScreenMode::Dynamic
            && draft.virtual_resolution == VirtualResolution::FixedWindow
        {
            draft.fixed_window = self.fixed_window_size()?;
        }
        if self.preferences_have_saved_host() && self.rebinding() {
            return Err(t("验证方式或连接路径已改变。请保存配置以确认，或放弃更改。").into());
        }
        if !self.preferences_have_saved_host() {
            if !draft.id.is_empty() && draft.name == before.name {
                draft.name.clear();
            }
            draft.id.clear();
            draft.remember = false;
        }
        let _lock = match profiles::try_lock_store(path) {
            Ok(lock) => lock,
            Err(error) => {
                self.preference_base = Some(before);
                return Err(profile_lock_error(error));
            }
        };
        let mut rows =
            profiles::load(path).map_err(|error| tf("无法读取已保存的连接。{}", &[&error]))?;
        let expected = self.profiles.iter().find(|saved| saved.id == draft.id);
        let (profile, retired) = profiles::apply_preferences(&mut rows, expected, &before, &draft)
            .ok_or(t("此连接配置已在其他窗口更改。请重新选择。"))?;
        profiles::store(path, &rows).map_err(|error| tf("无法保存连接配置。{}", &[&error]))?;
        self.preference_base = None;
        if retired {
            if self.credential_source.take().is_some() {
                self.password.zeroize();
                self.password_visible = false;
            }
            self.profile.remember &= !self.password.is_empty() && self.credential_source.is_none();
        }
        if self.profile.fixed_window != profile.fixed_window {
            self.fixed_window_input = profile.fixed_window.to_string();
        }
        profiles::refresh_preferences(&mut self.profile, &profile);
        self.profile.id.clone_from(&profile.id);
        self.profile.credential_revision = profile.credential_revision;
        self.profiles = rows;
        if retired && let Err(error) = profiles::delete_password(&profile.id) {
            return Err(tf("配置已保存，但无法删除旧密码。{}", &[&error]));
        }
        Ok(())
    }

    pub(super) fn save_profile_inner(&mut self) -> Result<(), String> {
        if self.profile_save.is_some() {
            return Err(t("正在保存连接配置…").into());
        }
        let (path, profile, previous) = self.prepare_profile_save()?;
        let saved = store_profile(&path, profile, previous.as_ref(), &self.password, false)?;
        self.apply_profile_save(saved, true).map_or(Ok(()), Err)
    }

    fn prepare_profile_save(&self) -> Result<(PathBuf, Profile, Option<Profile>), String> {
        connection::validate(&self.profile)?;
        let mut profile = self.profile.clone();
        if profile.screen == ScreenMode::Dynamic
            && profile.virtual_resolution == VirtualResolution::FixedWindow
        {
            profile.fixed_window = self.fixed_window_size()?;
        }
        if profile.remember && self.password.is_empty() {
            return Err(t("请输入要保存的密码，或取消选中「记住密码」。").into());
        }
        let path = self
            .path
            .clone()
            .ok_or(t("找不到 Windows 本地数据目录。"))?;
        let previous = self
            .profiles
            .iter()
            .find(|saved| saved.id == profile.id)
            .cloned();
        Ok((path, profile, previous))
    }

    pub(super) fn start_profile_save(&mut self, ctx: &egui::Context) -> Result<(), String> {
        if self.profile_save.is_some() {
            // An automatic reconnect may finish before the same form's save.
            return Ok(());
        }
        if self.rebinding() {
            return Err(t("验证方式或连接路径已改变。请保存配置以确认，或放弃更改。").into());
        }
        let (path, mut profile, previous) = self.prepare_profile_save()?;
        profile.last_used = recent_time();
        let password = self.password.clone();
        let result = background(ctx, move || {
            store_profile(&path, profile, previous.as_ref(), &password, true)
        });
        self.profile_save = Some(PendingProfileSave {
            draft: self.profile.clone(),
            fixed_window_input: self.fixed_window_input.clone(),
            password: self.password.clone(),
            result,
        });
        Ok(())
    }

    fn apply_profile_save(&mut self, saved: SavedProfile, current: bool) -> Option<String> {
        self.profiles = saved.profiles;
        if current {
            self.profile = saved.profile;
            self.preference_error = None;
            self.preference_base = None;
            self.credential_source = self.profile.remember.then(|| self.profile.clone());
        }
        saved.warning
    }

    pub(super) fn poll_profile_save(&mut self, ctx: &egui::Context) {
        let Some(result) = self
            .profile_save
            .as_ref()
            .and_then(|save| poll_background(&save.result))
        else {
            return;
        };
        let save = self.profile_save.take().expect("polled a pending save");
        let current = save.draft == self.profile
            && save.fixed_window_input == self.fixed_window_input
            && save.password == self.password;
        let warning = match result {
            Ok(saved) => {
                let warning = self.apply_profile_save(saved, current);
                if current {
                    self.save_viewer_preferences(ctx);
                }
                warning
            }
            Err(error) => Some(error),
        };
        if let Some(message) = warning {
            self.close_after_save = false;
            if let Some(viewer) = &mut self.viewer {
                viewer.show_notice(ctx, message);
            } else {
                self.fail(message);
            }
        }
    }

    pub(super) fn fixed_window_size(&self) -> Result<FixedWindowSize, String> {
        FixedWindowSize::parse(&self.fixed_window_input).ok_or_else(|| {
            t("请输入宽 × 高，例如 2560 × 1440。宽度 640–16384，高度 480–16384 像素。").to_owned()
        })
    }

    pub(super) fn remember_fixed_window(&mut self) -> Result<(), String> {
        let Some(path) = self.path.as_ref() else {
            return Ok(());
        };
        let Some(saved) = self
            .profiles
            .iter()
            .find(|profile| profile.id == self.profile.id && !profile.id.is_empty())
        else {
            return Ok(());
        };
        let mode = self.profile.virtual_resolution;
        let fixed = if mode == VirtualResolution::FixedWindow {
            Some(self.fixed_window_size()?)
        } else if saved.virtual_resolution == VirtualResolution::FixedWindow {
            None
        } else {
            return Ok(());
        };
        let destination = connection::endpoint(&self.profile)?;
        let same_mac = |profile: &Profile| {
            connection::endpoint(profile).is_ok_and(|endpoint| {
                endpoint.port == destination.port
                    && endpoint
                        .host
                        .trim_end_matches('.')
                        .eq_ignore_ascii_case(destination.host.trim_end_matches('.'))
            })
        };
        if !same_mac(saved)
            || (saved.virtual_resolution == mode
                && fixed.is_none_or(|size| {
                    saved.fixed_window == size && saved.screen == ScreenMode::Dynamic
                }))
        {
            return Ok(());
        }
        let _lock = profiles::try_lock_store(path).map_err(profile_lock_error)?;
        let mut latest =
            profiles::load(path).map_err(|error| tf("无法读取已保存的连接。{}", &[&error]))?;
        if let Some(stored) = latest
            .iter_mut()
            .find(|profile| profile.id == self.profile.id && same_mac(profile))
        {
            if stored.virtual_resolution != saved.virtual_resolution
                || stored.fixed_window != saved.fixed_window
                || stored.screen != saved.screen
            {
                return Err(t("此连接配置已在其他窗口更改。请重新选择。").into());
            }
            stored.virtual_resolution = mode;
            if let Some(size) = fixed {
                stored.screen = ScreenMode::Dynamic;
                stored.fixed_window = size;
            }
            profiles::store(path, &latest).map_err(|error| error.to_string())?;
            if let Some(size) = fixed {
                self.profile.fixed_window = size;
            }
            self.profiles = latest;
        }
        Ok(())
    }

    pub(super) fn delete_profile(&mut self) {
        if self.profile_save.is_some() {
            self.inform(t("正在保存连接配置…"));
            return;
        }
        let Some(path) = &self.path else { return };
        let id = self.profile.id.clone();
        let result = (|| -> Result<_, String> {
            let _lock = profiles::try_lock_store(path).map_err(profile_lock_error)?;
            let mut rows =
                profiles::load(path).map_err(|error| tf("无法读取已保存的连接。{}", &[&error]))?;
            let expected = self.profiles.iter().find(|row| row.id == id);
            if expected.is_none() || rows.iter().find(|row| row.id == id) != expected {
                return Err(t("此连接配置已在其他窗口更改。请重新打开互后重试。").into());
            }
            rows.retain(|profile| profile.id != id);
            profiles::store(path, &rows).map_err(|error| tf("无法删除连接配置。{}", &[&error]))?;
            Ok((rows, profiles::delete_password(&id)))
        })();
        match result {
            Ok((rows, password)) => {
                self.profiles = rows;
                self.preference_base = None;
                self.select_profile(Profile::default());
                match password {
                    Ok(()) => self.inform(t("连接配置已删除。")),
                    Err(error) => self.fail(tf(
                        "配置已删除，但无法删除 Windows 中保存的密码。{}",
                        &[&error],
                    )),
                }
            }
            Err(error) => self.fail(error),
        }
    }

    pub(super) fn note_recent(&mut self) {
        let Some(index) = self.profiles.iter().position(|p| {
            !p.id.is_empty() && p.id == self.profile.id && p.matches_credential(&self.profile)
        }) else {
            return;
        };
        if self.profile_save.is_some() {
            return;
        }
        let Some(path) = self.path.as_ref() else {
            return;
        };
        let Ok(_lock) = profiles::try_lock_store(path) else {
            return;
        };
        let Ok(mut rows) = profiles::load(path) else {
            return;
        };
        let Some(row) = rows.iter_mut().find(|p| **p == self.profiles[index]) else {
            return;
        };
        let now = recent_time();
        row.last_used = now;
        if profiles::store(path, &rows).is_ok() {
            self.profiles[index].last_used = now;
            self.profile.last_used = now;
        }
    }
}

pub(super) struct PendingProfileSave {
    pub(super) draft: Profile,
    pub(super) fixed_window_input: String,
    pub(super) password: Zeroizing<String>,
    pub(super) result: Receiver<Result<SavedProfile, String>>,
}

pub(super) struct SavedProfile {
    pub(super) profile: Profile,
    pub(super) profiles: Vec<Profile>,
    pub(super) warning: Option<String>,
}

pub(super) fn store_profile(
    path: &Path,
    profile: Profile,
    previous: Option<&Profile>,
    password: &Zeroizing<String>,
    background: bool,
) -> Result<SavedProfile, String> {
    let _lock = if background {
        profiles::lock_store(path)
    } else {
        profiles::try_lock_store(path)
    }
    .map_err(profile_lock_error)?;
    store_profile_using(
        path,
        profile,
        previous,
        password,
        profiles::read_password,
        profiles::save_password,
        profiles::delete_password,
    )
}

fn recent_time() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

fn profile_lock_error(error: std::io::Error) -> String {
    if error.kind() == std::io::ErrorKind::WouldBlock {
        return t("正在保存连接配置。请稍后再试。").into();
    }
    tf("无法锁定配置文件。{}", &[&error])
}

// The caller holds the profile-store lock across each credential and JSON phase.
pub(super) fn store_profile_using(
    path: &Path,
    mut profile: Profile,
    previous: Option<&Profile>,
    password: &Zeroizing<String>,
    read_password: impl FnOnce(&str) -> std::io::Result<Zeroizing<String>>,
    write_password: impl Fn(&str, &str) -> std::io::Result<()>,
    delete_password: impl Fn(&str) -> std::io::Result<()>,
) -> Result<SavedProfile, String> {
    let mut latest =
        profiles::load(path).map_err(|error| tf("无法读取已保存的连接。{}", &[&error]))?;
    let existing = if profile.id.is_empty() {
        None
    } else {
        latest.iter().position(|saved| saved.id == profile.id)
    };
    if !profile.id.is_empty() {
        let concurrent_change = || t("此连接配置已在其他窗口更改。请重新打开互后重试。").to_owned();
        let (Some(index), Some(previous)) = (existing, previous) else {
            return Err(concurrent_change());
        };
        let mut expected = previous.clone();
        expected.last_used = latest[index].last_used;
        if latest[index] != expected {
            return Err(concurrent_change());
        }
        profile.last_used = profile.last_used.max(expected.last_used);
    }
    if profile.id.is_empty() {
        profile.id = profiles::new_id();
    }
    profile.name = profile.title().to_owned();
    profile.username = profile.username.trim().to_owned();
    let previous_password = if profile.remember {
        match read_password(&profile.id) {
            Ok(password) => Some(password),
            Err(error)
                if error.raw_os_error()
                    == Some(windows_sys::Win32::Foundation::ERROR_NOT_FOUND as i32) =>
            {
                None
            }
            Err(error) => return Err(tf("无法加载保存的密码，请重新输入。{}", &[&error])),
        }
    } else {
        None
    };

    let writes_password = profile.remember
        && (previous_password.as_ref() != Some(password)
            || previous.is_none_or(|old| !old.remember || !profile.matches_credential(old)));
    profile.credential_revision = previous.map_or(0, |old| old.credential_revision);
    if writes_password {
        profile.credential_revision = profile
            .credential_revision
            .checked_add(1)
            .ok_or_else(|| t("无法更新已保存的密码，请新建连接配置。").to_owned())?;
    }
    let staged = existing.filter(|&index| writes_password && latest[index].remember);
    let store = |rows: &[Profile]| {
        profiles::store(path, rows).map_err(|error| tf("无法保存连接配置。{}", &[&error]))
    };
    if let Some(index) = staged {
        // Retire the old binding before overwriting its credential. An interrupted
        // update then requires re-entry instead of loading a newly written password.
        latest[index].remember = false;
        store(&latest)?;
    }

    let result = (|| {
        if writes_password {
            write_password(&profile.id, password)
                .map_err(|error| tf("无法将密码保存到 Windows 凭据管理器。{}", &[&error]))?;
        }
        if let Some(index) = existing {
            latest[index] = profile.clone();
        } else {
            latest.push(profile.clone());
        }
        store(&latest)
    })();
    if let Err(error) = result {
        if writes_password {
            let restored = previous_password
                .as_deref()
                .is_some_and(|old| write_password(&profile.id, old).is_ok());
            if !restored {
                let _ = delete_password(&profile.id);
            }
            if let Some(index) = staged {
                if restored {
                    latest[index] = previous.expect("staged an existing record").clone();
                    if store(&latest).is_ok() {
                        return Err(error);
                    }
                }
                return Err(tf("{} 已停用旧密码，请重新打开互并重新输入。", &[&error]));
            }
        }
        return Err(error);
    }
    let warning = if profile.remember {
        None
    } else {
        delete_password(&profile.id)
            .err()
            .map(|error| tf("配置已保存，但无法删除旧密码。{}", &[&error]))
    };
    Ok(SavedProfile {
        profile,
        profiles: latest,
        warning,
    })
}
