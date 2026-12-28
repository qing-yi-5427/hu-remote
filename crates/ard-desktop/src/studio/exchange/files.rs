// SPDX-License-Identifier: MPL-2.0
// Ported from vendor/viewer/ard. See vendor/viewer/LICENSE.

//! User-mediated files. A Mac supplies only a proposed leaf name. Only
//! paths returned by a local picker or a local file drop are ever opened.
//! UI behavior mirrors vendor/viewer/ard/mirra-win-ui.js.
use crate::i18n::t;
use raw_window_handle::{
    DisplayHandle, HandleError, HasDisplayHandle, HasWindowHandle, RawWindowHandle,
    Win32WindowHandle, WindowHandle,
};
use std::{
    ffi::OsStr,
    fs::{self, OpenOptions},
    io::{self, Read, Write},
    num::NonZeroIsize,
    os::windows::{
        fs::{MetadataExt, OpenOptionsExt},
        io::AsRawHandle,
    },
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};
use windows_sys::Win32::Storage::FileSystem::{
    BY_HANDLE_FILE_INFORMATION, FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_OPEN_REPARSE_POINT,
    FILE_READ_ATTRIBUTES, GetFileInformationByHandle,
};

pub(super) const FILE_LIMIT: usize = 128 << 20;
pub(super) const IMAGE_LIMIT: usize = 8 << 20;

pub(super) struct Owner(pub isize);
impl HasDisplayHandle for Owner {
    fn display_handle(&self) -> Result<DisplayHandle<'_>, HandleError> {
        Ok(DisplayHandle::windows())
    }
}
impl HasWindowHandle for Owner {
    fn window_handle(&self) -> Result<WindowHandle<'_>, HandleError> {
        let id = NonZeroIsize::new(self.0).ok_or(HandleError::Unavailable)?;
        // SAFETY: pickers are modal and synchronous, invoked by the
        // focused window on its own UI thread for this handle's lifetime.
        Ok(unsafe { WindowHandle::borrow_raw(RawWindowHandle::Win32(Win32WindowHandle::new(id))) })
    }
}
impl Owner {
    pub fn dialog(&self, title: &str) -> rfd::FileDialog {
        rfd::FileDialog::new().set_parent(self).set_title(t(title))
    }
}

pub(super) fn user_home(username: &str) -> Option<String> {
    (!matches!(username, "" | "." | "..")
        && username
            .chars()
            .all(|c| c.is_alphanumeric() || matches!(c, '.' | '_' | '-')))
    .then(|| format!("/Users/{username}"))
}

pub(super) fn finder_paths(text: &str) -> Option<Vec<String>> {
    let mut candidates: Vec<String> = Vec::new();
    for path in text.lines().filter(|s| !s.is_empty()) {
        if !path.starts_with('/')
            || path.starts_with("//")
            || path.encode_utf16().count() > 2048
            || path.chars().any(|c| c < ' ' || c == '\\')
            || path.split('/').any(|s| matches!(s, "." | ".."))
        {
            return None;
        }
        if !candidates.iter().any(|p| p == path) {
            if candidates.len() >= 16 {
                return None;
            }
            candidates.push(path.to_owned());
        }
    }
    (!candidates.is_empty()).then_some(candidates)
}

pub(super) fn leaf(path: &Path) -> Option<&str> {
    let name = path.file_name()?.to_str()?;
    safe_name(name).then_some(name)
}
pub(super) fn safe_name(name: &str) -> bool {
    let stem = name
        .split('.')
        .next()
        .unwrap_or_default()
        .trim_end()
        .to_ascii_uppercase();
    !name.is_empty()
        && name.len() <= 255
        && !name.ends_with([' ', '.'])
        && !name.contains(['/', '\\', ':', '<', '>', '"', '|', '?', '*'])
        && !name
            .chars()
            .any(|ch| ch < ' ' || matches!(ch,'\u{202a}'..='\u{202e}'|'\u{2066}'..='\u{2069}'))
        && !matches!(
            stem.as_str(),
            "NUL" | "AUX" | "PRN" | "CON" | "CONIN$" | "CONOUT$"
        )
        && !["COM", "LPT"].iter().any(|p| {
            stem.strip_prefix(p).is_some_and(|s| {
                matches!(
                    s,
                    "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9" | "¹" | "²" | "³"
                )
            })
        })
}

pub(super) struct Source {
    pub name: String,
    pub modified: u64,
    pub size: u64,
    pub reader: SelectedFile,
}

/// Keep the approved handle through the final EOF. Reopening the filename
/// on another thread could read a replacement instead of the selected file.
pub(super) struct SelectedFile {
    file: fs::File,
    size: u64,
    write_time: u64,
    sent: u64,
}

