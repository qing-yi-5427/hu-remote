use std::fs;
use std::io::{self, Write};
use std::os::windows::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use ard_links::appearance::{self, Appearance};
pub use ard_links::window_size::FixedWindowSize;
use serde::{Deserialize, Serialize};
use windows_sys::Win32::Foundation::{
    ERROR_ACCESS_DENIED, ERROR_LOCK_VIOLATION, ERROR_SHARING_VIOLATION,
};
use windows_sys::Win32::Security::Credentials::{
    CRED_MAX_CREDENTIAL_BLOB_SIZE, CRED_PERSIST_LOCAL_MACHINE, CRED_TYPE_GENERIC, CREDENTIALW,
    CredDeleteW, CredFree, CredReadW, CredWriteW,
};
use windows_sys::Win32::Storage::FileSystem::{
    MOVEFILE_REPLACE_EXISTING, MOVEFILE_WRITE_THROUGH, MoveFileExW,
};
use zeroize::{Zeroize, Zeroizing};

#[derive(Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum Auth {
    #[default]
    Mac,
    Vnc,
}

#[derive(Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum ScreenMode {
    #[default]
    Dynamic,
    Original,
}

/// In physical Ctrl / Win / Alt order. A position selects Mac Control,
/// Command or Option. Keep this encoding identical across the two viewers.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub struct ModifierLayout(&'static str);

impl ModifierLayout {
    pub const MAPPINGS: [Self; 6] = [
        Self("cmo"),
        Self("com"),
        Self("mco"),
        Self("moc"),
        Self("ocm"),
        Self("omc"),
    ];
    pub const WINDOWS: Self = Self("mco");

    pub fn as_str(self) -> &'static str {
        self.0
    }

    pub fn from_code(code: &str) -> Option<Self> {
        Self::MAPPINGS.into_iter().find(|layout| layout.0 == code)
    }

    pub fn command_key(self) -> &'static str {
        ["Ctrl", "Win", "Alt"][self.0.find('m').expect("every mapping has Command")]
    }
}

impl<'de> Deserialize<'de> for ModifierLayout {
    fn deserialize<D: serde::Deserializer<'de>>(input: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        #[serde(untagged)]
        enum Stored {
            Layout(String),
            SendCtrlAsCommand(bool),
        }
        Ok(match Stored::deserialize(input)? {
            // Keep Ctrl+C and give the former duplicate Command key Control.
            Stored::Layout(code) if code == "mom" => Self("moc"),
            Stored::Layout(code) => Self::from_code(&code).unwrap_or(Self::WINDOWS),
            Stored::SendCtrlAsCommand(true) => Self::WINDOWS,
            Stored::SendCtrlAsCommand(false) => Self("cmo"),
        })
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum VirtualResolution {
    #[default]
    Auto,
    Logical,
    Physical,
    Retina,
    #[serde(rename = "fixed-window")]
    FixedWindow,
    #[serde(rename = "4k")]
    Fixed4k,
}

impl VirtualResolution {
    pub fn follows_window(self) -> bool {
        !matches!(self, Self::Fixed4k | Self::FixedWindow)
    }

