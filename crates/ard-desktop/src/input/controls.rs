// SPDX-License-Identifier: MPL-2.0
// Ported from vendor/viewer/ard. See vendor/viewer/LICENSE.

//! The on-disk names and defaults are shared with studio-controls.json
//! and the original viewer's desk-controls.js.
use super::{COMMAND, CONTROL, OPTION, SHIFT};
use serde::{Deserialize, Serialize};
use std::{
    fs,
    io::{self, Read, Write},
    path::Path,
};

const FILE: &str = "studio-controls.json";

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct StudioControls {
    pub shortcuts: Vec<String>,
    /// Three-finger up, down, left, right and tap, in that order.
    pub bindings: [String; 5],
    pub trackpad: bool,
    pub keyboard_pointer: bool,
    #[serde(default)]
    pub caps_lock_passthrough: bool,
    pub idle_minutes: u8,
}

impl Default for StudioControls {
    fn default() -> Self {
        Self {
            shortcuts: [
                "Cmd+Tab",
                "Cmd+Space",
                "Cmd+C",
                "Cmd+V",
                "Cmd+Z",
                "Cmd+Shift+4",
                "Ctrl+Up",
                "Ctrl+Down",
                "Ctrl+Left",
                "Ctrl+Right",
            ]
            .map(String::from)
            .to_vec(),
            bindings: [
                "Ctrl+Up",
                "Ctrl+Down",
                "Ctrl+Left",
                "Ctrl+Right",
                "Keyboard",
            ]
            .map(String::from),
            trackpad: false,
            keyboard_pointer: false,
            caps_lock_passthrough: false,
            idle_minutes: 0,
        }
    }
}

impl StudioControls {
    pub fn load() -> Self {
        crate::profiles::path()
            .and_then(|path| Self::read(&path.with_file_name(FILE)))
            .unwrap_or_default()
    }

    pub fn save(&self) -> io::Result<()> {
        self.write(&crate::profiles::path()?.with_file_name(FILE))
    }

    fn read(path: &Path) -> io::Result<Self> {
        let mut bytes = Vec::new();
        fs::File::open(path)?.take(4097).read_to_end(&mut bytes)?;
        if bytes.len() > 4096 {
            return Err(io::ErrorKind::InvalidData.into());
        }
        let prefs: Self = serde_json::from_slice(&bytes)?;
        // The old settings file accepted unknown labels. Preserve its other
        // preferences and leave such a label inert at dispatch.
        if !prefs.valid_record() {
            return Err(io::ErrorKind::InvalidData.into());
        }
        Ok(prefs)
    }

    fn write(&self, path: &Path) -> io::Result<()> {
        let data = serde_json::to_vec(self)?;
        if !self.validate() || data.len() > 4096 {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        let dir = path.parent().ok_or(io::ErrorKind::NotFound)?;
        fs::create_dir_all(dir)?;
        let mut file = tempfile::NamedTempFile::new_in(dir)?;
        file.write_all(&data)?;
        file.flush()?;
        file.persist(path)?;
        Ok(())
    }

    fn valid_record(&self) -> bool {
        (1..=32).contains(&self.shortcuts.len())
            && self
                .shortcuts
                .iter()
                .chain(&self.bindings)
                .all(|s| !s.is_empty() && s.len() <= 48 && !s.chars().any(char::is_control))
            && matches!(self.idle_minutes, 0 | 5 | 15 | 30 | 60)
    }

    pub fn validate(&self) -> bool {
        self.valid_record()
            && self
                .shortcuts
                .iter()
                .chain(&self.bindings)
                .all(|s| s == "Keyboard" || parse_shortcut(s).is_some())
    }
}

/// A shortcut stores Mac roles directly. It bypasses the configurable
/// physical Ctrl / Win / Alt mapping, including for Control + Space.
pub(super) fn parse_shortcut(label: &str) -> Option<Vec<u32>> {
    if label.is_empty() || label.len() > 48 || label.chars().any(char::is_control) {
        return None;
    }
    let mut parts = label.trim().split('+').map(str::trim);
    let key = parts.next_back()?;
    let mut chord = Vec::with_capacity(5);
    for modifier in parts {
        let symbol = match modifier {
            "Cmd" => COMMAND,
            "Ctrl" => CONTROL,
            "Shift" => SHIFT,
            "Opt" => OPTION,
            _ => return None,
        };
        if chord.contains(&symbol) {
            return None;
        }
        chord.push(symbol);
    }
    let symbol = match key {
        "Space" => 32,
        "Tab" => 0xff09,
        "Enter" => 0xff0d,
        "Esc" => 0xff1b,
        "Up" => 0xff52,
        "Down" => 0xff54,
        "Left" => 0xff51,
        "Right" => 0xff53,
        "Backspace" => 0xff08,
        "Delete" => 0xffff,
        "Home" => 0xff50,
        "End" => 0xff57,
        s if s.len() == 1 && s.as_bytes()[0].is_ascii_graphic() => {
            u32::from(s.as_bytes()[0].to_ascii_lowercase())
        }
        _ => {
            let number = key.strip_prefix('F')?;
            if number.starts_with('0') || !number.bytes().all(|b| b.is_ascii_digit()) {
                return None;
            }
            let n = number.parse::<u32>().ok()?;
            if !(1..=24).contains(&n) {
                return None;
            }
            0xffbd + n
        }
    };
    chord.push(symbol);
    Some(chord)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn old_controls_load_and_save_without_changing_bindings_or_replacing_invalid_files() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join(FILE);
        fs::write(&path,r#"{"shortcuts":["Cmd+Space"],"bindings":["Ctrl+Up","Ctrl+Down","Ctrl+Left","Ctrl+Right","Keyboard"],"trackpad":true,"keyboardPointer":false,"idleMinutes":5}"#).unwrap();
        let mut controls = StudioControls::read(&path).unwrap();
        assert!(controls.trackpad && !controls.caps_lock_passthrough);
        controls.caps_lock_passthrough = true;
        controls.write(&path).unwrap();
        let saved = StudioControls::read(&path).unwrap();
        assert_eq!(saved, controls);
        controls.bindings[2] = "Cmd+Cmd+Up".into();
        assert!(controls.write(&path).is_err());
        assert_eq!(StudioControls::read(&path).unwrap(), saved);
        assert_eq!(saved.bindings, StudioControls::default().bindings);
    }

    #[test]
    fn labels_keep_exact_order_and_limit_roles_and_function_keys() {
        assert!(StudioControls::default().validate());
        assert_eq!(
            parse_shortcut(" Opt + Ctrl+Cmd+Shift+ X ").unwrap(),
            [OPTION, CONTROL, COMMAND, SHIFT, 120]
        );
        assert_eq!(parse_shortcut("F24").unwrap(), [0xffbd + 24]);
        for bad in [
            "F25",
            "F0",
            "F01",
            "Shift",
            "Keyboard",
            "Tab+Up",
            "Ctrl+Ctrl+C",
            "Ctrl++",
            "Command+C",
            "Ctrl+中文",
            "cmd+A",
            "\nTab",
        ] {
            assert!(parse_shortcut(bad).is_none(), "{bad}");
        }
    }
}
