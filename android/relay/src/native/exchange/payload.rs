//! One-shot content delivery. Stage document-provider uploads of unknown
//! length and all downloaded files without retaining an entire file in RAM.
use super::CHUNK;
use std::{
    fs::{File, OpenOptions},
    io::{self, Read, Seek},
    path::Path,
};
use zeroize::Zeroizing;

// Only the Android caller chooses this path, inside its private cache.
// Exclusive creation avoids following links or touching existing files.
// Unlink before accepting any user data. Closing the final handle reclaims
// the space on every completion, cancellation, disconnect or process exit.
pub(super) fn private_stage(path: &Path) -> io::Result<File> {
    if !path.is_absolute() {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    let mut options = OpenOptions::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let file = options.read(true).write(true).create_new(true).open(path)?;
    std::fs::remove_file(path)?;
    Ok(file)
}

pub(super) enum Payload {
    Memory(Vec<u8>),
    Staged(File, usize),
}

impl Payload {
    pub(super) fn len(&self) -> usize {
        match self {
            Self::Memory(data) => data.len(),
            Self::Staged(_, size) => *size,
        }
    }

    pub(super) fn copy(mut self, mut write: impl FnMut(&[u8]) -> bool) -> bool {
        match &mut self {
            Self::Memory(bytes) => bytes.chunks(CHUNK).all(write),
            Self::Staged(file, size) => {
                // Validate and read on the Android content worker, never
                // on the control/notification thread.
                if !file.metadata().is_ok_and(|m| m.len() == *size as u64) || file.rewind().is_err()
                {
                    return false;
                }
                let mut buf = Zeroizing::new(vec![0; CHUNK.min(*size)]);
                while *size > 0 {
                    let part = &mut buf[..CHUNK.min(*size)];
                    if file.read_exact(part).is_err() || !write(part) {
                        return false;
                    }
                    *size -= part.len();
                }
                true
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    #[test]
    fn stages_are_exclusive_and_closed_on_size_or_writer_errors() {
        let dir = tempfile::tempdir().unwrap();
        let existing = dir.path().join("keep");
        std::fs::write(&existing, b"untouched").unwrap();
        assert!(private_stage(&existing).is_err());
        assert_eq!(std::fs::read(&existing).unwrap(), b"untouched");
        assert!(private_stage(Path::new("relative")).is_err());
        for n in [0, 1, CHUNK, CHUNK + 1, 3 * CHUNK + 33] {
            let path = dir.path().join("stage");
            let bytes: Vec<u8> = (0..n).map(|i| (i + i / 7) as u8).collect();
            let stage = |length| {
                let mut file = private_stage(&path).unwrap();
                assert!(File::open(&path).is_err());
                file.write_all(&bytes).unwrap();
                Payload::Staged(file, length)
            };
            assert!(!stage(n + 1).copy(|_| panic!("length mismatch")));
            let mut output = Vec::new();
            assert!(stage(n).copy(|part| {
                assert!(part.len() <= CHUNK);
                output.extend_from_slice(part);
                true
            }));
            assert_eq!(bytes, output);
            if n > 0 {
                let mut writes = 0;
                assert!(!stage(n).copy(|_| {
                    writes += 1;
                    false
                }));
                assert_eq!(writes, 1);
            }
            assert!(!path.exists());
        }
    }
}
