//! Shared AAC and software HEVC loader. The updater replaces only the EXE.
//! Official builds carry a complete, dynamically replaceable copy of the DLL.

use libloading::os::windows::{
    LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR, LOAD_LIBRARY_SEARCH_SYSTEM32, Library,
};
use std::{io, path::Path};

pub const NAME: &str = "hu-avcodec-aac.dll";
pub const BUNDLED: bool = cfg!(hu_bundled_codec);

fn open(path: &Path) -> io::Result<Library> {
    if !path.is_absolute() {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    // SAFETY: Each caller supplies the packaged library or a compatible
    // user-selected replacement. No current-directory or PATH lookup.
    unsafe {
        Library::load_with_flags(
            path,
            LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR | LOAD_LIBRARY_SEARCH_SYSTEM32,
        )
        .map_err(io::Error::other)
    }
}

#[cfg(not(hu_bundled_codec))]
pub fn load() -> io::Result<Library> {
    open(&std::env::current_exe()?.with_file_name(NAME))
}

#[cfg(hu_bundled_codec)]
pub fn load() -> io::Result<Library> {
    use std::path::PathBuf;
    if let Some(replacement) = std::env::var_os("HU_REMOTE_CODEC_DLL") {
        return open(Path::new(&replacement));
    }
    let bytes = include_bytes!(env!("HU_BUNDLED_CODEC"));
    let sibling = std::env::current_exe()?.with_file_name(NAME);
    if let Ok(_lock) = verified(&sibling, bytes) {
        return open(&sibling);
    }
    let base = std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
        .ok_or(io::ErrorKind::NotFound)?;
    let path = base
        .join("HuRemote/Codecs")
        .join(env!("HU_CODEC_DIGEST"))
        .join(NAME);
    let _lock = cached(&path, bytes)?;
    open(&path)
}

// Keep the checked file open without write or delete sharing until LoadLibrary
// returns. Never execute an unverified sidecar from a download directory.
#[cfg(any(hu_bundled_codec, test))]
fn verified(path: &Path, bytes: &[u8]) -> io::Result<std::fs::File> {
    use std::{io::Read, os::windows::fs::OpenOptionsExt};
    let mut file = std::fs::File::options()
        .read(true)
        .share_mode(1)
        .open(path)?;
    if file.metadata()?.len() != bytes.len() as u64 {
        return Err(io::ErrorKind::InvalidData.into());
    }
    let mut buf = [0; 16384];
    for part in bytes.chunks(buf.len()) {
        let block = &mut buf[..part.len()];
        file.read_exact(block)?;
        if block != part {
            return Err(io::ErrorKind::InvalidData.into());
        }
    }
    Ok(file)
}

#[cfg(any(hu_bundled_codec, test))]
fn cached(path: &Path, bytes: &[u8]) -> io::Result<std::fs::File> {
    use std::io::Write;
    if let Ok(file) = verified(path, bytes) {
        return Ok(file);
    }
    let dir = path.parent().ok_or(io::ErrorKind::InvalidInput)?;
    std::fs::create_dir_all(dir)?;
    let mut temp = tempfile::NamedTempFile::new_in(dir)?;
    temp.write_all(bytes)?;
    temp.flush()?;
    // Close the writer before publishing. A second viewer may have won
    // the race and already locked the correct file.
    let mut pending = temp.into_temp_path();
    // Windows may briefly deny replacement immediately after the corrupt DLL
    // was closed. Only retry the atomic rename, never relax verification.
    let mut delays = [5, 20, 75].into_iter();
    while let Err(error) = pending.persist(path) {
        if let Ok(file) = verified(path, bytes) {
            return Ok(file);
        }
        let Some(ms) = delays
            .next()
            .filter(|_| matches!(error.error.raw_os_error(), Some(5 | 32)))
        else {
            return Err(error.error);
        };
        pending = error.path;
        std::thread::sleep(std::time::Duration::from_millis(ms));
    }
    verified(path, bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cache_is_complete_locked_and_repaired_before_use() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("codec").join(NAME);
        let bytes = vec![19; 33001];
        let first = cached(&path, &bytes).unwrap();
        let other_viewer = cached(&path, &bytes).unwrap();
        assert!(std::fs::write(&path, b"unexpected").is_err());
        drop((first, other_viewer));
        std::fs::write(&path, vec![3; bytes.len()]).unwrap();
        assert!(verified(&path, &bytes).is_err());
        drop(cached(&path, &bytes).unwrap());
        assert_eq!(std::fs::read(&path).unwrap(), bytes);
        assert_eq!(
            std::fs::read_dir(path.parent().unwrap()).unwrap().count(),
            1
        );
        assert!(open(Path::new(NAME)).is_err());
    }
}
