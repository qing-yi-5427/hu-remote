use clipboard_win::{Clipboard as WindowsClipboard, Getter, formats::Unicode, raw};
use serde::{Deserialize, Serialize};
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
    },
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

pub struct Clipboard {
    owner: isize,
    device: Option<arboard::Clipboard>,
    seen: u32,
    baseline: u32,
    remote: Option<u32>,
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
            }
            Operation::Read { id, force, observe } => {
                let before = sequence();
                let text = if observe {
                    self.seen = before;
                    None
                } else {
                    self.read(force)
                };
                let current = sequence();
                let text = (before == current).then_some(text).flatten();
                let image = (!observe && text.is_none())
                    .then(crate::image_clipboard::image_sequence)
                    .flatten()
                    .filter(|&image| image == current);
                send_reply(
                    view,
                    Reply {
                        remote: before == current && current != 0 && self.remote == Some(current),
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
                let outcome = self.write(text, force);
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

    fn write(&mut self, text: String, force: bool) -> &'static str {
        let text = Zeroizing::new(text);
        if text.len() > MAX_BYTES || text.contains('\0') {
            return "unsupported";
        }
        // The clipboard stays open through the comparison and the write. The
        // Studio window owns the clipboard if EmptyClipboard is needed.
        let Ok(_clipboard) = WindowsClipboard::new_for(self.owner as _) else {
            return "busy";
        };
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
        let replace = match should_replace(self.seen, sequence(), local_text, &text, force) {
            Ok(replace) => replace,
            Err(outcome) => return outcome,
        };
        if replace && raw::set_string(&text).is_err() {
            return "busy";
        }
        let current = sequence();
        self.seen = current;
        self.remote = Some(current);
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
        Ok(Operation::Baseline) => (),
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
    use super::should_replace;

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
