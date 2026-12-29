use ard_core::identity::HostIdentity;
use serde::Deserialize;
#[cfg(not(feature = "legacy"))]
use std::net::TcpStream;
#[cfg(feature = "legacy")]
use std::sync::atomic::AtomicBool;
use std::{
    io,
    net::{IpAddr, Ipv6Addr, SocketAddr, SocketAddrV6},
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicU8, Ordering},
    },
    time::{Duration, Instant},
};
#[cfg(feature = "legacy")]
use tokio::{net::TcpStream, time::timeout};

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct Config {
    identity_dir: PathBuf,
    host: String,
    port: u16,
    fallback_host: Option<String>,
    fallback_port: Option<u16>,
    resolved_host: Option<String>,
    ssh_port: Option<u16>,
    #[serde(default)]
    allow_ssh_fallback: bool,
}

pub(crate) struct Target {
    pub identity: Option<HostIdentity>,
    primary: (String, u16),
    discovered: Option<SocketAddr>,
    fallback: Option<(String, u16)>,
    pub ssh_fallback: Arc<SshFallback>,
}

/// One gate per relay lifetime. The wire semaphore serializes direct dials,
/// but the UI can claim a failure while the WebView schedules another dial.
/// Claim and retry must be mutually exclusive, even on different threads.
pub(crate) struct SshFallback(AtomicU8);

impl SshFallback {
    const DISABLED: u8 = 0;
    const PENDING: u8 = 1;
    const FAILED: u8 = 2;
    const CLAIMED: u8 = 3;

    fn new(allowed: bool) -> Arc<Self> {
        Arc::new(Self(AtomicU8::new(if allowed {
            Self::PENDING
        } else {
            Self::DISABLED
        })))
    }

    fn begin(&self) -> io::Result<()> {
        if self.0.compare_exchange(
            Self::FAILED,
            Self::PENDING,
            Ordering::AcqRel,
            Ordering::Acquire,
        ) == Err(Self::CLAIMED)
        {
            return Err(io::ErrorKind::Interrupted.into());
        }
        Ok(())
    }

    fn tcp_failed(&self) {
        let _ = self.0.compare_exchange(
            Self::PENDING,
            Self::FAILED,
            Ordering::Release,
            Ordering::Relaxed,
        );
    }

    fn connected(&self) {
        // Sticky after *any* TCP success, including a peer which immediately
        // closes before a banner or fails identity/account verification.
        self.0.store(Self::DISABLED, Ordering::Release);
    }

    pub fn claim(&self) -> bool {
        self.0
            .compare_exchange(
                Self::FAILED,
                Self::CLAIMED,
                Ordering::AcqRel,
                Ordering::Acquire,
            )
            .is_ok()
    }
}

#[derive(Clone, Copy)]
pub(crate) struct Peer {
    pub remote: SocketAddr,
    #[cfg(feature = "legacy")]
    pub local: SocketAddr,
    pub fallback: bool,
    pub ssh: bool,
}

impl Peer {
    pub fn reduced_color(self) -> bool {
        // A configured backup is the user's external route even when it
        // resolves to a private VPN address. Discovered LAN IPs stay primary.
        self.ssh
            || self.fallback
            || match self.remote.ip().to_canonical() {
                IpAddr::V4(ip) => !(ip.is_private() || ip.is_loopback() || ip.is_link_local()),
                IpAddr::V6(ip) => {
                    !(ip.is_unique_local() || ip.is_loopback() || ip.is_unicast_link_local())
                }
            }
    }
}

fn invalid() -> io::Error {
    io::ErrorKind::InvalidInput.into()
}

fn unbracket(host: &str) -> &str {
    host.strip_prefix('[')
        .and_then(|s| s.strip_suffix(']'))
        .unwrap_or(host)
}

pub(crate) fn valid_host(host: &str) -> bool {
    if host.is_empty() || host.len() > 255 || host.chars().any(char::is_control) {
        return false;
    }
    let name = unbracket(host);
    if name.is_empty()
        || name.chars().any(char::is_whitespace)
        || name.contains(['/', '\\', '@', '?', '#', '[', ']'])
    {
        return false;
    }
    if name.contains(':') || name.len() != host.len() || name.contains('%') {
        return name.contains(':') && literal(name, 1).is_ok_and(|addr| addr.is_some());
    }
    true
}

// Numeric scope ids work everywhere; Android's NSD may instead provide a
// link-local address with an interface name, e.g. fe80::1%wlan0.
fn scope_id(zone: &str) -> io::Result<u32> {
    if let Ok(n) = zone.parse::<u32>() {
        return (n != 0).then_some(n).ok_or_else(invalid);
    }
    #[cfg(target_os = "android")]
    {
        let name = std::ffi::CString::new(zone).map_err(|_| invalid())?;
        // SAFETY: name owns an immutable, nul-terminated string for the call.
        let id = unsafe { libc::if_nametoindex(name.as_ptr()) };
        if id != 0 {
            return Ok(id);
        }
    }
    Err(invalid())
}

