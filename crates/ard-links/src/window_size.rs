use sha2::{Digest, Sha256};
use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::net::{IpAddr, SocketAddrV6};
use std::path::{Path, PathBuf};

/// The configured host and RFB port identify the same Mac across viewer modes.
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
        Some(Self(format!("{digest:x}.txt")))
    }

    pub fn load(&self) -> Option<WindowSize> {
        self.load_at(&directory()?)
    }

    pub fn save(&self, size: WindowSize) -> io::Result<()> {
        let dir = directory().ok_or(io::ErrorKind::NotFound)?;
        self.save_at(&dir, size)
    }

    fn load_at(&self, dir: &Path) -> Option<WindowSize> {
        let mut text = String::new();
        File::open(dir.join(&self.0))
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

    fn save_at(&self, dir: &Path, size: WindowSize) -> io::Result<()> {
        if WindowSize::new(f64::from(size.width), f64::from(size.height)).is_none() {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        fs::create_dir_all(dir)?;
        let mut new = tempfile::NamedTempFile::new_in(dir)?;
        writeln!(new, "{} {}", size.width, size.height)?;
        new.persist(dir.join(&self.0))?;
        Ok(())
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
    fn machines_have_separate_normal_dimensions_and_invalid_records_are_ignored() {
        let dir = tempfile::tempdir().unwrap();
        let local = MachineKey::new("mac.local", 5900).unwrap();
        let different_port = MachineKey::new("mac.local", 5901).unwrap();
        let different_host = MachineKey::new("second.local", 5900).unwrap();
        for width in [960.0, 1080.5] {
            let size = WindowSize::new(width, 720.0).unwrap();
            local.save_at(dir.path(), size).unwrap();
            assert_eq!(local.load_at(dir.path()), Some(size));
        }
        assert_eq!(different_port.load_at(dir.path()), None);
        assert_eq!(different_host.load_at(dir.path()), None);
        fs::write(dir.path().join(&local.0), "NaN 900\n").unwrap();
        assert_eq!(local.load_at(dir.path()), None);
    }
}
