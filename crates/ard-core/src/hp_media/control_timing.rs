//! Read-only Windows TCP handshake telemetry. Sampling is opt-in per
//! connection. It has no dependency on credentials, payloads or addresses.
use std::{
    net::TcpStream,
    os::windows::io::AsRawSocket,
    ptr,
    sync::{Arc, Mutex},
};

use windows_sys::Win32::Networking::WinSock::{SIO_TCP_INFO, TCP_INFO_v0, WSAIoctl};

const LIMIT: usize = 64;

/// One estimate per successful control-socket read during authentication.
/// Several reads can share one estimate. These are not raw packet RTTs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RttSample {
    pub estimate_us: u32,
    pub minimum_us: u32,
}

/// Created for one connection. No peer identifiers or absolute timestamps
/// are stored, and a failed query never affects connection establishment.
#[derive(Clone, Default)]
pub struct ControlTiming(Arc<Mutex<Measurements>>);

#[derive(Default)]
struct Measurements {
    attempts: usize,
    samples: Vec<RttSample>,
}

impl ControlTiming {
    pub(crate) fn observe(&self, socket: &TcpStream) {
        if let Ok(mut data) = self.0.try_lock()
            && data.attempts < LIMIT
        {
            data.attempts += 1;
            if let Some(sample) = read_estimate(socket) {
                data.samples.push(sample);
            }
        }
    }

    pub fn samples(&self) -> Vec<RttSample> {
        self.0.lock().map(|v| v.samples.clone()).unwrap_or_default()
    }
}

fn read_estimate(socket: &TcpStream) -> Option<RttSample> {
    let version = 0u32;
    let mut info = TCP_INFO_v0::default();
    let size = size_of::<TCP_INFO_v0>() as u32;
    let mut bytes = 0;
    // SAFETY: the stream owns the socket throughout the synchronous query.
    // Version zero selects exactly TCP_INFO_v0. All sizes are in bytes and
    // both the input and output buffers live through the call.
    let result = unsafe {
        WSAIoctl(
            socket.as_raw_socket() as usize,
            SIO_TCP_INFO,
            (&raw const version).cast(),
            size_of::<u32>() as u32,
            (&raw mut info).cast(),
            size,
            &mut bytes,
            ptr::null_mut(),
            None,
        )
    };
    (result == 0 && bytes == size).then_some(RttSample {
        estimate_us: info.RttUs,
        minimum_us: info.MinRttUs,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{io::Read, net::TcpListener, time::Duration};

    #[test]
    fn loopback_snapshot_is_bounded_and_does_not_send_data() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let local = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
        let (mut remote, _) = listener.accept().unwrap();
        let handle = ControlTiming::default();
        let reader = handle.clone();
        for _ in 0..LIMIT + 1 {
            reader.observe(&local);
        }
        if read_estimate(&local).is_some() {
            assert_eq!(handle.samples().len(), LIMIT);
        } else {
            // SIO_TCP_INFO is unavailable on older Windows versions.
            assert!(handle.samples().is_empty());
        }
        remote
            .set_read_timeout(Some(Duration::from_secs(1)))
            .unwrap();
        drop(local);
        assert_eq!(remote.read(&mut [0]).unwrap(), 0);
        assert!(ControlTiming::default().samples().is_empty());
    }
}