    pub fn studio_argument(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Logical => "logical",
            Self::Physical => "physical",
            Self::Retina => "retina",
            Self::FixedWindow => "fixed-window",
            Self::Fixed4k => "4k",
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum VideoCodec {
    #[default]
    Auto,
    H264,
    Hevc,
}

impl VideoCodec {
    pub fn studio_argument(self) -> Option<&'static str> {
        match self {
            Self::Auto => None,
            Self::H264 => Some("h264"),
            Self::Hevc => Some("hevc"),
        }
    }
}

// Profiles before 0.2.5 stored only the fixed-4K checkbox.
fn read_resolution<'de, D: serde::Deserializer<'de>>(
    input: D,
) -> Result<VirtualResolution, D::Error> {
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum Stored {
        Mode(VirtualResolution),
        Fixed(bool),
    }
    Ok(match Stored::deserialize(input)? {
        Stored::Mode(mode) => mode,
        Stored::Fixed(true) => VirtualResolution::Fixed4k,
        Stored::Fixed(false) => VirtualResolution::Auto,
    })
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Profile {
    pub id: String,
    #[serde(skip_serializing_if = "is_zero")]
    pub last_used: u64,
    pub advanced_open: bool,
    pub name: String,
    pub host: String,
    pub port: String,
    pub fallback: String,
    pub username: String,
    pub auth: Auth,
    pub screen: ScreenMode,
    #[serde(alias = "fixed_4k", deserialize_with = "read_resolution")]
    pub virtual_resolution: VirtualResolution,
    #[serde(skip_serializing_if = "FixedWindowSize::is_default")]
    pub fixed_window: FixedWindowSize,
    pub video_codec: VideoCodec,
    pub allow_standard_fallback: bool,
    pub mute_on_connect: bool,
    pub keep_awake: bool,
    pub remember: bool,
    pub credential_revision: u64,
    pub clipboard: bool,
    pub clipboard_to_mac: bool,
    pub clipboard_to_windows: bool,
    pub reconnect: bool,
    #[serde(rename = "modifier_layout", alias = "mac_shortcuts")]
    pub key_layout: ModifierLayout,
    pub reverse_scroll: bool,
    pub windows_ime: bool,
    // Retain pre-0.2.33 data for migration and downgrades. It is never
    // applied when selecting a connection or saving live preferences.
    #[serde(rename = "viewer_theme", skip_serializing_if = "Option::is_none")]
    pub legacy_theme: Option<Appearance>,
    pub read_only: bool,
    pub virtual_display: bool,
    #[serde(flatten, with = "crate::quality")]
    pub quality: Option<ard_core::FrameQuality>,
    pub ssh: bool,
    pub ssh_host: String,
    pub ssh_port: String,
    pub ssh_user: String,
    pub ssh_identity: String,
    pub wake_mac: String,
}

fn is_zero(n: &u64) -> bool {
    *n == 0
}

impl Default for Profile {
    fn default() -> Self {
        Self {
            id: String::new(),
            last_used: 0,
            advanced_open: false,
            name: String::new(),
            host: String::new(),
            port: "5900".into(),
            fallback: String::new(),
            username: String::new(),
            auth: Auth::Mac,
            screen: ScreenMode::Dynamic,
            virtual_resolution: VirtualResolution::Auto,
            fixed_window: FixedWindowSize::default(),
            video_codec: VideoCodec::Auto,
            allow_standard_fallback: true,
            mute_on_connect: false,
            keep_awake: false,
            remember: false,
            credential_revision: 0,
            clipboard: true,
            clipboard_to_mac: true,
            clipboard_to_windows: true,
            reconnect: true,
            key_layout: ModifierLayout::WINDOWS,
            reverse_scroll: false,
            windows_ime: false,
            legacy_theme: None,
            read_only: false,
            virtual_display: false,
            quality: None,
            ssh: false,
            ssh_host: String::new(),
            ssh_port: "22".into(),
            ssh_user: String::new(),
            ssh_identity: String::new(),
            wake_mac: String::new(),
        }
    }
}

impl Profile {
    pub fn modifier_layout(&self) -> ModifierLayout {
        self.key_layout
    }

    pub fn title(&self) -> &str {
        if self.name.trim().is_empty() {
            self.host.trim()
        } else {
            self.name.trim()
        }
    }

    pub fn matches_credential(&self, original: &Self) -> bool {
        self.host.trim().eq_ignore_ascii_case(original.host.trim())
            && self.port.trim() == original.port.trim()
            && self.fallback.trim() == original.fallback.trim()
            && self.username == original.username
            && self.auth == original.auth
            && self.ssh == original.ssh
            && (!self.ssh
                || (self.ssh_host.trim() == original.ssh_host.trim()
                    && self.ssh_port.trim() == original.ssh_port.trim()
                    && self.ssh_user.trim() == original.ssh_user.trim()
                    && self.ssh_identity.trim() == original.ssh_identity.trim()))
    }
}

macro_rules! launcher_preferences {
    ($($field:ident),+ $(,)?) => {
        pub fn preferences_changed(before: &Profile, draft: &Profile) -> bool {
            $(before.$field != draft.$field)||+
        }

        fn merge_preferences(stored: &mut Profile, before: &Profile, draft: &Profile) -> Option<()> {
            $(
                if before.$field != draft.$field {
                    if stored.$field != before.$field && stored.$field != draft.$field {
                        return None;
                    }
                    stored.$field = draft.$field.clone();
                }
            )+
            Some(())
        }

        pub fn refresh_preferences(form: &mut Profile, stored: &Profile) {
            $(form.$field = stored.$field.clone();)+
        }
    };
}

launcher_preferences!(
    advanced_open,
    name,
    port,
    fallback,
    auth,
    screen,
    virtual_resolution,
    fixed_window,
    video_codec,
    allow_standard_fallback,
    mute_on_connect,
    keep_awake,
    clipboard,
    clipboard_to_mac,
    clipboard_to_windows,
    reconnect,
    key_layout,
    reverse_scroll,
    windows_ime,
    read_only,
    virtual_display,
    quality,
    ssh,
    ssh_host,
    ssh_port,
    ssh_user,
    ssh_identity,
    wake_mac,
);

// Work on the latest row under the store lock. Preferences never write credentials.
pub fn apply_preferences(
    rows: &mut Vec<Profile>,
    expected: Option<&Profile>,
    before: &Profile,
    draft: &Profile,
) -> Option<(Profile, bool)> {
    if draft.id.is_empty() {
        let mut new = draft.clone();
        new.id = new_id();
        new.remember = false;
        new.credential_revision = 0;
        if rows.iter().any(|saved| {
            saved.host.trim().eq_ignore_ascii_case(new.host.trim())
                && saved.port.trim() == new.port.trim()
        }) {
            return None;
        }
        rows.push(new.clone());
        return Some((new, false));
    }
    let expected = expected?;
    let stored = rows.iter_mut().find(|saved| saved.id == draft.id)?;
    if stored.remember != expected.remember
        || stored.credential_revision != expected.credential_revision
        || !stored.matches_credential(expected)
    {
        return None;
    }
    let mut merged = stored.clone();
    merge_preferences(&mut merged, before, draft)?;
    if stored.screen != merged.screen && merged.screen == ScreenMode::Dynamic {
        merged.auth = Auth::Mac;
    }
    let retire = merged.remember && !merged.matches_credential(stored);
    if retire {
        merged.remember = false;
    }
    *stored = merged.clone();
    Some((merged, retire))
}

// Import the old per-host preference only once. A concurrent explicit
// selection in another launcher always wins over this migration.
pub fn import_legacy_appearance(
    path: &Path,
    profiles: &[Profile],
) -> io::Result<Option<Appearance>> {
    if path.try_exists()? {
        return Ok(None);
    }
    let mut choices = profiles
        .iter()
        .filter_map(|profile| profile.legacy_theme)
        .filter(|value| *value != Appearance::System);
    let Some(first) = choices.next() else {
        return Ok(None);
    };
    let value = if choices.all(|value| value == first) {
        first
    } else {
        Appearance::System
    };
    match write_json(path, &value, MOVEFILE_WRITE_THROUGH) {
        Ok(()) => Ok(Some(value)),
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
            appearance::load(path).map(Some)
        }
        Err(error) => Err(error),
    }
}

pub fn new_id() -> String {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    format!("{nanos:x}-{:x}", std::process::id())
}

pub fn path() -> io::Result<PathBuf> {
    std::env::var_os("LOCALAPPDATA")
        .map(|directory| {
            PathBuf::from(directory)
                .join("PerchDesk")
                .join("profiles.json")
        })
        .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "LOCALAPPDATA"))
}

