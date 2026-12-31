//! TCP selection for addresses of a *single* host. Never race a saved
//! alternate endpoint, tunnel or prior discovery hint against a fresh answer.

use mio::{Events, Interest, Poll, Token, net::TcpStream};
use std::{
    io,
    net::{self, SocketAddr},
    time::{Duration, Instant},
};

use super::remaining;

// RFC 8305 connection attempt delay. A refusal need not wait for this timer.
const STAGGER: Duration = Duration::from_millis(250);

/// Preserve DNS and discovery priorities, while letting a second address
/// family fit even a short per-host attempt budget.
pub fn candidates(addresses: &[SocketAddr]) -> Vec<SocketAddr> {
    let mut order = Vec::with_capacity(addresses.len());
    for &addr in addresses {
        if !order.contains(&addr) {
            order.push(addr);
        }
    }
    // Keep the caller's first choice and the order within each family.
    if let Some(first) = order.first()
        && let Some(next) = order.iter().position(|a| a.is_ipv6() != first.is_ipv6())
    {
        order[1..=next].rotate_right(1);
    }
    order
}

struct Attempt {
    stream: TcpStream,
    token: Token,
    expires: Instant,
}

fn connected(stream: &TcpStream) -> io::Result<bool> {
    if let Some(error) = stream.take_error()? {
        return Err(error);
    }
    // Readiness alone can be spurious, particularly on a failed connect.
    match stream.peer_addr() {
        Ok(_) => Ok(true),
        Err(e)
            if matches!(
                e.kind(),
                io::ErrorKind::NotConnected | io::ErrorKind::WouldBlock
            ) =>
        {
            Ok(false)
        }
        Err(e) => Err(e),
    }
}

/// Return one blocking stream. Both pending sockets are owned by this call,
/// including during cancellation. No protocol bytes are sent here.
pub fn connect(
    addresses: impl IntoIterator<Item = SocketAddr>,
    deadline: Instant,
    per_address: Duration,
    cancelled: impl Fn() -> bool,
) -> io::Result<net::TcpStream> {
    remaining(deadline, &cancelled)?;
    let mut targets = addresses.into_iter().enumerate().fuse();
    let mut active: Vec<Attempt> = Vec::with_capacity(2);
    let mut poll = Poll::new()?;
    let mut events = Events::with_capacity(2);
    let mut next = Instant::now();
    let mut last = io::Error::new(io::ErrorKind::NotFound, "找不到 Mac 地址");
    loop {
        remaining(deadline, &cancelled)?;
        let now = Instant::now();
        // Starts are ordered and use the same per-address budget.
        while active.first().is_some_and(|a| a.expires <= now) {
            active.remove(0);
            last = io::ErrorKind::TimedOut.into();
        }
        if active.len() < 2
            && (active.is_empty() || now >= next)
            && let Some((index, addr)) = targets.next()
        {
            let mut stream = match TcpStream::connect(addr) {
                Ok(stream) => stream,
                Err(error) => {
                    last = error;
                    continue;
                }
            };
            let token = Token(index);
            poll.registry()
                .register(&mut stream, token, Interest::WRITABLE)?;
            active.push(Attempt {
                stream,
                token,
                expires: now + per_address.min(deadline.saturating_duration_since(now)),
            });
            next = now + STAGGER;
        }
        let Some(first) = active.first() else {
            return Err(last);
        };
        let mut until = first.expires;
        if active.len() < 2 && next > now {
            until = until.min(next);
        }
        let timeout = until
            .saturating_duration_since(Instant::now())
            .min(super::POLL_INTERVAL);
        match poll.poll(&mut events, Some(timeout)) {
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            result => result?,
        }
        for event in &events {
            let Some(index) = active.iter().position(|a| a.token == event.token()) else {
                continue;
            };
            match connected(&active[index].stream) {
                Ok(false) => continue,
                Err(error) => {
                    last = error;
                    active.remove(index);
                }
                Ok(true) => {
                    let attempt = active.remove(index);
                    if attempt.expires <= Instant::now() {
                        last = io::ErrorKind::TimedOut.into();
                        continue;
                    }
                    remaining(deadline, &cancelled)?;
                    let mut stream = attempt.stream;
                    poll.registry().deregister(&mut stream)?;
                    let stream = net::TcpStream::from(stream);
                    stream.set_nonblocking(false)?;
                    return Ok(stream);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keeps_the_first_choice_and_scope_and_brings_forward_the_other_family() {
        let a: SocketAddr = "127.0.0.1:5900".parse().unwrap();
        let b = "127.0.0.2:5900".parse().unwrap();
        let c = "[fe80::1%2]:5900".parse().unwrap();
        let d = "[fe80::1%3]:5900".parse().unwrap();
        assert_eq!(candidates(&[a, b, b, c, d, a]), [a, c, b, d]);
        assert_eq!(candidates(&[d, c, c, a, b]), [d, a, c, b]);
    }

    #[test]
    fn hands_off_only_the_selected_stream_and_observes_cancellation() {
        use std::io::{Read, Write};
        let first = net::TcpListener::bind("127.0.0.1:0").unwrap();
        let spare = net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addresses = [first.local_addr().unwrap(), spare.local_addr().unwrap()];
        let timeout = Duration::from_secs(2);
        let dial = |cancelled| connect(addresses, Instant::now() + timeout, timeout, || cancelled);
        assert_eq!(dial(true).unwrap_err().kind(), io::ErrorKind::Interrupted);
        let mut winner = dial(false).unwrap();
        spare.set_nonblocking(true).unwrap();
        assert_eq!(
            spare.accept().unwrap_err().kind(),
            io::ErrorKind::WouldBlock
        );
        let (mut server, remote) = first.accept().unwrap();
        assert_eq!(winner.local_addr().unwrap(), remote);
        server.write_all(b"RFB").unwrap();
        let mut bytes = [0; 3];
        winner.set_read_timeout(Some(timeout)).unwrap();
        winner.read_exact(&mut bytes).unwrap();
        assert_eq!(&bytes, b"RFB");
    }
}
