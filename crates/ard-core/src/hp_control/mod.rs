// SPDX-License-Identifier: MPL-2.0
// Ported from vendor/viewer/ard. See vendor/viewer/LICENSE.

//! Native high-performance ARD control plane, independent of the host UI,
//! socket transport and GPU. Feed it authenticated events from a single owner.

use zeroize::Zeroize;

pub mod feedback;

/// The ServerInit capability bitmap. Apple's viewer skips the Intel variant
/// (0x23 in byte three), even when the server accepts a virtual display.
pub fn offers_high_performance(bitmap: &[u8]) -> bool {
    bitmap.get(3).is_some_and(|flags| flags & 0x0c == 0x0c)
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum VideoCodec {
    #[default]
    H264,
    Hevc,
}

impl VideoCodec {
    pub fn payload_type(self) -> u8 {
        match self {
            Self::H264 => 123,
            Self::Hevc => 100,
        }
    }

    /// Offer exactly one decoder. Some servers end virtual-display setup if
    /// they receive a list, even when they support both codecs separately.
    pub fn choose(
        available: &[Self],
        requested: Option<Self>,
        prefer_native_hevc: bool,
    ) -> Option<Self> {
        let choice = requested.unwrap_or_else(|| {
            if prefer_native_hevc && available.contains(&Self::Hevc)
                || !available.contains(&Self::H264)
            {
                Self::Hevc
            } else {
                Self::H264
            }
        });
        available.contains(&choice).then_some(choice)
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Ports {
    pub audio: u16,
    pub video: u16,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Video {
    pub ssrc: u32,
    pub width: u16,
    pub height: u16,
    pub stripes: u8,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Answer {
    pub version: u16,
    pub audio_ssrc: u32,
    pub video: Video,
}

pub const KEY_BLOCK_LENGTH: usize = 92;
/// Each block contains first the outgoing and then the incoming 32-byte
/// key and 14-byte salt. Move to the media owner before sending the offer.
/// Never format or retain these bytes in diagnostics.
pub struct StreamKeys {
    pub audio: [u8; KEY_BLOCK_LENGTH],
    pub video: [u8; KEY_BLOCK_LENGTH],
}

impl Drop for StreamKeys {
    fn drop(&mut self) {
        self.audio.zeroize();
        self.video.zeroize();
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Feedback {
    pub reports: bool,
    pub acks: bool,
    pub rate_control: bool,
    pub full_intra: bool,
}

impl Default for Feedback {
    fn default() -> Self {
        Self {
            reports: true,
            acks: true,
            rate_control: true,
            full_intra: true,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct StreamConfig {
    pub generation: u64,
    /// The server's SSRCs and geometry. The two SSRCs below are ours.
    pub answer: Answer,
    pub codec: VideoCodec,
    pub feedback: Feedback,
    pub audio_ssrc: u32,
    pub video_ssrc: u32,
    pub initial: bool,
    pub capture_without_cursor: bool,
    pub capture_on_virtual_display: bool,
    pub alternate_presenter: bool,
}

#[cfg(test)]
mod differential;

mod display;
pub use display::{
    DisplayMode, DisplayRequest, Viewport, VirtualDisplay, fixed_window_display,
    parse_display_request, virtual_display_message, virtual_displays_message,
};
pub use display::{DisplayView, NativeVideoFit};

mod route;
pub use route::{GateAction, VirtualGate};

mod plist;
mod protobuf;

mod negotiation;
pub use negotiation::{
    Endpoint, ntp_from_unix_ms, parse_answer, parse_message1, parse_stream_ports,
};

mod session;
pub use session::{Action, AvcLayout, Config, ControlStats, Failure, HpSession, Input, State};