pub fn load(path: &Path) -> io::Result<Vec<Profile>> {
    match fs::read(path) {
        Ok(contents) => serde_json::from_slice(&contents).map_err(io::Error::from),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(Vec::new()),
        Err(error) => Err(error),
    }
}

pub fn lock_store(path: &Path) -> io::Result<fs::File> {
    let lock = store_lock_file(path)?;
    lock.lock()?;
    Ok(lock)
}

pub fn try_lock_store(path: &Path) -> io::Result<fs::File> {
    let lock = store_lock_file(path)?;
    lock.try_lock().map_err(io::Error::from)?;
    Ok(lock)
}

fn store_lock_file(path: &Path) -> io::Result<fs::File> {
    let directory = path.parent().expect("profile directory");
    fs::create_dir_all(directory)?;
    fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(false)
        .open(directory.join("profiles.lock"))
}

pub fn read_bound_password(
    path: &Path,
    selected: &Profile,
    read: impl FnOnce(&str) -> io::Result<Zeroizing<String>>,
) -> io::Result<Option<Zeroizing<String>>> {
    // A profile selection must remain responsive while another connection saves.
    let _lock = try_lock_store(path)?;
    let latest = load(path)?;
    if selected.id.is_empty()
        || !latest.iter().any(|saved| {
            saved.id == selected.id
                && saved.remember
                && saved.credential_revision == selected.credential_revision
                && selected.matches_credential(saved)
        })
    {
        return Ok(None);
    }
    // Hold the same store lock as the writer so a rebind cannot occur before CredReadW.
    read(&selected.id).map(Some)
}

