//! Compare the final old-stream datagrams with the reader's answer and
//! the media worker's activation. Opt-in, loopback-only, Windows QA builds.
//! No addresses, wire bytes, SSRCs or wall-clock times leave the process.
use std::{io::Write, net::SocketAddr};

pub(crate) fn ticks() -> i64 {
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn QueryPerformanceCounter(count: *mut i64) -> i32;
    }
    let mut value = 0;
    // SAFETY: the counter receives one writable LARGE_INTEGER.
    if unsafe { QueryPerformanceCounter(&mut value) } == 0 {
        0
    } else {
        value
    }
}

fn enabled(peer: SocketAddr) -> bool {
    peer.ip().is_loopback()
        && std::env::var_os("HU_QA_RESIZE_CLOCK").as_deref() == Some(std::ffi::OsStr::new("1"))
        && std::env::var_os("HU_QA_PRIVATE_DESKTOP").is_some()
}

pub(crate) fn received(peer: SocketAddr, generation: u64, read: i64, dispatch: i64) {
    if enabled(peer) {
        let _ = writeln!(
            std::io::stderr().lock(),
            "HU:RESIZE_READ {generation} {read} {dispatch}"
        );
    }
}

#[derive(Default)]
struct Channel {
    count: u64,
    start: i64,
    end: i64,
}

#[derive(Default)]
pub(super) struct FeedbackClock {
    generation: u64,
    channels: [Channel; 2],
}

impl FeedbackClock {
    pub(super) fn for_peer(peer: SocketAddr) -> Option<Self> {
        enabled(peer).then(Self::default)
    }

    pub(super) fn sent(&mut self, channel: usize, start: i64) {
        let end = ticks();
        let state = &mut self.channels[channel];
        state.count += 1;
        state.start = start;
        state.end = end;
    }

    pub(super) fn activated(&mut self, next: u64) {
        // Outgoing packets and the active stream are owned by this one
        // worker. Only the final successful send per channel is required.
        // Emit once per change, never on the packet path.
        let activated = ticks();
        let previous = std::mem::replace(&mut self.generation, next);
        let [audio, video] = std::mem::take(&mut self.channels);
        let _ = writeln!(
            std::io::stderr().lock(),
            "HU:RESIZE_SWAP {previous} {next} {activated} {} {} {} {} {} {}",
            audio.count,
            audio.start,
            audio.end,
            video.count,
            video.start,
            video.end
        );
    }
}
