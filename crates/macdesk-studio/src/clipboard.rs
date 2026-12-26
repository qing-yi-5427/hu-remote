use clipboard_win::{Clipboard as WindowsClipboard, Getter, formats::Unicode, raw};
use serde::{Deserialize, Serialize};
use std::time::{Duration, Instant};
use windows_sys::Win32::System::DataExchange::GetClipboardSequenceNumber;
use zeroize::Zeroizing;

const MAX_BYTES: usize = 1024 * 1024;

#[derive(Deserialize)]
#[serde(tag = "kind")]
enum Operation {
    #[serde(rename = "read")]
    Read {
        id: u32,
        force: bool,
        #[serde(default)]
        observe: bool,
        #[serde(rename = "copyId")]
        copy_id: Option<u32>,
    },
    #[serde(rename = "copy")]
    Copy { id: u32 },
    #[serde(rename = "baseline")]
    Baseline,
    #[serde(rename = "write")]
    Write {
        text: String,
        force: bool,
        #[serde(rename = "requestId")]
        request_id: Option<u32>,
    },
}

#[derive(Serialize)]
struct Reply {
    remote: bool,
    id: u32,
    text: Option<String>,
    image: Option<u32>,
    sequence: Option<u32>,
    baseline: Option<u32>,
}

// A copy initiated in the foreground can finish just after Alt+Tab. The
// sequence is fixed at the gesture, even if a later poll observes a new copy.
#[derive(Clone, Copy)]
struct PendingCopy {
    id: u32,
    sequence: u32,
    deadline: Instant,
}

impl PendingCopy {
    fn expected(self, id: u32, now: Instant) -> Option<u32> {
        (self.id == id && self.sequence != 0 && now < self.deadline).then_some(self.sequence)
    }
}

pub struct Clipboard {
    owner: isize,
    device: Option<arboard::Clipboard>,
    seen: u32,
    baseline: u32,
    remote: Option<u32>,
    pending_copy: Option<PendingCopy>,
}

impl Clipboard {
    pub fn new(owner: isize) -> Self {
        let baseline = sequence();
        Self {
            owner,
            device: None,
            seen: baseline,
            baseline,
            remote: None,
            pending_copy: None,
        }
    }

    pub fn handle(&mut self, view: &wry::WebView, json: &str) {
        if json.len() > 6 * MAX_BYTES + 256 {
            return;
        }
        let Ok(message) = serde_json::from_str::<Operation>(json) else {
            return;
        };
        match message {
            Operation::Baseline => {
                self.baseline = sequence();
                self.seen = self.baseline;
                self.remote = None;
                self.pending_copy = None;
            }
            Operation::Copy { id } => {
                self.pending_copy = Some(PendingCopy {
                    id,
                    sequence: sequence(),
                    deadline: Instant::now() + Duration::from_secs(2),
                });
            }
            Operation::Read {
                id,
                force,
                observe,
                copy_id,
            } => {
                let before = sequence();
                // A quick Ctrl+V should use the new Mac pasteboard instead of
                // pushing the old Windows text back before the reply arrives.
                let prefer_mac = copy_id.is_some_and(|id| self.copy_sequence(id) == Some(before));
                let text = if prefer_mac {
                    None
                } else if observe {
                    self.seen = before;
                    None
                } else {
                    self.read(force)
                };
                let current = sequence();
                let text = (before == current).then_some(text).flatten();
                let image = (!observe && !prefer_mac && text.is_none())
                    .then(crate::image_clipboard::image_sequence)
                    .flatten()
                    .filter(|&image| image == current);
                send_reply(
                    view,
                    Reply {
                        remote: before == current
                            && current != 0
                            && (prefer_mac || self.remote == Some(current)),
                        id,
                        text,
                        image,
                        sequence: (current != 0).then_some(current),
                        baseline: (self.baseline != 0).then_some(self.baseline),
                    },
                );
            }
            Operation::Write {
                text,
                force,
                request_id,
            } => {
                let outcome = self.write(text, force, request_id);
                let request = request_id.map_or_else(|| "null".to_owned(), |id| id.to_string());
                let _ = view.evaluate_script(&format!(
                    "window.perchDeskClipboardWriteStatus?.('{outcome}',{force},{request})"
                ));
            }
        }
    }

    fn device(&mut self) -> Option<&mut arboard::Clipboard> {
        if self.device.is_none() {
            self.device = arboard::Clipboard::new().ok();
        }
        self.device.as_mut()
    }

    fn read(&mut self, force: bool) -> Option<String> {
        let current = sequence();
        if self.remote == Some(current) || (!force && current == self.seen) {
            return None;
        }
        let text = match self.device()?.get_text() {
            Ok(text) => Some(text),
            Err(arboard::Error::ContentNotAvailable) => None,
            Err(_) => return None,
        };
        if sequence() != current {
            return None;
        }
        self.seen = current;
        text.filter(|text| text.len() <= MAX_BYTES && !text.contains('\0'))
    }

    fn copy_sequence(&self, id: u32) -> Option<u32> {
        self.pending_copy?.expected(id, Instant::now())
    }