pub fn store(path: &Path, value: &(impl Serialize + ?Sized)) -> io::Result<()> {
    write_json(
        path,
        value,
        MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH,
    )
}

fn write_json(path: &Path, value: &(impl Serialize + ?Sized), flags: u32) -> io::Result<()> {
    let directory = path.parent().expect("profile directory");
    fs::create_dir_all(directory)?;
    let temporary = directory.join(format!("profiles-{}.tmp", new_id()));
    let mut file = fs::File::create_new(&temporary)?;
    let result = (|| {
        let mut bytes = serde_json::to_vec_pretty(value)?;
        bytes.push(b'\n');
        file.write_all(&bytes)?;
        file.sync_all()?;
        drop(file);
        let source = wide_path(&temporary);
        let destination = wide_path(path);
        // A short-lived reader without FILE_SHARE_DELETE can make the
        // rename fail even after a successful write. Retry just this step
        // without deleting the old file or rerunning the credential update.
        let mut delays = [4, 12].into_iter();
        loop {
            if unsafe { MoveFileExW(source.as_ptr(), destination.as_ptr(), flags) } != 0 {
                return Ok(());
            }
            let error = io::Error::last_os_error();
            if let Some(ERROR_ACCESS_DENIED | ERROR_SHARING_VIOLATION | ERROR_LOCK_VIOLATION) =
                error.raw_os_error().map(|code| code as u32)
                && let Some(delay) = delays.next()
            {
                std::thread::sleep(std::time::Duration::from_millis(delay));
            } else {
                return Err(error);
            }
        }
    })();
    if result.is_err() {
        let _ = fs::remove_file(temporary);
    }
    result
}

fn wide_path(path: &Path) -> Vec<u16> {
    path.as_os_str().encode_wide().chain(Some(0)).collect()
}

fn target(id: &str) -> Vec<u16> {
    format!("PerchDesk/Profile/{id}")
        .encode_utf16()
        .chain(Some(0))
        .collect()
}

pub fn read_password(id: &str) -> io::Result<Zeroizing<String>> {
    let target = target(id);
    let mut credential = std::ptr::null_mut();
    // CredReadW owns the returned credential and blob until CredFree.
    if unsafe { CredReadW(target.as_ptr(), CRED_TYPE_GENERIC, 0, &mut credential) } == 0 {
        return Err(io::Error::last_os_error());
    }
    let result = unsafe {
        let credential_ref = &*credential;
        if credential_ref.CredentialBlobSize == 0 {
            Ok(Zeroizing::new(String::new()))
        } else {
            let blob = std::slice::from_raw_parts_mut(
                credential_ref.CredentialBlob,
                credential_ref.CredentialBlobSize as usize,
            );
            let result = std::str::from_utf8(blob)
                .map(|password| Zeroizing::new(password.to_owned()))
                .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error));
            blob.zeroize();
            result
        }
    };
    unsafe { CredFree(credential.cast()) };
    result
}

