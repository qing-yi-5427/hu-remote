mod connect;
pub use connect::{candidates, connect};

use std::io;
use std::net::{IpAddr, SocketAddr, ToSocketAddrs};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

const LOOKUP_TIMEOUT: Duration = Duration::from_secs(5);
const POLL_INTERVAL: Duration = Duration::from_millis(25);
const CONCURRENT_LOOKUPS: usize = 2;
static ACTIVE: AtomicUsize = AtomicUsize::new(0);

/// Resolve an address using the system resolver, within the connection's budget.
/// Blocking operating-system calls may finish after cancellation. The permit
/// stays with the worker until that call returns, bounding those calls too.
pub fn resolve(
    host: &str,
    port: u16,
    deadline: Instant,
    cancelled: impl Fn() -> bool,
) -> io::Result<Vec<SocketAddr>> {
    let deadline = deadline.min(Instant::now() + LOOKUP_TIMEOUT);
    remaining(deadline, &cancelled)?;
    if let Ok(ip) = host.parse::<IpAddr>() {
        return Ok(vec![SocketAddr::new(ip, port)]);
    }
    let host = host.to_owned();
    run(&ACTIVE, deadline, cancelled, move || {
        (host.as_str(), port)
            .to_socket_addrs()
            .map(|addresses| addresses.take(32).collect())
    })
}

fn remaining(deadline: Instant, cancelled: &impl Fn() -> bool) -> io::Result<Duration> {
    if cancelled() {
        return Err(io::ErrorKind::Interrupted.into());
    }
    let time = deadline.saturating_duration_since(Instant::now());
    if time.is_zero() {
        return Err(io::ErrorKind::TimedOut.into());
    }
    Ok(time.min(POLL_INTERVAL))
}

struct Permit(&'static AtomicUsize);

impl Drop for Permit {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::Relaxed);
    }
}

fn run<T: Send + 'static>(
    active: &'static AtomicUsize,
    deadline: Instant,
    cancelled: impl Fn() -> bool,
    work: impl FnOnce() -> io::Result<T> + Send + 'static,
) -> io::Result<T> {
    let permit = loop {
        let time = remaining(deadline, &cancelled)?;
        let used = active.load(Ordering::Relaxed);
        if used < CONCURRENT_LOOKUPS
            && active
                .compare_exchange(used, used + 1, Ordering::Relaxed, Ordering::Relaxed)
                .is_ok()
        {
            break Permit(active);
        }
        thread::sleep(time);
    };
    remaining(deadline, &cancelled)?;
    let (sender, receiver) = mpsc::sync_channel(1);
    thread::Builder::new()
        .name("ard address lookup".into())
        .spawn(move || {
            let result = work();
            drop(permit);
            let _ = sender.send(result);
        })?;
    loop {
        match receiver.recv_timeout(remaining(deadline, &cancelled)?) {
            Ok(result) => {
                remaining(deadline, &cancelled)?;
                return result;
            }
            Err(mpsc::RecvTimeoutError::Timeout) => (),
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                return Err(io::Error::other("address lookup worker exited"));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicBool;

    #[test]
    fn timed_out_and_cancelled_workers_keep_the_same_concurrency_bound() {
        static WORKERS: AtomicUsize = AtomicUsize::new(0);
        let deadline = || Instant::now() + Duration::from_secs(2);
        let cancel = AtomicBool::new(false);
        let (release_a, hold_a) = mpsc::channel();
        let (release_b, hold_b) = mpsc::channel();
        let (started_a, wait_a) = mpsc::channel();
        let (started_b, wait_b) = mpsc::channel();
        thread::scope(|scope| {
            let first = scope.spawn(|| {
                run(
                    &WORKERS,
                    deadline(),
                    || cancel.load(Ordering::Relaxed),
                    move || {
                        started_a.send(()).unwrap();
                        let _ = hold_a.recv();
                        Ok(())
                    },
                )
            });
            wait_a.recv_timeout(Duration::from_secs(1)).unwrap();
            cancel.store(true, Ordering::Relaxed);
            assert_eq!(
                first.join().unwrap().unwrap_err().kind(),
                io::ErrorKind::Interrupted
            );
            let lookup_end = Instant::now() + Duration::from_millis(500);
            assert_eq!(
                run(
                    &WORKERS,
                    lookup_end,
                    || false,
                    move || {
                        started_b.send(()).unwrap();
                        let _ = hold_b.recv();
                        Ok(())
                    }
                )
                .unwrap_err()
                .kind(),
                io::ErrorKind::TimedOut
            );
            wait_b.recv_timeout(Duration::from_secs(1)).unwrap();
            assert_eq!(WORKERS.load(Ordering::Relaxed), CONCURRENT_LOOKUPS);
            assert_eq!(
                run::<()>(
                    &WORKERS,
                    Instant::now() + POLL_INTERVAL,
                    || false,
                    || panic!("no free resolver slot")
                )
                .unwrap_err()
                .kind(),
                io::ErrorKind::TimedOut
            );
            release_a.send(()).unwrap();
            release_b.send(()).unwrap();
            assert_eq!(run(&WORKERS, deadline(), || false, || Ok(42)).unwrap(), 42);
        });
    }

    #[test]
    fn numeric_addresses_keep_the_port_and_observe_cancellation() {
        let deadline = Instant::now() + Duration::from_secs(1);
        assert_eq!(
            resolve("::1", 5905, deadline, || false).unwrap(),
            ["[::1]:5905".parse().unwrap()]
        );
        assert_eq!(
            resolve("127.0.0.1", 5905, deadline, || true)
                .unwrap_err()
                .kind(),
            io::ErrorKind::Interrupted
        );
    }
}