    fn write(&mut self, text: String, force: bool, request_id: Option<u32>) -> &'static str {
        let text = Zeroizing::new(text);
        let expected = match (force, request_id) {
            (false, Some(id)) => match self.copy_sequence(id) {
                Some(expected) => expected,
                None => return "local-changed",
            },
            _ => self.seen,
        };
        if text.len() > MAX_BYTES || text.contains('\0') {
            return "unsupported";
        }
        // The clipboard stays open through the comparison and the write. The
        // Studio window owns the clipboard if EmptyClipboard is needed.
        let Ok(_clipboard) = WindowsClipboard::new_for(self.owner as _) else {
            return "busy";
        };
        if !force && sequence() != expected {
            return "local-changed";
        }
        let mut local = Zeroizing::new(String::new());
        let local_text = if raw::is_format_avail((&Unicode).into()) {
            if Unicode.read_clipboard(&mut *local).is_err() {
                return "busy";
            }
            Some(local.as_str())
        } else {
            None
        };
        // Reading Unicode can cause a delayed clipboard format to render.
        let replace = match should_replace(expected, sequence(), local_text, &text, force) {
            Ok(replace) => replace,
            Err(outcome) => return outcome,
        };
        if replace && raw::set_string(&text).is_err() {
            return "busy";
        }
        let current = sequence();
        self.seen = current;
        self.remote = Some(current);
        self.pending_copy = None;
        "written"
    }
}

fn should_replace(
    seen: u32,
    current: u32,
    local: Option<&str>,
    incoming: &str,
    force: bool,
) -> Result<bool, &'static str> {
    if current == 0 {
        return Err("busy");
    }
    if !force && current != seen {
        // A new local copy may have the same text as the previous copy and
        // different HTML, image or file formats. The sequence takes priority.
        return Err("local-changed");
    }
    // An unseen equal copy must not be tagged as an echo. Once seen,
    // keep all additional formats by leaving equal text untouched.
    Ok(local != Some(incoming))
}

fn send_reply(view: &wry::WebView, reply: Reply) {
    if let Ok(reply) = serde_json::to_string(&reply) {
        let reply = Zeroizing::new(reply);
        let script = Zeroizing::new(format!(
            "window.perchDeskClipboardResult?.({})",
            reply.as_str()
        ));
        let _ = view.evaluate_script(&script);
    }
}

#[cfg(feature = "qa")]
pub fn observe(view: &wry::WebView, json: &str) {
    if json.len() > 6 * MAX_BYTES + 256 {
        return;
    }
    match serde_json::from_str::<Operation>(json) {
        Ok(Operation::Baseline | Operation::Copy { .. }) => (),
        Ok(Operation::Read { id, .. }) => send_reply(
            view,
            Reply {
                remote: false,
                id,
                text: None,
                image: None,
                sequence: None,
                baseline: None,
            },
        ),
        Ok(Operation::Write { text, force, .. }) => {
            let marker = "PerchDesk QA · Mac 往 Windows\n测试 🪺 2921";
            let matched = text.replace("\r\n", "\n") == marker;
            let _ =
                view.evaluate_script(&format!("window.perchDeskQaClipEvent?.({matched},{force})"));
        }
        Err(_) => {}
    }
}

fn sequence() -> u32 {
    unsafe { GetClipboardSequenceNumber() }
}

#[cfg(test)]
mod tests {
    use super::{Duration, Instant, Operation, PendingCopy, should_replace};

    #[test]
    fn delayed_copy_cannot_win_over_a_newer_windows_copy_or_cross_requests() {
        let now = Instant::now();
        let copy = PendingCopy {
            id: 34,
            sequence: 41,
            deadline: now + Duration::from_secs(2),
        };
        let expected = copy.expected(34, now).unwrap();
        assert_eq!(
            should_replace(expected, 41, None, "remote", false),
            Ok(true)
        );
        assert_eq!(
            should_replace(expected, 42, Some("new"), "remote", false),
            Err("local-changed")
        );
        assert_eq!(copy.expected(33, now), None);
        assert_eq!(copy.expected(34, copy.deadline), None);
        assert_eq!(
            PendingCopy {
                sequence: 0,
                ..copy
            }
            .expected(34, now),
            None
        );
    }

    #[test]
    fn keyboard_copy_and_paste_keep_their_sequence_guard_across_ipc() {
        let parse = |s: &str| serde_json::from_str::<Operation>(s).unwrap();
        assert!(matches!(
            parse(r#"{"kind":"copy","id":7}"#),
            Operation::Copy { id: 7 }
        ));
        assert!(matches!(
            parse(r#"{"kind":"write","requestId":7,"force":false,"text":"demo"}"#),
            Operation::Write {
                request_id: Some(7),
                force: false,
                ..
            }
        ));
        assert!(matches!(
            parse(r#"{"kind":"read","id":9,"copyId":7,"force":true}"#),
            Operation::Read {
                copy_id: Some(7),
                force: true,
                ..
            }
        ));
    }

    #[test]
    fn an_unseen_copy_blocks_automatic_writes_even_when_its_text_was_reused() {
        assert_eq!(
            should_replace(
                5,
                6,
                Some("same text as the previous copy"),
                "remote",
                false
            ),
            Err("local-changed")
        );
        assert_eq!(
            should_replace(5, 6, None, "remote", false),
            Err("local-changed")
        );
    }

    #[test]
    fn equal_text_never_clears_the_clipboard_formats() {
        assert_eq!(
            should_replace(5, 6, Some("same"), "same", false),
            Err("local-changed")
        );
        for (seen, force) in [(6, false), (5, true), (6, true)] {
            assert_eq!(
                should_replace(seen, 6, Some("same"), "same", force),
                Ok(false)
            );
        }
    }

    #[test]
    fn explicit_receive_and_unchanged_automatic_receive_can_write() {
        assert_eq!(
            should_replace(5, 6, Some("local"), "remote", true),
            Ok(true)
        );
        assert_eq!(should_replace(6, 6, None, "remote", false), Ok(true));
    }

    #[test]
    fn an_unavailable_sequence_remains_retryable() {
        assert_eq!(should_replace(5, 0, None, "remote", true), Err("busy"));
        assert_eq!(should_replace(5, 0, None, "remote", false), Err("busy"));
    }
}
