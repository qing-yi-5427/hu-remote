mod advanced;
mod auth;
pub use advanced::{AdvancedOptions, DisplayChoice, DisplayChooser, DisplayOffer, StudioEvent};
mod display;
mod gestures;
pub use display::{MonitorChoice, MonitorSide, RemoteDisplay};
mod events;
mod exchange;
pub use exchange::{DownloadReceipt, DownloadToken, PreparedClipboardImage};
mod frame;
mod legacy_pixels;
mod metadata;
pub use metadata::{InputSource, RemoteInfo};
pub mod hp_control;
pub mod hp_cursor;
pub mod hp_media;
pub mod identity;
mod protocol;
pub mod reconnect;
mod session;
#[cfg(test)]
mod tests;
mod video;
pub use video::{MediaDelivery, STABLE_PLAYBACK, VideoOptions, VideoOutcome, VideoRecovery};
mod wire;

pub use events::{EventReceiver, RecvError};
pub use frame::{Cursor, Frame, Rect};
pub use session::{
    ConnectCancellation, ExchangePermit, Session, SessionControl, TypingPermit, connect,
    connect_advanced, connect_advanced_direct, connect_to_display, connect_with_cancel,
    connect_with_dialer_by_peer, connect_with_quality, connect_with_quality_by_peer,
};

use std::fmt;
use std::io;

pub struct ConnectionOptions {
    pub host: String,
    pub port: u16,
    pub auth: Authentication,
    pub identity: Option<identity::HostIdentity>,
}

pub enum Authentication {
    MacAccount { username: String, password: String },
    Consent { name: String, observe: bool },
    VncPassword(String),
}

impl Drop for Authentication {
    fn drop(&mut self) {
        use zeroize::Zeroize;
        match self {
            Self::Consent { .. } => (),
            Self::MacAccount { password, .. } | Self::VncPassword(password) => password.zeroize(),
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum DisplayMode {
    #[default]
    Shared,
    Virtual,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum FrameQuality {
    #[default]
    FullColor,
    ReducedColor,
    Adaptive,
    Gray16,
    Halftone,
}

impl FrameQuality {
    /// Stable names from the original desktop presets. An automatic choice
    /// belongs to the connection policy and has no encoding of its own.
    pub const PRESETS: [Self; 5] = [
        Self::FullColor,
        Self::Adaptive,
        Self::ReducedColor,
        Self::Gray16,
        Self::Halftone,
    ];

    pub const fn code(self) -> &'static str {
        match self {
            Self::FullColor => "millions",
            Self::ReducedColor => "thousands",
            Self::Adaptive => "adaptive",
            Self::Gray16 => "gray",
            Self::Halftone => "halftone",
        }
    }

    pub fn from_code(value: &str) -> Option<Self> {
        Self::PRESETS.into_iter().find(|q| q.code() == value)
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SessionStats {
    pub received_bytes: u64,
    pub decoded_updates: u64,
    pub coalesced_frames: u64,
    pub snapshot_micros: u64,
    pub framebuffer: FrameDecodeStats,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct FrameDecodeStats {
    pub raw_rectangles: u64,
    pub zlib_rectangles: u64,
    pub zrle_rectangles: u64,
    pub reduced_color_rectangles: u64,
    pub other_rectangles: u64,
    pub pixels: u64,
    pub compressed_bytes: u64,
    pub decode_micros: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DesktopInfo {
    pub name: String,
    pub width: u16,
    pub height: u16,
}

pub enum Event {
    Studio(StudioEvent),
    FrameReady,
    Clipboard(String),
    ClipboardChanged,
    /// Apple requests completion of a previous local publication. This
    /// never grants permission to read or share new clipboard contents.
    ClipboardDataNeeded,
    ClipboardUnavailable,
    ClipboardTooLarge,
    Cursor(Cursor),
    SystemCursor(u8),
    Bell,
    /// Authenticated, but no complete standard framebuffer after a refresh.
    FirstPictureTimeout,
    RemoteEnded,
    Disconnected(String),
}

#[derive(Debug)]
pub enum Error {
    Input(&'static str),
    Address(io::Error),
    Authentication(&'static str),
    Protocol(&'static str),
    RemoteEnded,
    Io(io::Error),
    Cancelled,
    Closed,
    QueueFull,
    EventQueueFull,
}

impl Error {
    pub fn allows_address_fallback(&self) -> bool {
        matches!(self, Self::Address(_))
    }
}

impl From<io::Error> for Error {
    fn from(error: io::Error) -> Self {
        Self::Io(error)
    }
}

impl fmt::Display for Error {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Input(message) | Self::Authentication(message) | Self::Protocol(message) => {
                formatter.write_str(message)
            }
            Self::Address(error) => write!(formatter, "无法连接到 Mac（{error}）。"),
            Self::Io(error) if error.kind() == io::ErrorKind::TimedOut => {
                formatter.write_str("等待 Mac 屏幕共享超时。")
            }
            Self::Io(error) if error.kind() == io::ErrorKind::UnexpectedEof => {
                formatter.write_str("Mac 已断开连接。")
            }
            Self::Io(error) => write!(formatter, "{error}"),
            Self::RemoteEnded => formatter.write_str("Mac 上的用户结束了屏幕共享。"),
            Self::Cancelled => formatter.write_str("已取消连接。"),
            Self::Closed => formatter.write_str("屏幕共享已断开。"),
            Self::QueueFull => formatter.write_str("Mac 未及时接收操作，屏幕共享已断开。"),
            Self::EventQueueFull => {
                formatter.write_str("未及时处理 Mac 的剪贴板更新，屏幕共享已断开。")
            }
        }
    }
}

impl std::error::Error for Error {}
