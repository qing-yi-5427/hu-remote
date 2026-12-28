// SPDX-License-Identifier: MPL-2.0
// Ported from vendor/viewer/ard. See vendor/viewer/LICENSE.

//! Cursor ownership belongs to the picture that was presented. The next
//! display description or the next HP offer can already refer to another
//! surface while the previous one is still visible.
mod overlay;
pub use overlay::{CursorOverlay, Readback};

use crate::hp_control::StreamConfig;

/// Snapshot of the two independent capture decisions made at offer time.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Capture {
    pub without_cursor: bool,
    pub on_virtual_display: bool,
}

impl From<&StreamConfig> for Capture {
    fn from(stream: &StreamConfig) -> Self {
        Self {
            without_cursor: stream.capture_without_cursor,
            on_virtual_display: stream.capture_on_virtual_display,
        }
    }
}

impl Capture {
    /// The v0.3.5 overlay detector only runs on the Windows viewer.
    pub fn overlay_enabled(self) -> bool {
        self.without_cursor && self.on_virtual_display
    }

    pub fn hide_local(self, server_visible: bool, overlay_hidden: bool) -> bool {
        !server_visible || (self.on_virtual_display && (!self.without_cursor || overlay_hidden))
    }

    /// ARD 1100 can arrive after the actual motion. In virtual HP mode
    /// pointer motion comes from local input or the encoded picture.
    pub fn allow_remote_position(self) -> bool {
        !self.on_virtual_display
    }
}

/// Tracks choices across a handoff, including changes while a replacement
/// offer is already in flight. Never request a new stream for an overlay:
/// the application on the Mac may paint one even in cursorless video.
#[derive(Debug)]
pub struct CursorPolicy {
    requested_virtual: bool,
    reported_virtual: Option<bool>,
    local_enabled: bool,
    read_only: bool,
    control: bool,
    pending: bool,
    visible: Option<Capture>,
}

impl CursorPolicy {
    /// read_only is the user's intended final mode. Waiting for proof of
    /// virtual ownership temporarily restricts input, not this preference.
    pub fn new(requested_virtual: bool, local_enabled: bool, read_only: bool) -> Self {
        Self {
            requested_virtual,
            reported_virtual: None,
            local_enabled,
            read_only,
            control: true,
            pending: false,
            visible: None,
        }
    }

    pub fn reported(&mut self, virtual_display: bool) {
        self.reported_virtual = Some(virtual_display);
    }

    pub fn set_local(&mut self, enabled: bool) {
        if self.local_enabled != enabled {
            self.local_enabled = enabled;
            self.pending = true;
        }
    }

    pub fn set_read_only(&mut self, read_only: bool) {
        let old = self.offer();
        self.read_only = read_only;
        self.pending |= old != self.offer();
    }

    pub fn set_control(&mut self, allowed: bool) {
        let old = self.offer();
        self.control = allowed;
        self.pending |= old != self.offer();
    }

    pub fn offer(&self) -> Capture {
        // During virtual login the metadata can still describe the login
        // screen. The first offer belongs to the requested display.
        let on_virtual_display = (self.requested_virtual && self.visible.is_none())
            || self.reported_virtual.unwrap_or(self.requested_virtual);
        Capture {
            on_virtual_display,
            without_cursor: self.requested_virtual
                && on_virtual_display
                && self.local_enabled
                && !self.read_only
                && self.control,
        }
    }

    pub fn presented(&mut self, stream: &StreamConfig) {
        self.visible = Some(Capture::from(stream));
    }

    pub fn take_reoffer(&mut self, streaming: bool, reoffering: bool) -> Option<Capture> {
        if !self.pending || !streaming || reoffering {
            return None;
        }
        let shown = self.visible?;
        self.pending = false;
        let next = self.offer();
        (shown.on_virtual_display
            && self.reported_virtual != Some(false)
            && shown.without_cursor != next.without_cursor)
            .then_some(next)
    }

    pub fn closed(&mut self) {
        self.pending = false;
        self.visible = None;
        self.reported_virtual = None;
    }
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod differential;
