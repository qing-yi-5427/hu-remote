// SPDX-License-Identifier: MPL-2.0
// Ported from vendor/viewer/ard. See vendor/viewer/LICENSE.

//! Windows IME conversion controls missing from egui. The VK aliases
//! follow winit 0.30's keyboard_layout.rs. The actions mirror the original
//! viewer's DOMKeyTable and Windows special handling in input/keyboard.js.
use super::{Change, Location, Pending, process_fallback};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
    GetKeyboardLayout, VK_CONVERT, VK_JUNJA, VK_KANA, VK_KANJI, VK_NONCONVERT, VK_OEM_FINISH,
};

const KANJI: u32 = 0xff21;
const MUHENKAN: u32 = 0xff22;
const HENKAN: u32 = 0xff23;
const ROMAJI: u32 = 0xff24;
const KATAKANA: u32 = 0xff26;
const HANGUL: u32 = 0xff31;
const HANJA: u32 = 0xff34;
const JEONJA: u32 = 0xff38;

// The same virtual keys can be Kana/Hangul or Kanji/Hanja. Save only
// the active remote action so a layout change cannot strand a modifier.
#[derive(Default)]
pub(super) struct LayoutKeys([Option<u32>; 3]);

fn alias(vk: u16) -> Option<usize> {
    match vk {
        VK_KANA => Some(0),
        VK_KANJI => Some(1),
        VK_OEM_FINISH => Some(2),
        _ => None,
    }
}

pub(super) fn current(vk: u16, down: bool) -> u16 {
    if down && alias(vk).is_some() {
        // SAFETY: read the calling UI thread's layout only after the
        // focused viewer and current keyboard authority have been checked.
        unsafe { GetKeyboardLayout(0) as usize as u16 }
    } else {
        0
    }
}

fn mapped_alias(vk: u16, language: u16) -> Option<u32> {
    const JAPANESE: u16 = 0x11;
    const KOREAN: u16 = 0x12;
    // PRIMARYLANGID(LOWORD(hkl)), matching winit.
    match (vk, language & 0x03ff) {
        (VK_KANA, JAPANESE) => Some(ROMAJI),
        (VK_KANJI, JAPANESE) => Some(KANJI),
        (VK_OEM_FINISH, JAPANESE) => Some(KATAKANA),
        (VK_KANA, KOREAN) => Some(HANGUL),
        (VK_KANJI, KOREAN) => Some(HANJA),
        _ => None,
    }
}

pub(super) fn repeats(symbol: u32) -> bool {
    matches!(symbol, KANJI | MUHENKAN | HENKAN | HANGUL | HANJA | JEONJA)
}

impl Pending {
    fn conversion_edge(&mut self, symbol: u32, down: bool) {
        // Some Japanese controls never report a real up on Windows.
        let pulse = matches!(symbol, ROMAJI | KATAKANA);
        if down || !pulse {
            self.push(Change::Special {
                symbol,
                down,
                solo: false,
            });
        }
        if down && pulse {
            self.push(Change::Special {
                symbol,
                down: false,
                solo: false,
            });
        }
    }

    pub(super) fn conversion(&mut self, vk: u16, down: bool, flags: isize, language: u16) -> bool {
        let target = match vk {
            VK_CONVERT => Some(HENKAN),
            VK_NONCONVERT => Some(MUHENKAN),
            VK_JUNJA => Some(JEONJA),
            _ => {
                let Some(slot) = alias(vk) else {
                    return false;
                };
                let previous = self.layout_keys.0[slot].take();
                if down {
                    let current = if flags & (1 << 30) != 0 && previous.is_some() {
                        previous
                    } else {
                        mapped_alias(vk, language)
                    };
                    if let Some(old) = previous
                        && previous != current
                    {
                        self.conversion_edge(old, false);
                    }
                    self.layout_keys.0[slot] = current;
                    current
                } else {
                    previous
                }
            }
        };
        if let Some(symbol) = target {
            self.conversion_edge(symbol, down);
        }
        if process_fallback(flags) {
            // A key can also arrive as a printable physical fallback.
            // Keep the actual key when this layout has no known alias.
            self.push(Change::Boundary {
                down,
                location: if target.is_some() {
                    Location::ProcessEcho
                } else {
                    Location::Main
                },
            });
        }
        true
    }
}
