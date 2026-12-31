use std::io;
use std::net::{IpAddr, SocketAddr, TcpStream};
use std::time::{Duration, Instant};

pub fn is_local_name(host: &str) -> bool {
    let host = host.strip_suffix('.').unwrap_or(host);
    host.len() <= 253
        && !host
            .chars()
            .any(|c| c.is_control() || c.is_whitespace() || "/\\:@[]".contains(c))
        && host.rsplit_once('.').is_some_and(|(name, suffix)| {
            suffix.eq_ignore_ascii_case("local") && name.split('.').all(|label| !label.is_empty())
        })
}

/// Open a TCP connection to one exact `.local` name. Try fresh multicast
/// answers before falling back to the Windows resolver and its hosts file.
/// No candidate receives protocol data until a TCP connection is selected.
pub fn connect_local(
    host: &str,
    port: u16,
    discovered: Option<IpAddr>,
    deadline: Instant,
    cancelled: impl Fn() -> bool,
) -> io::Result<TcpStream> {
    if !is_local_name(host) || port == 0 {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    let name = host.strip_suffix('.').unwrap_or(host);
    connect_local_with(
        deadline,
        &cancelled,
        |deadline, cancelled| {
            super::discovery::lookup_host(name, deadline, cancelled)
                .into_iter()
                .map(|ip| SocketAddr::new(ip, port))
                .collect()
        },
        |deadline, cancelled| ard_resolve::resolve(host, port, deadline, cancelled),
        discovered.map(|ip| SocketAddr::new(ip, port)),
        |addresses, end| ard_resolve::connect(addresses, end, Duration::from_secs(2), &cancelled),
    )
}

fn connect_local_with<T, C: Fn() -> bool>(
    deadline: Instant,
    cancelled: C,
    multicast: impl FnOnce(Instant, &C) -> Vec<SocketAddr>,
    mut system: impl FnMut(Instant, &C) -> io::Result<Vec<SocketAddr>>,
    discovered: Option<SocketAddr>,
    mut dial: impl FnMut(&mut dyn Iterator<Item = SocketAddr>, Instant) -> io::Result<T>,
) -> io::Result<T> {
    let check = || -> io::Result<()> {
        if cancelled() {
            Err(io::ErrorKind::Interrupted.into())
        } else if Instant::now() >= deadline {
            Err(io::ErrorKind::TimedOut.into())
        } else {
            Ok(())
        }
    };
    check()?;
    let mut last = io::Error::from(io::ErrorKind::NotFound);
    let mut tried = Vec::new();
    let fresh = multicast(deadline, &cancelled);
    let multicast_end = deadline.min(Instant::now() + Duration::from_secs(5));
    for (source, end) in [
        (Some(fresh), multicast_end),
        (None, deadline),
        (Some(discovered.into_iter().collect()), deadline),
    ] {
        check()?;
        let mut addresses = match source {
            Some(addrs) => addrs,
            None => match system(end, &cancelled) {
                Ok(addrs) => addrs,
                Err(error) => {
                    last = error;
                    continue;
                }
            },
        };
        check()?;
        // Keep the existing IPv4 preference. Race only addresses from the
        // current source. The next source can still try an unstarted target.
        addresses.sort_by_key(SocketAddr::is_ipv6);
        addresses
            .retain(|a| !tried.contains(a) && !a.ip().is_unspecified() && !a.ip().is_multicast());
        if addresses.is_empty() || Instant::now() >= end {
            continue;
        }
        let mut targets = ard_resolve::candidates(&addresses)
            .into_iter()
            .take(8)
            .inspect(|a| tried.push(*a));
        match dial(&mut targets, end) {
            Ok(socket) => {
                check()?;
                return Ok(socket);
            }
            Err(error) => last = error,
        }
    }
    check()?;
    Err(last)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn address(value: &str) -> SocketAddr {
        value.parse().unwrap()
    }

    #[test]
    fn only_exact_local_hostnames_use_multicast() {
        for host in ["Mac-mini.local", "Mac-mini.LOCAL.", "second.lab.local"] {
            assert!(is_local_name(host));
        }
        for host in [
            "local",
            ".local",
            "mac..local",
            "mac.local.example",
            "mac.local..",
            "domain.local:5900",
            "1.2.3.4",
        ] {
            assert!(!is_local_name(host));
        }
    }

    #[test]
    fn fresh_multicast_is_used_before_system_proxy_or_prior_scan_address() {
        let mac = address("192.0.2.16:5905");
        let old = address("192.0.2.18:5905");
        let found = connect_local_with(
            Instant::now() + Duration::from_secs(1),
            || false,
            |_, _| vec![address("[2001:db8::16]:5905"), mac],
            |_, _| panic!("a system/proxy answer cannot preempt a working multicast address"),
            Some(old),
            |targets, _| Ok(targets.next().unwrap()),
        )
        .unwrap();
        assert_eq!(found, mac);
    }

    #[test]
    fn reboot_re_resolves_instead_of_persisting_a_previously_successful_address() {
        let old = address("192.0.2.15:5905");
        let new = address("192.0.2.16:5905");
        for current in [old, new] {
            let found = connect_local_with(
                Instant::now() + Duration::from_secs(1),
                || false,
                |_, _| vec![current],
                |_, _| Ok(vec![old]),
                Some(old),
                |targets, _| Ok(targets.next().unwrap()),
            )
            .unwrap();
            assert_eq!(found, current);
        }
    }

    #[test]
    fn tries_system_and_last_scan_hint_after_failed_multicast_without_repeating_addresses() {
        let stale = address("192.0.2.15:5905");
        let system = address("[2001:db8::16]:5905");
        let scan = address("192.0.2.16:5905");
        for system_works in [true, false] {
            let mut tried = Vec::new();
            let chosen = connect_local_with(
                Instant::now() + Duration::from_secs(1),
                || false,
                |_, _| vec![stale],
                |_, _| {
                    if system_works {
                        Ok(vec![stale, system])
                    } else {
                        Err(io::ErrorKind::NotFound.into())
                    }
                },
                Some(scan),
                |targets, _| {
                    let target = targets.next().unwrap();
                    tried.push(target);
                    if target == stale {
                        Err(io::ErrorKind::ConnectionRefused.into())
                    } else {
                        Ok(target)
                    }
                },
            )
            .unwrap();
            let expected = if system_works { system } else { scan };
            assert_eq!(chosen, expected);
            assert_eq!(tried, [stale, expected]);
        }
    }

    #[test]
    fn stops_before_resolution_when_cancelled() {
        let result = connect_local_with::<SocketAddr, _>(
            Instant::now() + Duration::from_secs(1),
            || true,
            |_, _| panic!("cancelled multicast"),
            |_, _| panic!("cancelled system lookup"),
            None,
            |_, _| panic!("cancelled TCP attempt"),
        );
        assert_eq!(result.unwrap_err().kind(), io::ErrorKind::Interrupted);
    }

    #[test]
    fn cancellation_after_system_resolution_prevents_dialing_the_result() {
        use std::cell::Cell;

        let cancelled = Cell::new(false);
        let deadline = Instant::now() + Duration::from_secs(1);
        let result = connect_local_with::<SocketAddr, _>(
            deadline,
            || cancelled.get(),
            |_, _| vec![],
            |resolver_deadline, is_cancelled| {
                assert_eq!(resolver_deadline, deadline);
                assert!(!is_cancelled());
                cancelled.set(true);
                Ok(vec![address("192.0.2.16:5905")])
            },
            Some(address("192.0.2.18:5905")),
            |_, _| panic!("cancelled TCP attempt"),
        );
        assert_eq!(result.unwrap_err().kind(), io::ErrorKind::Interrupted);
    }
}