impl Read for SelectedFile {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        let n = self.file.read(buf)?;
        self.sent += n as u64;
        if self.sent > self.size {
            return Err(io::ErrorKind::InvalidData.into());
        }
        if n == 0 {
            let current = self.file.metadata()?;
            if self.sent != self.size
                || current.len() != self.size
                || current.last_write_time() != self.write_time
            {
                return Err(io::ErrorKind::InvalidData.into());
            }
        }
        Ok(n)
    }
}

impl Source {
    // Image encoding needs the complete bounded representation. Generic
    // file uploads pass the reader to the session without this allocation.
    pub fn into_bytes(mut self) -> Result<Vec<u8>, &'static str> {
        let mut data = Vec::new();
        data.try_reserve_exact(self.size as usize)
            .map_err(|_| "无法读取所选文件。")?;
        self.reader
            .read_to_end(&mut data)
            .map_err(|e| match e.kind() {
                io::ErrorKind::InvalidData => "文件已更改，请重新选择。",
                _ => "无法读取所选文件。",
            })?;
        Ok(data)
    }
}

fn ordinary(meta: &fs::Metadata) -> bool {
    meta.is_file() && meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT == 0
}

pub(super) fn open(path: &Path, limit: usize) -> Result<Source, &'static str> {
    let name = leaf(path)
        .ok_or("该文件名无法安全地在 Windows 和 Mac 之间传输。")?
        .to_owned();
    let bad = "无法读取所选文件。";
    let invalid = "请选择普通文件。";
    let over = if limit == IMAGE_LIMIT {
        "图片超过 8 MiB。"
    } else {
        "单个文件最多 128 MiB。"
    };
    if !ordinary(&fs::symlink_metadata(path).map_err(|_| bad)?) {
        return Err(invalid);
    }
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)
        .map_err(|_| bad)?;
    let meta = file.metadata().map_err(|_| bad)?;
    if !ordinary(&meta) {
        return Err(invalid);
    }
    if meta.len() > limit as u64 {
        return Err(over);
    }
    let modified = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map_or(0, |d| d.as_secs());
    Ok(Source {
        name,
        modified,
        size: meta.len(),
        reader: SelectedFile {
            file,
            size: meta.len(),
            write_time: meta.last_write_time(),
            sent: 0,
        },
    })
}

