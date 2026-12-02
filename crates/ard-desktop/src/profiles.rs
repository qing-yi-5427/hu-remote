use std::fs;
use std::io::{self, Write};
use std::os::windows::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

pub use ard_links::window_size::FixedWindowSize;
use serde::{Deserialize, Serialize};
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

#[derive(Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Profile {
    pub id: String,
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
    pub remember: bool,
    pub clipboard: bool,
    pub reconnect: bool,
    pub mac_shortcuts: bool,
    pub read_only: bool,
    pub virtual_display: bool,
    pub reduced_color: bool,
    pub ssh: bool,
    pub ssh_host: String,
    pub ssh_port: String,
    pub ssh_user: String,
    pub ssh_identity: String,
    pub wake_mac: String,
    /// SHA-256 of the RSA login key this Mac presented on the first trusted
    /// connection, stored as `host:port#hex`. A pin recorded for another
    /// address is ignored, so editing the address never locks a profile out.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub pinned_server_key: String,
}

impl Default for Profile {
    fn default() -> Self {
        Self {
            id: String::new(),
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
            remember: false,
            clipboard: true,
            reconnect: true,
            mac_shortcuts: true,
            read_only: false,
            virtual_display: false,
            reduced_color: false,
            ssh: false,
            ssh_host: String::new(),
            ssh_port: "22".into(),
            ssh_user: String::new(),
            ssh_identity: String::new(),
            wake_mac: String::new(),
            pinned_server_key: String::new(),
        }
    }
}

impl Profile {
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

    fn pin_endpoint(&self) -> String {
        format!(
            "{}:{}#",
            self.host.trim().to_ascii_lowercase(),
            self.port.trim()
        )
    }

    /// The pin for the current address. `None` means this Mac is not trusted yet.
    pub fn pinned_server_key(&self) -> Option<[u8; 32]> {
        let hex = self
            .pinned_server_key
            .strip_prefix(self.pin_endpoint().as_str())?;
        if hex.len() != 64 {
            return None;
        }
        let mut key = [0u8; 32];
        for (slot, pair) in key.iter_mut().zip(hex.as_bytes().as_chunks::<2>().0) {
            *slot = u8::from_str_radix(std::str::from_utf8(pair).ok()?, 16).ok()?;
        }
        Some(key)
    }

    /// Remember the key this Mac authenticated with, so a later impersonation is
    /// refused instead of silently accepting the account and password.
    pub fn set_pinned_server_key(&mut self, key: Option<[u8; 32]>) {
        self.pinned_server_key = match key {
            Some(bytes) => {
                let mut pin = self.pin_endpoint();
                for byte in bytes {
                    pin.push_str(&format!("{byte:02x}"));
                }
                pin
            }
            None => String::new(),
        };
    }
}

/// Record the login key of a saved profile without touching its other fields.
pub fn pin_server_key(path: &Path, id: &str, pin: &str) -> io::Result<()> {
    let _lock = lock_store(path)?;
    let mut latest = load(path)?;
    let Some(profile) = latest.iter_mut().find(|profile| profile.id == id) else {
        return Ok(());
    };
    profile.pinned_server_key = pin.to_owned();
    store(path, &latest)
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
    let directory = path.parent().expect("profile directory");
    fs::create_dir_all(directory)?;
    let lock = fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(false)
        .open(directory.join("profiles.lock"))?;
    lock.lock()?;
    Ok(lock)
}

pub fn store(path: &Path, value: &(impl Serialize + ?Sized)) -> io::Result<()> {
    let directory = path.parent().expect("profile directory");
    fs::create_dir_all(directory)?;
    let temporary = directory.join(format!("profiles-{}.tmp", new_id()));
    let result = (|| {
        let mut file = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temporary)?;
        serde_json::to_writer_pretty(&mut file, value)?;
        file.write_all(b"\n")?;
        file.sync_all()?;
        drop(file);
        let source = wide_path(&temporary);
        let destination = wide_path(path);
        // SAFETY: both paths are NUL-terminated UTF-16 buffers that outlive the
        // call, and MoveFileExW keeps neither pointer.
        let moved = unsafe {
            MoveFileExW(
                source.as_ptr(),
                destination.as_ptr(),
                MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH,
            )
        };
        if moved == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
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
    // SAFETY: `target` is NUL-terminated and outlives the call; on success
    // CredReadW stores a credential it owns until the CredFree below.
    if unsafe { CredReadW(target.as_ptr(), CRED_TYPE_GENERIC, 0, &mut credential) } == 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: CredReadW succeeded, so `credential` points to a valid CREDENTIALW
    // whose blob holds `CredentialBlobSize` bytes until CredFree.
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
    // SAFETY: frees the credential CredReadW returned, exactly once; the blob
    // borrowed above is no longer used.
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
    // SAFETY: every pointer in `credential` refers to a local buffer that lives
    // until the call returns; CredWriteW copies them.
    if unsafe { CredWriteW(&credential, 0) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

pub fn delete_password(id: &str) -> io::Result<()> {
    let target = target(id);
    // SAFETY: `target` is NUL-terminated and outlives the call.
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
        for codec in [VideoCodec::Auto, VideoCodec::H264, VideoCodec::Hevc] {
            let profile = Profile {
                video_codec: codec,
                ..Default::default()
            };
            let stored = serde_json::to_string(&profile).unwrap();
            assert_eq!(
                serde_json::from_str::<Profile>(&stored)
                    .unwrap()
                    .video_codec,
                codec
            );
        }
    }

    #[test]
    fn a_login_key_pin_belongs_to_the_address_it_was_recorded_for() {
        let mut profile = Profile {
            host: "Mini.local".into(),
            ..Profile::default()
        };
        assert_eq!(profile.pinned_server_key(), None);
        profile.set_pinned_server_key(Some([0xab; 32]));
        assert_eq!(profile.pinned_server_key(), Some([0xab; 32]));
        let stored: Profile =
            serde_json::from_str(&serde_json::to_string(&profile).unwrap()).unwrap();
        assert_eq!(stored.pinned_server_key(), Some([0xab; 32]));
        profile.host = "other.local".into();
        assert_eq!(profile.pinned_server_key(), None);
        profile.set_pinned_server_key(None);
        assert!(profile.pinned_server_key.is_empty());
    }
}
