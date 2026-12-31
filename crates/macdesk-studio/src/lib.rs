#[cfg(feature = "legacy")]
mod avc;
pub mod avc_native;
#[cfg(feature = "legacy")]
mod bridge;
#[cfg(feature = "legacy")]
mod clipboard;
pub mod codec_library;
mod hevc;
#[cfg(feature = "legacy")]
mod hevc_shared;
mod image_clipboard;
pub mod keep_awake;
#[cfg(feature = "legacy")]
mod locale;
#[cfg(feature = "legacy")]
mod picture_buffer;
#[cfg(feature = "legacy")]
mod settings;
#[cfg(feature = "legacy")]
mod srtp;
#[cfg(feature = "legacy")]
mod window_size;
#[cfg(feature = "legacy")]
include!("legacy.rs");

pub use image_clipboard::{Images, image_sequence};

pub use hevc::native as native_video;
pub mod playback;
