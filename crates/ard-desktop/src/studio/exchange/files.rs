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
        fs::{FileExt, MetadataExt, OpenOptionsExt},
        io::AsRawHandle,
    },
    path::{Component, Path, PathBuf},
    sync::Arc,
    time::{SystemTime, UNIX_EPOCH},
};
use windows_sys::Win32::Storage::FileSystem::{
    BY_HANDLE_FILE_INFORMATION, FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_OPEN_REPARSE_POINT,
    FILE_READ_ATTRIBUTES, GetFileInformationByHandle,
};

pub(super) const FILE_LIMIT: usize = 128 << 20;
pub(super) const IMAGE_LIMIT: usize = 8 << 20;

pub(in crate::studio) struct Owner(pub isize);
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

/// On Windows tempfile::tempfile opens a new exclusive object with
/// FILE_FLAG_DELETE_ON_CLOSE. Its name never comes from the Mac, and no
/// code here ever reopens it. Unsupported temp storage can use the original
/// bounded in-memory download API before any network request is sent.
pub(super) struct Stage {
    file: fs::File,
    written: u64,
}

impl Stage {
    pub fn create() -> io::Result<Self> {
        Ok(Self {
            file: tempfile::tempfile()?,
            written: 0,
        })
    }

    pub fn complete(self, size: u64) -> Option<Content> {
        (size == self.written && size <= FILE_LIMIT as u64)
            .then(|| Content::Staged(Arc::new(self.file), size as usize))
    }
}

impl Write for Stage {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        if bytes.len() > FILE_LIMIT - self.written as usize {
            return Err(io::ErrorKind::InvalidData.into());
        }
        let n = self.file.write(bytes)?;
        self.written += n as u64;
        Ok(n)
    }
    fn flush(&mut self) -> io::Result<()> {
        self.file.flush()?;
        if self.file.metadata()?.len() != self.written {
            return Err(io::ErrorKind::InvalidData.into());
        }
        Ok(())
    }
}

#[derive(Clone)]
pub(super) enum Content {
    Memory(Arc<Vec<u8>>),
    Staged(Arc<fs::File>, usize),
}

impl Content {
    pub fn len(&self) -> usize {
        match self {
            Self::Memory(bytes) => bytes.len(),
            Self::Staged(_, len) => *len,
        }
    }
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
pub(in crate::studio) struct Destination {
    path: PathBuf,
    confirmed: Option<Stamp>,
}
impl Destination {
    pub fn selected(path: PathBuf) -> io::Result<Self> {
        let name = path
            .file_name()
            .and_then(OsStr::to_str)
            .ok_or(io::ErrorKind::InvalidInput)?;
        if !safe_name(name)
            || !path.is_absolute()
            || path
                .components()
                .any(|part| matches!(part, Component::ParentDir))
        {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        Ok(Self {
            confirmed: stamp(&path)?,
            path,
        })
    }
    pub(in crate::studio::exchange) fn save_content(
        self,
        data: &Content,
        active: impl Fn() -> bool,
    ) -> io::Result<()> {
        let (file, len) = match data {
            Content::Memory(bytes) => return self.save(bytes, active),
            Content::Staged(file, len) => (file, len),
        };
        self.commit(active, |out, active| {
            if file.metadata()?.len() != *len as u64 {
                return Err(io::ErrorKind::InvalidData.into());
            }
            // Always start at offset zero. A failed save or a different
            // destination volume cannot consume the retained receipt.
            let mut buffer = vec![0; (*len).min(1 << 20)];
            let mut pos = 0;
            while pos < *len {
                if !active() {
                    return Err(io::ErrorKind::Interrupted.into());
                }
                let want = buffer.len().min(*len - pos);
                let n = file.seek_read(&mut buffer[..want], pos as u64)?;
                if n == 0 {
                    return Err(io::ErrorKind::UnexpectedEof.into());
                }
                out.write_all(&buffer[..n])?;
                pos += n;
            }
            Ok(())
        })
    }
    pub(in crate::studio) fn save(self, data: &[u8], active: impl Fn() -> bool) -> io::Result<()> {
        self.commit(active, |out, active| {
            for chunk in data.chunks(1 << 20) {
                if !active() {
                    return Err(io::ErrorKind::Interrupted.into());
                }
                out.write_all(chunk)?;
            }
            Ok(())
        })
    }
    fn commit(
        self,
        active: impl Fn() -> bool,
        copy: impl FnOnce(&mut fs::File, &dyn Fn() -> bool) -> io::Result<()>,
    ) -> io::Result<()> {
        let dir = self.path.parent().ok_or(io::ErrorKind::InvalidInput)?;
        let mut stage = tempfile::NamedTempFile::new_in(dir)?;
        copy(stage.as_file_mut(), &active)?;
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
    fn a_staged_file_stays_exclusive_and_can_be_retried_after_cancel_or_replacement() {
        use std::cell::Cell;
        let tmp = tempfile::tempdir().unwrap();
        let dir = tempfile::tempdir().unwrap();
        let mut stage = Stage {
            file: tempfile::tempfile_in(tmp.path()).unwrap(),
            written: 0,
        };
        let bytes = (0..(2 << 20) + 51)
            .map(|i| (i * 47) as u8)
            .collect::<Vec<_>>();
        for chunk in bytes.chunks(8191) {
            stage.write_all(chunk).unwrap();
        }
        stage.flush().unwrap();
        let name = fs::read_dir(tmp.path())
            .unwrap()
            .next()
            .unwrap()
            .unwrap()
            .path();
        assert!(fs::File::open(&name).is_err());
        let payload = stage.complete(bytes.len() as u64).unwrap();
        assert!(fs::File::open(&name).is_err());
        let path = dir.path().join("copy.bin");
        fs::write(&path, b"keep").unwrap();
        let target = Destination::selected(path.clone()).unwrap();
        let n = Cell::new(0);
        assert_eq!(
            target
                .save_content(&payload, || {
                    n.set(n.get() + 1);
                    n.get() < 3
                })
                .unwrap_err()
                .kind(),
            io::ErrorKind::Interrupted
        );
        assert_eq!(fs::read(&path).unwrap(), b"keep");
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 1);
        let target = Destination::selected(path.clone()).unwrap();
        fs::write(&path, b"replacement").unwrap();
        assert!(target.save_content(&payload, || true).is_err());
        assert_eq!(fs::read(&path).unwrap(), b"replacement");
        let target = Destination::selected(path.clone()).unwrap();
        target.save_content(&payload, || true).unwrap();
        assert_eq!(fs::read(path).unwrap(), bytes);
        drop(payload);
        assert_eq!(fs::read_dir(tmp.path()).unwrap().count(), 0);
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 1);
    }

