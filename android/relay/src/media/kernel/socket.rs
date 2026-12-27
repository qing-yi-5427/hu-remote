use super::{Counts, Stats, Timing, timestamp};
use std::{
    io,
    net::SocketAddr,
    os::fd::AsRawFd,
    sync::atomic::Ordering::Relaxed,
    time::{Duration, Instant, SystemTime},
};
use tokio::{io::Interest, net::UdpSocket};

#[cfg(target_os = "android")]
const TIMESTAMP: libc::c_int = libc::SO_TIMESTAMPNS_NEW;
// libc does not export the NEW option on all Linux targets. Never substitute
// SO_TIMESTAMPNS, whose payload depends on the libc time_t configuration.
#[cfg(target_os = "linux")]
const TIMESTAMP: libc::c_int = if cfg!(any(target_arch = "sparc", target_arch = "sparc64")) {
    0x42
} else {
    64
};

pub(crate) struct Probe<'a> {
    stats: &'a Stats,
    counts: &'a Counts,
    tried: bool,
    timing: Option<Timing>,
    arrival: Option<Duration>,
}

impl<'a> Probe<'a> {
    pub(crate) fn new(stats: &'a Stats, index: usize) -> Self {
        Self {
            stats,
            counts: &stats.channels[index],
            tried: false,
            timing: None,
            arrival: None,
        }
    }

    pub(crate) fn enabled(&self) -> bool {
        self.timing.is_some()
    }

    // Called only after the existing nonempty/peer checks and timing opt-in.
    // Keep recv_from until the kernel has accepted the timestamp option.
    pub(crate) fn observe(&mut self, socket: &UdpSocket, now: Instant) {
        if let Some(timing) = self.timing.as_mut() {
            let wall = SystemTime::now()
                .duration_since(SystemTime::UNIX_EPOCH)
                .ok();
            timing.record(self.counts, now, wall, self.arrival.take());
        } else if !self.tried && self.stats.requested.load(Relaxed) {
            self.tried = true;
            let on: libc::c_int = 1;
            // SAFETY: the socket is borrowed for the call and the option
            // takes a pointer to an initialized int of the supplied size.
            let result = unsafe {
                libc::setsockopt(
                    socket.as_raw_fd(),
                    libc::SOL_SOCKET,
                    TIMESTAMP,
                    (&raw const on).cast(),
                    size_of_val(&on) as libc::socklen_t,
                )
            };
            if result == 0 {
                self.timing = Some(Timing::default());
            } else {
                self.counts.unavailable.fetch_add(1, Relaxed);
            }
        }
    }

    pub(crate) async fn read(
        &mut self,
        socket: &UdpSocket,
        scratch: &mut [u8],
        immediate: bool,
    ) -> io::Result<(usize, SocketAddr)> {
        let read = || recvmsg(socket, scratch);
        let result = if immediate {
            socket.try_io(Interest::READABLE, read)
        } else {
            socket.async_io(Interest::READABLE, read).await
        };
        match result {
            Ok((n, addr, stamp)) => {
                self.arrival = stamp;
                Ok((n, addr))
            }
            // A platform may accept the option but refuse recvmsg. These
            // errors consumed no datagram. Keep all other I/O errors intact.
            Err(e)
                if matches!(
                    e.raw_os_error(),
                    Some(
                        libc::ENOSYS | libc::EOPNOTSUPP | libc::EPERM | libc::EACCES | libc::EINVAL
                    )
                ) =>
            {
                self.timing = None;
                self.counts.unavailable.fetch_add(1, Relaxed);
                if immediate {
                    socket.try_recv_from(scratch)
                } else {
                    socket.recv_from(scratch).await
                }
            }
            Err(e) => Err(e),
        }
    }
}

#[repr(C, align(8))]
struct Control([u8; 96]);

const _: () = assert!(size_of::<libc::cmsghdr>() == size_of::<usize>() + 8);

fn recvmsg(
    socket: &UdpSocket,
    buf: &mut [u8],
) -> io::Result<(usize, SocketAddr, Option<Duration>)> {
    let mut control = Control([0; 96]);
    let mut iov = libc::iovec {
        iov_base: buf.as_mut_ptr().cast(),
        iov_len: buf.len(),
    };
    // SAFETY: msghdr is a C struct of pointers and integer fields. All its
    // data buffers remain live, writable and exclusively borrowed through
    // recvmsg. SockAddr supplies zeroed storage and capacity, and a successful
    // UDP receive initializes the source and its exact length for IPv4 or IPv6.
    let (n, addr, msg) = unsafe {
        let mut msg: libc::msghdr = std::mem::zeroed();
        msg.msg_iov = &mut iov;
        msg.msg_iovlen = 1;
        msg.msg_control = control.0.as_mut_ptr().cast();
        msg.msg_controllen = control.0.len() as _;
        let (n, addr) = socket2::SockAddr::try_init(|addr, len| {
            msg.msg_name = addr.cast();
            msg.msg_namelen = *len;
            let n = libc::recvmsg(socket.as_raw_fd(), &mut msg, libc::MSG_DONTWAIT);
            if n < 0 {
                return Err(io::Error::last_os_error());
            }
            *len = msg.msg_namelen;
            Ok(n as usize)
        })?;
        (n, addr, msg)
    };
    let from = addr.as_socket().ok_or(io::ErrorKind::InvalidData)?;
    let stamp = if msg.msg_flags & libc::MSG_CTRUNC != 0 {
        None
    } else {
        // Linux musl uses socklen_t here, Android uses size_t.
        let used: usize = msg.msg_controllen as _;
        control
            .0
            .get(..used)
            .and_then(|bytes| timestamp(bytes, size_of::<usize>(), libc::SOL_SOCKET, TIMESTAMP))
    };
    Ok((n, from, stamp))
}
