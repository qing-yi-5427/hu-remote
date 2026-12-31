//! Native ARD high-performance media transport and decoder hand-off.
//! Both clients use one implementation of the authenticated packet format.

mod audio;
#[cfg(test)]
mod benchmark;
mod capture;
mod color;
#[cfg(windows)]
mod control_timing;
#[cfg(test)]
mod differential;
#[cfg(feature = "feedback-clock")]
#[doc(hidden)]
pub mod feedback_clock;
mod feedback_gate;
mod nal;
mod rtp;
pub mod srtp;
mod stream;
#[cfg(any(test, feature = "qa"))]
mod stripe_clocks;
mod timing;
mod transport;
mod video;
mod worker;

pub use crate::hp_control::{StreamConfig, VideoCodec};
#[cfg(any(test, feature = "qa"))]
pub use audio::trim::ClockTrim;
pub use audio::{
    AUDIO_CHANNELS, AUDIO_RATE, AUDIO_SAMPLES, AUDIO_SPECIFIC_CONFIG, AudioArrival, AudioFrame,
    AudioStats, MAX_CONCEALED_FRAMES, PcmRing, PlaybackStats,
};
pub use capture::{Capture, CaptureError, CaptureQueue, CaptureStats};
pub use color::{AvcColor, AvcGeometry, AvcMetadata, VideoColor};
#[cfg(windows)]
pub use control_timing::{ControlTiming, RttSample};
pub(crate) use feedback_gate::{AnswerPending, FeedbackGate};
pub use stream::{MediaEvent, MediaStats};
#[cfg(feature = "qa")]
pub use stripe_clocks::{EstimateStats, StripeClockStats, StripePair};
pub use timing::{AvSync, MediaStamp};
pub use transport::MediaSession;
pub use video::{AssemblyGate, AssemblyStats, VideoPicture};
pub use worker::MediaWorker;
#[cfg(test)]
mod capture_tests;
#[cfg(test)]
mod transport_tests;
