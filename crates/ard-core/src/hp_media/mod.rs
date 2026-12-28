//! Native ARD high-performance media transport and decoder hand-off.
//! Both clients use one implementation of the authenticated packet format.

mod audio;
#[cfg(test)]
mod differential;
mod nal;
mod rtp;
pub mod srtp;
mod timing;
mod video;

pub use crate::hp_control::{StreamConfig, VideoCodec};
pub use audio::{
    AUDIO_CHANNELS, AUDIO_RATE, AUDIO_SAMPLES, AUDIO_SPECIFIC_CONFIG, AudioFrame, AudioStats,
    MAX_CONCEALED_FRAMES, PcmRing, PlaybackStats,
};
pub use timing::{AvSync, MediaStamp};
pub use video::{AssemblyGate, AssemblyStats, VideoPicture};
