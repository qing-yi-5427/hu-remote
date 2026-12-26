//! A single appearance preference for the launcher and every viewer process.
use serde::{Deserialize, Serialize};
use std::{
    fs, io,
    path::{Path, PathBuf},
    sync::mpsc,
    thread,
    time::Duration,
};

pub const FILE: &str = "appearance.json";

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Appearance {
    #[default]
    System,
    Light,
    Dark,
}

pub fn load(path: &Path) -> io::Result<Appearance> {
    let bytes = fs::read(path)?;
    Ok(serde_json::from_slice(&bytes)?)
}

// A Studio process can outlive the window that launched it. Check just the
// preference's timestamp off the render thread, without waking idle windows
// or forcing a WebView navigation. Dropping the sender stops the worker.
pub struct Watch {
    _stop: mpsc::Sender<()>,
}

pub fn watch(path: PathBuf, changed: impl Fn(Appearance) + Send + 'static) -> io::Result<Watch> {
    let (stop, stopped) = mpsc::channel();
    // Read a first snapshot on the worker, too. Another window may have
    // saved a new preference between the initial load and watch registration.
    let mut previous = None;
    thread::Builder::new()
        .name("appearance".into())
        .spawn(move || {
            while let Err(mpsc::RecvTimeoutError::Timeout) =
                stopped.recv_timeout(Duration::from_millis(750))
            {
                let current = match fs::metadata(&path).and_then(|metadata| metadata.modified()) {
                    Ok(stamp) => Some(stamp),
                    Err(error) if error.kind() == io::ErrorKind::NotFound => None,
                    Err(_) => continue,
                };
                if previous == Some(current) {
                    continue;
                }
                let value = if current.is_some() {
                    // Retain the last good choice on a transient read failure.
                    let Ok(value) = load(&path) else { continue };
                    value
                } else {
                    Appearance::System
                };
                previous = Some(current);
                changed(value);
            }
        })?;
    Ok(Watch { _stop: stop })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn watcher_picks_up_the_first_snapshot_changes_and_removal() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join(FILE);
        fs::write(&path, r#""dark""#).unwrap();
        let (tx, rx) = mpsc::channel();
        let watch = watch(path.clone(), move |value| {
            let _ = tx.send(value);
        })
        .unwrap();
        let next = || rx.recv_timeout(Duration::from_secs(5)).unwrap();
        assert_eq!(next(), Appearance::Dark);
        fs::write(&path, r#""light""#).unwrap();
        assert_eq!(next(), Appearance::Light);
        fs::remove_file(&path).unwrap();
        assert_eq!(next(), Appearance::System);
        drop(watch);
        assert_eq!(
            rx.recv_timeout(Duration::from_secs(2)),
            Err(mpsc::RecvTimeoutError::Disconnected)
        );
    }

    #[test]
    fn only_known_appearance_values_are_accepted() {
        for (value, bytes) in [
            (Appearance::System, r#""system""#),
            (Appearance::Light, r#""light""#),
            (Appearance::Dark, r#""dark""#),
        ] {
            assert_eq!(serde_json::to_string(&value).unwrap(), bytes);
            assert_eq!(serde_json::from_str::<Appearance>(bytes).unwrap(), value);
        }
        assert!(serde_json::from_str::<Appearance>(r#""invalid""#).is_err());
    }
}