#[derive(PartialEq, Eq, Debug)]
struct Stamp {
    volume: u32,
    index: u64,
    length: u64,
    written: SystemTime,
    created: u64,
}
fn stamp(path: &Path) -> io::Result<Option<Stamp>> {
    // Use the file identity as well as timestamps. A same-name replacement
    // can inherit the original file's creation time and byte count.
    let candidate = OpenOptions::new()
        .access_mode(FILE_READ_ATTRIBUTES)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path);
    match candidate {
        Ok(file) => {
            let m = file.metadata()?;
            if !ordinary(&m) {
                return Err(io::ErrorKind::InvalidInput.into());
            }
            let mut info = BY_HANDLE_FILE_INFORMATION::default();
            // SAFETY: this handle stays open through the call. The output
            // buffer has the size and alignment required by Win32.
            if unsafe { GetFileInformationByHandle(file.as_raw_handle(), &mut info) } == 0 {
                return Err(io::Error::last_os_error());
            }
            Ok(Some(Stamp {
                volume: info.dwVolumeSerialNumber,
                index: u64::from(info.nFileIndexHigh) << 32 | u64::from(info.nFileIndexLow),
                length: m.len(),
                written: m.modified()?,
                created: m.creation_time(),
            }))
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}

// The picker is the overwrite confirmation. A new or changed object
// after that confirmation must not be replaced by a delayed write.
pub(super) struct Destination {
    path: PathBuf,
    confirmed: Option<Stamp>,
}
impl Destination {
    pub fn selected(path: PathBuf) -> io::Result<Self> {
        let name = path
            .file_name()
            .and_then(OsStr::to_str)
            .ok_or(io::ErrorKind::InvalidInput)?;
        if !safe_name(name) {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        Ok(Self {
            confirmed: stamp(&path)?,
            path,
        })
    }
    pub fn save(self, data: &[u8], active: impl Fn() -> bool) -> io::Result<()> {
        let dir = self.path.parent().ok_or(io::ErrorKind::InvalidInput)?;
        let mut stage = tempfile::NamedTempFile::new_in(dir)?;
        for chunk in data.chunks(1 << 20) {
            if !active() {
                return Err(io::ErrorKind::Interrupted.into());
            }
            stage.write_all(chunk)?;
        }
        stage.as_file().sync_all()?;
        if !active() || stamp(&self.path)? != self.confirmed {
            return Err(io::ErrorKind::Interrupted.into());
        }
        if self.confirmed.is_some() {
            stage.persist(self.path)?;
        } else {
            stage.persist_noclobber(self.path)?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn picker_paths_and_finder_selection_stay_distinct() {
        assert_eq!(user_home("张三.01").as_deref(), Some("/Users/张三.01"));
        for u in ["", "..", "a/b", "a:b", "a\\b", "root\n"] {
            assert!(user_home(u).is_none());
        }
        assert_eq!(finder_paths("/a\r\n/b\n/a\n").unwrap(), ["/a", "/b"]);
        for p in ["", "a", "/a\nb", "/x/../b", "/a\0b", "//host/a", "/x\\y"] {
            assert!(finder_paths(p).is_none());
        }
        let paths = (0..17).map(|i| format!("/文稿/{i}")).collect::<Vec<_>>();
        assert_eq!(finder_paths(&paths[..16].join("\n")).unwrap().len(), 16);
        assert!(finder_paths(&paths.join("\n")).is_none());
        for bad in [
            "",
            "../x",
            "a\\b",
            "a:b",
            "pixel\u{202e}jpg.exe",
            "COM1 .txt",
            "LPT³",
            "conout$",
            "NUL.txt",
            "a.",
        ] {
            assert!(!safe_name(bad), "{bad}");
        }
        assert!(safe_name("2026 年的首张照片 🖼.png"));
    }
    #[test]
    fn bounded_file_read_and_atomic_save_only_touch_a_private_fixture() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("文件-é.bin");
        let data = vec![45; 1024];
        fs::write(&file, &data).unwrap();
        let src = open(&file, 1024).unwrap();
        assert_eq!(src.name, "文件-é.bin");
        assert!(src.modified > 0);
        assert_eq!(src.into_bytes().unwrap(), data);
        assert!(open(&file, 1023).is_err());
        assert!(open(dir.path(), FILE_LIMIT).is_err());
        let new = dir.path().join("new.dat");
        Destination::selected(new.clone())
            .unwrap()
            .save(b"one", || true)
            .unwrap();
        let dest = Destination::selected(new.clone()).unwrap();
        fs::write(&new, b"newer copy").unwrap();
        assert!(dest.save(b"old", || true).is_err());
        assert_eq!(fs::read(&new).unwrap(), b"newer copy");
        assert!(
            Destination::selected(new.clone())
                .unwrap()
                .save(b"cancelled", || false)
                .is_err()
        );
        assert_eq!(fs::read(&new).unwrap(), b"newer copy");
        Destination::selected(new.clone())
            .unwrap()
            .save(&[], || true)
            .unwrap();
        assert_eq!(fs::metadata(new).unwrap().len(), 0);
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 2);
    }
    #[test]
    fn the_approved_handle_is_not_reopened_and_rejects_growth_or_short_reads() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("picked.bin");
        fs::write(&file, b"original").unwrap();
        let src = open(&file, FILE_LIMIT).unwrap();
        let old = dir.path().join("original.bin");
        fs::rename(&file, &old).unwrap();
        fs::write(&file, b"replaced").unwrap();
        assert_eq!(src.into_bytes().unwrap(), b"original");
        let src = open(&file, FILE_LIMIT).unwrap();
        fs::write(&file, b"cut").unwrap();
        assert!(src.into_bytes().is_err());
        let src = open(&file, FILE_LIMIT).unwrap();
        fs::write(&file, b"grew again").unwrap();
        assert!(src.into_bytes().is_err());
        assert_eq!(fs::read(old).unwrap(), b"original");
        assert_eq!(fs::read(file).unwrap(), b"grew again");
    }

    #[test]
    fn interrupted_mid_save_and_just_before_commit_leave_no_temp_or_overwrite() {
        use std::cell::Cell;
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("keep.bin");
        fs::write(&target, b"keep me").unwrap();
        let payload = vec![78; (2 << 20) + 1];
        for stop in [2, 4] {
            let dest = Destination::selected(target.clone()).unwrap();
            let calls = Cell::new(0);
            let e = dest
                .save(&payload, || {
                    calls.set(calls.get() + 1);
                    calls.get() != stop
                })
                .unwrap_err();
            assert_eq!(e.kind(), io::ErrorKind::Interrupted);
            assert_eq!(calls.get(), stop);
            assert_eq!(fs::read(&target).unwrap(), b"keep me");
            assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 1);
        }
        let dest = Destination::selected(target.clone()).unwrap();
        let old = dir.path().join("old.bin");
        fs::rename(&target, &old).unwrap();
        fs::write(&target, b"new one").unwrap();
        assert_ne!(
            stamp(&target).unwrap().unwrap().index,
            stamp(&old).unwrap().unwrap().index
        );
        assert!(dest.save(b"replace", || true).is_err());
        assert_eq!(fs::read(&old).unwrap(), b"keep me");
        assert_eq!(fs::read(&target).unwrap(), b"new one");
    }

    #[test]
    fn a_new_destination_cannot_clobber_a_later_file() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("repair.txt");
        let save = Destination::selected(file.clone()).unwrap();
        fs::write(&file, b"keep").unwrap();
        assert!(save.save(b"replace", || true).is_err());
        assert_eq!(fs::read(file).unwrap(), b"keep");
    }
}
