mod auth;
mod frame;
mod protocol;
mod session;
#[cfg(test)]
mod tests;
mod wire;

pub use frame::{Cursor, Frame, Rect};
pub use session::{
    ConnectCancellation, RecvError, Session, SessionControl, connect, connect_to_display,
    connect_with_cancel, connect_with_dialer_by_peer, connect_with_quality,
    connect_with_quality_by_peer,
};

use std::fmt;
use std::io;

pub struct ConnectionOptions {
    pub host: String,
    pub port: u16,
    pub auth: Authentication,
    /// SHA-256 of the RSA1 login key this Mac presented last time. A mismatch
    /// aborts the handshake, because the account/password is encrypted with a
    /// key the server supplies. `None` trusts and reports the key instead.
    pub pinned_server_key: Option<[u8; 32]>,
}

pub enum Authentication {
    MacAccount { username: String, password: String },
    VncPassword(String),
}

impl Drop for Authentication {
    fn drop(&mut self) {
        use zeroize::Zeroize;
        match self {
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
    FrameReady,
    Clipboard(String),
    ClipboardChanged,
    ClipboardUnavailable,
    Cursor(Cursor),
    SystemCursor(u8),
    Bell,
    Disconnected(String),
}

#[derive(Debug)]
pub enum Error {
    Input(&'static str),
    Address(io::Error),
    Authentication(&'static str),
    Protocol(&'static str),
    Io(io::Error),
    ServerKey(&'static str),
    Cancelled,
    Closed,
    QueueFull,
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
            Self::Input(message)
            | Self::Authentication(message)
            | Self::Protocol(message)
            | Self::ServerKey(message) => formatter.write_str(message),
            Self::Address(error) => write!(formatter, "无法连接到 Mac（{error}）。"),
            Self::Io(error) if error.kind() == io::ErrorKind::TimedOut => {
                formatter.write_str("等待 Mac 屏幕共享超时。")
            }
            Self::Io(error) if error.kind() == io::ErrorKind::UnexpectedEof => {
                formatter.write_str("Mac 已断开连接。")
            }
            Self::Io(error) => write!(formatter, "{error}"),
            Self::Cancelled => formatter.write_str("已取消连接。"),
            Self::Closed => formatter.write_str("屏幕共享已断开。"),
            Self::QueueFull => formatter.write_str("Mac 未及时接收操作，屏幕共享已断开。"),
        }
    }
}

impl std::error::Error for Error {}