fn literal(name: &str, port: u16) -> io::Result<Option<SocketAddr>> {
    if let Some((ip, zone)) = name.split_once('%') {
        let ip = ip.parse::<Ipv6Addr>().map_err(|_| invalid())?;
        return Ok(Some(SocketAddrV6::new(ip, port, 0, scope_id(zone)?).into()));
    }
    Ok(name
        .parse::<IpAddr>()
        .ok()
        .map(|ip| SocketAddr::new(ip.to_canonical(), port)))
}

impl TryFrom<Config> for Target {
    type Error = io::Error;

    fn try_from(c: Config) -> io::Result<Self> {
        if !c.identity_dir.is_absolute() || !valid_host(&c.host) || c.port == 0 {
            return Err(invalid());
        }
        if let Some(port) = c.ssh_port {
            if port == 0 {
                return Err(invalid());
            }
            return Ok(Self {
                identity: None,
                primary: ("127.0.0.1".to_owned(), port),
                discovered: None,
                fallback: None,
                ssh_fallback: SshFallback::new(false),
            });
        }
        let fallback = match (c.fallback_host, c.fallback_port) {
            (None, None) => None,
            (Some(host), Some(port)) if valid_host(&host) && port != 0 => {
                Some((unbracket(&host).to_owned(), port))
            }
            _ => return Err(invalid()),
        };
        let discovered = match c.resolved_host {
            Some(ip) => Some(literal(unbracket(&ip), c.port)?.ok_or_else(invalid)?),
            None => None,
        };
        Ok(Self {
            // A backup is another path to the same Mac. Verify against the
            // original endpoint even when dialing its fallback or NSD IP.
            identity: Some(HostIdentity::at(&c.identity_dir, &c.host, c.port)),
            primary: (unbracket(&c.host).to_owned(), c.port),
            discovered,
            fallback,
            ssh_fallback: SshFallback::new(c.allow_ssh_fallback),
        })
    }
}

impl Target {
    #[cfg(not(feature = "legacy"))]
    pub(crate) fn primary(&self) -> &(String, u16) {
        &self.primary
    }

    #[cfg(not(feature = "legacy"))]
    pub fn connect(
        &self,
        deadline: Instant,
        cancelled: impl Fn() -> bool,
    ) -> io::Result<(TcpStream, Peer)> {
        self.ssh_fallback.begin()?;
        let mut tcp_failed = false;
        let mut dial = |endpoint: &(String, u16), discovered: Option<SocketAddr>| {
            tcp_failed = false;
            let end = deadline.min(Instant::now() + Duration::from_secs(9));
            let (host, port) = endpoint;
            let ip = literal(host, *port)?;
            // A fresh NSD result still has priority over a saved address.
            if let Some(addr) = discovered
                && Some(addr) != ip
                && valid_address(addr)
                && let Ok(tcp) =
                    ard_resolve::connect([addr], end, Duration::from_secs(3), &cancelled)
            {
                return Ok(tcp);
            }
            let mut addresses = match ip {
                Some(addr) => vec![addr],
                None => {
                    let mut resolved = ard_resolve::resolve(host, *port, end, &cancelled)?;
                    resolved.retain(|&a| Some(a) != discovered);
                    resolved.sort_by_key(SocketAddr::is_ipv6);
                    ard_resolve::candidates(&resolved)
                }
            };
            addresses.truncate(8);
            let count = addresses.len();
            addresses.retain(|&a| valid_address(a));
            if addresses.is_empty() {
                return Err(if count == 0 {
                    io::ErrorKind::NotFound.into()
                } else {
                    invalid()
                });
            }
            // An expired DNS budget or a local rejection is not a failed
            // TCP attempt and cannot authorize the optional SSH path.
            let all_valid = count == addresses.len();
            let mut attempted = false;
            let targets = addresses.into_iter().inspect(|_| attempted = true);
            let result = ard_resolve::connect(targets, end, Duration::from_secs(3), &cancelled);
            result.inspect_err(|err| tcp_failed = all_valid && attempted && connection_failed(err))
        };
        let primary = dial(&self.primary, self.discovered);
        let (connection, fallback) = match (primary, &self.fallback) {
            (Err(_), Some(backup)) if !cancelled() && Instant::now() < deadline => {
                (dial(backup, None), true)
            }
            (result, _) => (result, false),
        };
        self.finish(connection, fallback, tcp_failed && !cancelled())
    }

