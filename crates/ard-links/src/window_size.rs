use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::fmt;
use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::net::{IpAddr, SocketAddrV6};
use std::path::{Path, PathBuf};

mod placement;
pub use placement::{Display, Geometry, Placement, WindowMemory};

/// Size of the remote picture inside a Windows window, in physical pixels.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FixedWindowSize {
    pub width: u32,
    pub height: u32,
}

impl Default for FixedWindowSize {
    fn default() -> Self {
        Self {
            width: 2560,
            height: 1440,
        }
    }
}

impl FixedWindowSize {
    pub fn new(width: u32, height: u32) -> Option<Self> {
        ((640..=16384).contains(&width) && (480..=16384).contains(&height))
            .then_some(Self { width, height })
    }

    pub fn from_dimensions(width: &str, height: &str) -> Option<Self> {
        fn pixels(value: &str) -> Option<u32> {
            let value = value.trim();
            if !value.bytes().all(|byte| byte.is_ascii_digit()) {
                return None;
            }
            value.parse().ok()
        }
        Self::new(pixels(width)?, pixels(height)?)
    }

    pub fn parse(text: &str) -> Option<Self> {
        let (width, height) = text.split_once(['×', 'x', 'X', '*'])?;
        Self::from_dimensions(width, height)
    }

    pub fn is_default(&self) -> bool {
        *self == Self::default()
    }
}

impl fmt::Display for FixedWindowSize {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} × {}", self.width, self.height)
    }
}

/// The configured host and RFB port identify the same Mac across viewer modes.
#[derive(Clone)]
pub struct MachineKey(String);

impl MachineKey {
    pub fn new(host: &str, port: u16) -> Option<Self> {
        let host = host.trim().trim_end_matches('.');
        let host = host
            .strip_prefix('[')
            .and_then(|host| host.strip_suffix(']'))
            .unwrap_or(host);
        if host.is_empty() || port == 0 {
            return None;
        }
        let host = match host.parse::<IpAddr>() {
            Ok(ip) => ip.to_canonical().to_string(),
            Err(_) if host.contains('%') => format!("[{host}]:{port}")
                .parse::<SocketAddrV6>()
                .map(|ip| ip.to_string())
                .unwrap_or_else(|_| host.to_ascii_lowercase()),
            Err(_) => host.to_ascii_lowercase(),
        };
        let digest = Sha256::digest(format!("{host}\0{port}"));
        Some(Self(format!("{digest:x}")))
    }

    /// A fixed window has user-specified content pixels. Moving it must not
    /// replace the normal position, size or maximization of a resizable viewer.
    pub fn fixed(&self) -> Self {
        Self(format!("{}.fixed", self.0))
    }

    pub fn legacy_size(&self) -> Option<WindowSize> {
        self.legacy_at(&directory()?)
    }

    fn legacy_at(&self, dir: &Path) -> Option<WindowSize> {
        let mut text = String::new();
        File::open(dir.join(format!("{}.txt", self.0)))
            .ok()?
            .take(33)
            .read_to_string(&mut text)
            .ok()?;
        if text.len() > 32 {
            return None;
        }
        let (width, height) = text.strip_suffix('\n')?.split_once(' ')?;
        WindowSize::new(
            f64::from(width.parse::<u32>().ok()?),
            f64::from(height.parse::<u32>().ok()?),
        )
    }

    fn load_at(&self, dir: &Path) -> Option<Placement> {
        let mut bytes = Vec::new();
        File::open(dir.join(format!("{}.json", self.0)))
            .ok()?
            .take(1025)
            .read_to_end(&mut bytes)
            .ok()?;
        if bytes.len() > 1024 {
            return None;
        }
        let placement: Placement = serde_json::from_slice(&bytes).ok()?;
        placement.valid().then_some(placement)
    }

    fn save_at(&self, dir: &Path, placement: &Placement) -> io::Result<()> {
        if !placement.valid() {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        fs::create_dir_all(dir)?;
        let mut new = tempfile::NamedTempFile::new_in(dir)?;
        serde_json::to_writer(&mut new, placement)?;
        writeln!(new)?;
        new.persist(dir.join(format!("{}.json", self.0)))?;
        Ok(())
    }

    pub fn load(&self) -> Option<Placement> {
        self.load_at(&directory()?)
    }

    fn save(&self, placement: &Placement) -> io::Result<()> {
        let dir = directory().ok_or(io::ErrorKind::NotFound)?;
        self.save_at(&dir, placement)
    }
}

fn directory() -> Option<PathBuf> {
    Some(PathBuf::from(std::env::var_os("LOCALAPPDATA")?).join("PerchDesk/window-sizes"))
}

/// The dimensions of the restored client area in Windows logical pixels.
#[derive(Debug, Clone, Copy, Eq, PartialEq)]
pub struct WindowSize {
    pub width: u32,
    pub height: u32,
}

impl WindowSize {
    pub fn new(width: f64, height: f64) -> Option<Self> {
        let width = width.round();
        let height = height.round();
        if !(1.0..=16384.0).contains(&width) || !(1.0..=16384.0).contains(&height) {
            return None;
        }
        Some(Self {
            width: width as u32,
            height: height as u32,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn endpoint_size_is_shared_across_case_and_address_spellings() {
        assert_eq!(
            MachineKey::new("Mac-Mini.LOCAL.", 5900).unwrap().0,
            MachineKey::new("mac-mini.local", 5900).unwrap().0,
        );
        assert_eq!(
            MachineKey::new("[2001:db8:0:0::1]", 5900).unwrap().0,
            MachineKey::new("2001:db8::1", 5900).unwrap().0,
        );
        assert_eq!(
            MachineKey::new("[fe80:0:0:0::1%7]", 5900).unwrap().0,
            MachineKey::new("fe80::1%7", 5900).unwrap().0,
        );
    }

    #[test]
    fn legacy_logical_sizes_are_still_read_without_modifying_the_file() {
        let dir = tempfile::tempdir().unwrap();
        let local = MachineKey::new("mac.local", 5900).unwrap();
        let path = dir.path().join(format!("{}.txt", local.0));
        fs::write(&path, "1080 720\n").unwrap();
        assert_eq!(local.legacy_at(dir.path()), WindowSize::new(1080.0, 720.0));
        assert_eq!(fs::read_to_string(&path).unwrap(), "1080 720\n");
        for invalid in ["NaN 900\n", "1 0\n", "16385 1\n", "800 600\ntrailing"] {
            fs::write(&path, invalid).unwrap();
            assert_eq!(local.legacy_at(dir.path()), None);
        }
    }
}