pub fn save_password(id: &str, password: &str) -> io::Result<()> {
    if password.len() > CRED_MAX_CREDENTIAL_BLOB_SIZE as usize {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "密码超出凭据管理器长度限制",
        ));
    }
    let mut target = target(id);
    let mut username: Vec<_> = "PerchDesk".encode_utf16().chain(Some(0)).collect();
    let mut blob = Zeroizing::new(password.as_bytes().to_vec());
    let credential = CREDENTIALW {
        Type: CRED_TYPE_GENERIC,
        TargetName: target.as_mut_ptr(),
        CredentialBlobSize: blob.len() as u32,
        CredentialBlob: blob.as_mut_ptr(),
        Persist: CRED_PERSIST_LOCAL_MACHINE,
        UserName: username.as_mut_ptr(),
        ..Default::default()
    };
    if unsafe { CredWriteW(&credential, 0) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

pub fn delete_password(id: &str) -> io::Result<()> {
    let target = target(id);
    if unsafe { CredDeleteW(target.as_ptr(), CRED_TYPE_GENERIC, 0) } == 0 {
        let error = io::Error::last_os_error();
        if error.raw_os_error() != Some(1168) {
            return Err(error);
        }
    }
    Ok(())
}

#[cfg(test)]
mod resolution_tests {
    use super::*;

    #[test]
    fn modifier_layout_migrates_duplicate_keys_and_has_six_distinct_presets() {
        assert_eq!(Profile::default().modifier_layout().as_str(), "mco");
        for (text, code) in [
            ("{}", "mco"),
            (r#"{"mac_shortcuts":true}"#, "mco"),
            (r#"{"modifier_layout":"mmo"}"#, "mco"),
            (r#"{"modifier_layout":"mom"}"#, "moc"),
            (r#"{"mac_shortcuts":false}"#, "cmo"),
            (r#"{"modifier_layout":"unknown"}"#, "mco"),
        ] {
            let old: Profile = serde_json::from_str(text).unwrap();
            assert_eq!(old.modifier_layout().as_str(), code);
            let json = serde_json::to_string(&old).unwrap();
            assert!(!json.contains("mac_shortcuts"));
            let reopened: Profile = serde_json::from_str(&json).unwrap();
            assert_eq!(reopened.modifier_layout(), old.modifier_layout());
        }
        let mut choices = std::collections::BTreeSet::new();
        for layout in ModifierLayout::MAPPINGS {
            let mut letters: Vec<_> = layout.as_str().chars().collect();
            letters.sort_unstable();
            assert_eq!(letters, ['c', 'm', 'o']);
            assert!(choices.insert(layout.as_str()));
            let command_key = match layout.as_str() {
                "mco" | "moc" => "Ctrl",
                "cmo" | "omc" => "Win",
                "ocm" | "com" => "Alt",
                _ => unreachable!(),
            };
            assert_eq!(layout.command_key(), command_key);
            let before: Profile = serde_json::from_str(r#"{"mac_shortcuts":true}"#).unwrap();
            let draft = Profile {
                key_layout: layout,
                ..before.clone()
            };
            let mut stored = before.clone();
            stored.reverse_scroll = true;
            assert_eq!(
                preferences_changed(&before, &draft),
                layout != before.modifier_layout()
            );
            merge_preferences(&mut stored, &before, &draft).unwrap();
            assert!(stored.reverse_scroll && stored.matches_credential(&before));
            let reopened: Profile =
                serde_json::from_slice(&serde_json::to_vec(&stored).unwrap()).unwrap();
            assert_eq!(reopened.modifier_layout(), layout);
        }
        assert_eq!(choices.len(), 6);
    }

    #[test]
    fn original_viewer_preferences_merge_independently_and_keep_legacy_defaults() {
        let before: Profile = serde_json::from_str(r#"{"name":"legacy"}"#).unwrap();
        assert!(!before.reverse_scroll && !before.windows_ime);
        assert_eq!(before.legacy_theme, None);
        let mut saved = before.clone();
        let mut draft = before.clone();
        draft.reverse_scroll = true;
        assert!(preferences_changed(&before, &draft));
        merge_preferences(&mut saved, &before, &draft).unwrap();
        let mut other = before.clone();
        other.legacy_theme = Some(Appearance::Dark);
        assert!(!preferences_changed(&before, &other));
        other.windows_ime = true;
        assert!(preferences_changed(&before, &other));
        merge_preferences(&mut saved, &before, &other).unwrap();
        let reopened: Profile =
            serde_json::from_slice(&serde_json::to_vec(&saved).unwrap()).unwrap();
        assert!(reopened.reverse_scroll && reopened.windows_ime);
        assert_eq!(reopened.legacy_theme, None);
        assert!(reopened.matches_credential(&before));
        let mut form = before;
        refresh_preferences(&mut form, &reopened);
        assert!(!preferences_changed(&form, &reopened));
    }

    #[test]
    fn clipboard_directions_inherit_the_old_master_and_merge_independently() {
        for enabled in [false, true] {
            let json = format!(r#"{{"clipboard":{enabled}}}"#);
            let old: Profile = serde_json::from_str(&json).unwrap();
            assert!(old.clipboard_to_mac && old.clipboard_to_windows);
            for to_mac in [false, true] {
                for to_windows in [false, true] {
                    let mut saved = old.clone();
                    let mut draft = old.clone();
                    draft.clipboard_to_mac = to_mac;
                    draft.clipboard_to_windows = to_windows;
                    merge_preferences(&mut saved, &old, &draft).unwrap();
                    let row: Profile =
                        serde_json::from_str(&serde_json::to_string(&saved).unwrap()).unwrap();
                    assert_eq!(
                        (
                            row.clipboard,
                            row.clipboard_to_mac,
                            row.clipboard_to_windows
                        ),
                        (enabled, to_mac, to_windows)
                    );
                }
            }
        }
    }

    #[test]
    fn keep_awake_defaults_off_and_round_trips_per_profile() {
        let legacy: Profile = serde_json::from_str(r#"{"name":"legacy"}"#).unwrap();
        assert!(!legacy.keep_awake);
        let enabled = Profile {
            name: "enabled".into(),
            keep_awake: true,
            ..Profile::default()
        };
        let serialized = serde_json::to_string(&[legacy, enabled]).unwrap();
        let restored: Vec<Profile> = serde_json::from_str(&serialized).unwrap();
        assert!(!restored[0].keep_awake);
        assert!(restored[1].keep_awake);
    }

    #[test]
    fn upgrades_saved_profiles_and_round_trips_the_selected_mode() {
        for (json, expected) in [
            ("{}", VirtualResolution::Auto),
            (r#"{"fixed_4k":false}"#, VirtualResolution::Auto),
            (r#"{"fixed_4k":true}"#, VirtualResolution::Fixed4k),
            (r#"{"virtual_resolution":"auto"}"#, VirtualResolution::Auto),
            (
                r#"{"virtual_resolution":"logical"}"#,
                VirtualResolution::Logical,
            ),
            (
                r#"{"virtual_resolution":"physical"}"#,
                VirtualResolution::Physical,
            ),
            (
                r#"{"virtual_resolution":"retina"}"#,
                VirtualResolution::Retina,
            ),
            (r#"{"virtual_resolution":"4k"}"#, VirtualResolution::Fixed4k),
            (
                r#"{"virtual_resolution":"fixed-window"}"#,
                VirtualResolution::FixedWindow,
            ),
        ] {
            let profile: Profile = serde_json::from_str(json).unwrap();
            assert_eq!(profile.virtual_resolution, expected);
            assert_eq!(profile.fixed_window, FixedWindowSize::default());
            let saved = serde_json::to_string(&profile).unwrap();
            assert!(!saved.contains("fixed_4k"));
            assert_eq!(
                serde_json::from_str::<serde_json::Value>(&saved).unwrap()["virtual_resolution"],
                expected.studio_argument()
            );
            assert_eq!(
                serde_json::from_str::<Profile>(&saved)
                    .unwrap()
                    .virtual_resolution,
                expected
            );
        }
    }

    #[test]
    fn fixed_window_sizes_are_exact_local_pixels_and_round_trip() {
        for input in [" 2560*1440 ", "2560x1440", "2560 X 1440", "2560 × 1440"] {
            assert_eq!(
                FixedWindowSize::parse(input),
                Some(FixedWindowSize::default())
            );
        }
        for (input, width, height) in [
            ("640×480", 640, 480),
            ("16384×16384", 16384, 16384),
            ("1441×5123", 1441, 5123),
        ] {
            assert_eq!(
                FixedWindowSize::parse(input),
                Some(FixedWindowSize { width, height })
            );
        }
        for input in [
            "",
            "1920",
            "640*480*1",
            "639x480",
            "640x479",
            "16385x480",
            "640x16385",
            "6.4e2x480",
            "-640x480",
            "640x0",
        ] {
            assert_eq!(FixedWindowSize::parse(input), None, "{input}");
        }
        let profile = Profile {
            virtual_resolution: VirtualResolution::FixedWindow,
            fixed_window: FixedWindowSize {
                width: 1441,
                height: 5123,
            },
            ..Profile::default()
        };
        let json = serde_json::to_value(profile).unwrap();
        assert_eq!(
            json["fixed_window"],
            serde_json::json!({"width":1441,"height":5123})
        );
        assert_eq!(
            serde_json::from_value::<Profile>(json)
                .unwrap()
                .fixed_window
                .to_string(),
            "1441 × 5123"
        );
    }

    #[test]
    fn video_codec_round_trips_and_old_profiles_keep_auto() {
        let old: Profile = serde_json::from_str("{}").unwrap();
        assert_eq!(old.video_codec, VideoCodec::Auto);
        assert!(old.allow_standard_fallback);
        for codec in [VideoCodec::Auto, VideoCodec::H264, VideoCodec::Hevc] {
            let profile = Profile {
                video_codec: codec,
                allow_standard_fallback: false,
                ..Default::default()
            };
            let stored = serde_json::to_string(&profile).unwrap();
            let loaded = serde_json::from_str::<Profile>(&stored).unwrap();
            assert_eq!(loaded.video_codec, codec);
            assert!(!loaded.allow_standard_fallback);
        }
    }
}

#[cfg(test)]
mod credential_tests {
    use super::*;

    #[test]
    fn busy_destination_preserves_the_previous_profile_and_cleans_up() {
        use std::os::windows::fs::OpenOptionsExt;
        use windows_sys::Win32::Storage::FileSystem::FILE_SHARE_READ;

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("profiles.json");
        store(&path, &["old"]).unwrap();
        let before = fs::read(&path).unwrap();
        let reader = fs::File::options()
            .read(true)
            .share_mode(FILE_SHARE_READ)
            .open(&path)
            .unwrap();
        assert!(store(&path, &["new"]).is_err());
        assert_eq!(fs::read(&path).unwrap(), before);
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 1);
        drop(reader);
        store(&path, &["new"]).unwrap();
        assert_ne!(fs::read(&path).unwrap(), before);
    }

    #[test]
    fn stored_password_reads_require_the_current_binding_and_hold_the_store_lock() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("profiles.json");
        let selected = Profile {
            id: "fixture-id".into(),
            host: "fixture.example".into(),
            username: "fixture-user".into(),
            fallback: "192.0.2.10:5900".into(),
            ssh: true,
            ssh_host: "old-gateway.example".into(),
            remember: true,
            ..Profile::default()
        };
        let do_not_read = |_: &str| panic!("credential read for an outdated binding");
        for updated in [
            Profile {
                host: "new.example".into(),
                ..selected.clone()
            },
            Profile {
                username: "different-user".into(),
                ..selected.clone()
            },
            Profile {
                auth: Auth::Vnc,
                ..selected.clone()
            },
            Profile {
                fallback: "192.0.2.11:5900".into(),
                ..selected.clone()
            },
            Profile {
                ssh_host: "new-gateway.example".into(),
                ..selected.clone()
            },
            Profile {
                remember: false,
                ..selected.clone()
            },
            Profile {
                credential_revision: 1,
                ..selected.clone()
            },
        ] {
            store(&path, &[updated]).unwrap();
            assert!(
                read_bound_password(&path, &selected, do_not_read)
                    .unwrap()
                    .is_none()
            );
        }
        store(&path, &[] as &[Profile]).unwrap();
        assert!(
            read_bound_password(&path, &selected, do_not_read)
                .unwrap()
                .is_none()
        );

        store(&path, std::slice::from_ref(&selected)).unwrap();
        let active_writer = lock_store(&path).unwrap();
        let busy = read_bound_password(&path, &selected, do_not_read).unwrap_err();
        assert_eq!(busy.kind(), io::ErrorKind::WouldBlock);
        drop(active_writer);

        let password = read_bound_password(&path, &selected, |id| {
            assert_eq!(id, "fixture-id");
            let lock = store_lock_file(&path)?;
            let busy = lock.try_lock().map_err(io::Error::from).unwrap_err();
            assert_eq!(busy.kind(), io::ErrorKind::WouldBlock);
            Ok(Zeroizing::new("fixture-only".into()))
        })
        .unwrap()
        .expect("current binding is allowed to read the secret");
        assert!(&*password == "fixture-only");
    }
}