    #[cfg(feature = "legacy")]
    pub async fn connect(&self) -> io::Result<(TcpStream, Peer)> {
        self.ssh_fallback.begin()?;
        let mut tcp_failed = false;
        let primary = dial(&self.primary, self.discovered, &mut tcp_failed).await;
        let (connection, fallback) = match (primary, &self.fallback) {
            (Err(_), Some(backup)) => (dial(backup, None, &mut tcp_failed).await, true),
            (result, _) => (result, false),
        };
        self.finish(connection, fallback, tcp_failed)
    }

    fn finish(
        &self,
        connection: io::Result<TcpStream>,
        fallback: bool,
        tcp_failed: bool,
    ) -> io::Result<(TcpStream, Peer)> {
        let tcp = connection.inspect_err(|_| {
            if tcp_failed {
                self.ssh_fallback.tcp_failed();
            }
        })?;
        self.ssh_fallback.connected();
        // No further route selection is possible after handing the TCP
        // stream to RFB. A server rejection can never trigger fallback.
        let _ = tcp.set_nodelay(true);
        let peer = Peer {
            remote: tcp.peer_addr()?,
            #[cfg(feature = "legacy")]
            local: tcp.local_addr()?,
            fallback,
            ssh: self.identity.is_none(),
        };
        Ok((tcp, peer))
    }
}

#[cfg(feature = "legacy")]
struct CancelLookup(Arc<AtomicBool>);

#[cfg(feature = "legacy")]
impl Drop for CancelLookup {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Relaxed);
    }
}

#[cfg(feature = "legacy")]
async fn dial(
    endpoint: &(String, u16),
    discovered: Option<SocketAddr>,
    tcp_failed: &mut bool,
) -> io::Result<TcpStream> {
    // A rejected address, resolver error or local permission failure is not
    // proof that a direct TCP connection was attempted and failed.
    *tcp_failed = false;
    let deadline = Instant::now() + Duration::from_secs(9);
    let (host, port) = endpoint;
    // NSD profiles remember the address seen at first use. Try a fresh
    // resolution of that service before the stored IP, while retaining the
    // same host key pin and never retrying after authentication starts.
    let ip = literal(host, *port)?;
    if let Some(addr) = discovered
        && Some(addr) != ip
        && let Ok(tcp) = connect_one(addr, deadline, tcp_failed).await
    {
        return Ok(tcp);
    }
    if let Some(addr) = ip {
        return connect_one(addr, deadline, tcp_failed).await;
    }
    *tcp_failed = false;
    let (name, port) = endpoint.clone();
    let cancel = CancelLookup(Arc::new(AtomicBool::new(false)));
    let stop = cancel.0.clone();
    let mut addresses = tokio::task::spawn_blocking(move || {
        ard_resolve::resolve(&name, port, deadline, || stop.load(Ordering::Relaxed))
    })
    .await
    .map_err(io::Error::other)??;
    // Prefer IPv4 where both families are available, but try the first IPv6
    // address before waiting on further IPv4 addresses.
    addresses.retain(|&addr| Some(addr) != discovered);
    addresses.sort_by_key(SocketAddr::is_ipv6);
    if let Some(index) = addresses.iter().position(SocketAddr::is_ipv6)
        && index > 1
    {
        addresses.swap(1, index);
    }
    let mut last = io::Error::from(io::ErrorKind::NotFound);
    for addr in addresses.into_iter().take(8) {
        if Instant::now() >= deadline {
            return Err(io::ErrorKind::TimedOut.into());
        }
        match connect_one(addr, deadline, tcp_failed).await {
            Ok(stream) => return Ok(stream),
            Err(err) => last = err,
        }
    }
    Err(last)
}

#[cfg(feature = "legacy")]
async fn connect_one(
    addr: SocketAddr,
    deadline: Instant,
    tcp_failed: &mut bool,
) -> io::Result<TcpStream> {
    *tcp_failed = false;
    if !valid_address(addr) {
        return Err(invalid());
    }
    let budget = deadline.saturating_duration_since(Instant::now());
    let result = match timeout(budget.min(Duration::from_secs(3)), TcpStream::connect(addr)).await {
        Ok(result) => result,
        Err(_) => Err(io::ErrorKind::TimedOut.into()),
    };
    result.inspect_err(|err| *tcp_failed = connection_failed(err))
}

fn valid_address(addr: SocketAddr) -> bool {
    let ip = addr.ip().to_canonical();
    !ip.is_unspecified() && !ip.is_multicast() && !matches!(ip, IpAddr::V4(ip) if ip.is_broadcast())
}

fn connection_failed(err: &io::Error) -> bool {
    matches!(
        err.kind(),
        io::ErrorKind::ConnectionRefused
            | io::ErrorKind::TimedOut
            | io::ErrorKind::ConnectionReset
            | io::ErrorKind::ConnectionAborted
            | io::ErrorKind::NetworkDown
            | io::ErrorKind::NetworkUnreachable
            | io::ErrorKind::HostUnreachable
    )
}