    #[test]
    #[ignore = "requires system temp and the checkout target directory on different volumes"]
    fn staging_across_two_windows_volumes() {
        let target_root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target");
        let source = tempfile::tempdir().unwrap();
        let dest = tempfile::tempdir_in(target_root.canonicalize().unwrap()).unwrap();
        let probe = source.path().join("volume-check");
        let path = dest.path().join("copy.bin");
        fs::write(&probe, b"source").unwrap();
        fs::write(&path, b"previous").unwrap();
        assert_ne!(
            stamp(&probe).unwrap().unwrap().volume,
            stamp(&path).unwrap().unwrap().volume
        );
        let mut stage = Stage {
            file: tempfile::tempfile_in(source.path()).unwrap(),
            written: 0,
        };
        let bytes = (0..(4 << 20) + 1)
            .map(|i| (i * 19) as u8)
            .collect::<Vec<_>>();
        stage.write_all(&bytes).unwrap();
        stage.flush().unwrap();
        let content = stage.complete(bytes.len() as u64).unwrap();
        let target = Destination::selected(path.clone()).unwrap();
        assert!(target.save_content(&content, || false).is_err());
        assert_eq!(fs::read(&path).unwrap(), b"previous");
        Destination::selected(path.clone())
            .unwrap()
            .save_content(&content, || true)
            .unwrap();
        drop(content);
        assert_eq!(fs::read(&path).unwrap(), bytes);
        assert_eq!(fs::read_dir(dest.path()).unwrap().count(), 1);
        assert_eq!(fs::read_dir(source.path()).unwrap().count(), 1);
    }

    #[test]
    fn invalid_paths_lengths_and_unfinished_stages_do_not_escape() {
        assert!(Destination::selected(PathBuf::from("relative.txt")).is_err());
        let dir = tempfile::tempdir().unwrap();
        assert!(Destination::selected(dir.path().join("../outside")).is_err());
        let mut stage = Stage {
            file: tempfile::tempfile_in(dir.path()).unwrap(),
            written: 0,
        };
        stage.write_all(b"partial").unwrap();
        assert!(stage.complete(8).is_none());
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 0);
        let mut stage = Stage::create().unwrap();
        stage.write_all(b"cut").unwrap();
        stage.file.set_len(0).unwrap();
        assert!(stage.flush().is_err());
        let path = dir.path().join("zero.txt");
        let zero = Stage::create().unwrap().complete(0).unwrap();
        Destination::selected(path.clone())
            .unwrap()
            .save_content(&zero, || true)
            .unwrap();
        assert_eq!(fs::metadata(path).unwrap().len(), 0);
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
