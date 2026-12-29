use std::collections::VecDeque;
use std::io::{self, Read};
use std::net::{IpAddr, Ipv4Addr, SocketAddrV4, TcpListener, TcpStream, UdpSocket};
use std::os::windows::process::CommandExt;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};
mod address;
pub mod appearance;
mod shell;
pub mod window_size;
pub use address::{connect_local, is_local_name};
pub use ard_resolve::resolve as resolve_host;
pub use shell::{create_named_shortcut, create_shortcut, verify_user};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Discovered {
    pub name: String,
    pub hostname: String,
    pub host: String,
    pub port: u16,
}

impl Discovered {
    pub fn matches(&self, host: &str, port: &str) -> bool {
        let host = host.trim().trim_end_matches('.');
        !host.is_empty()
            && port.trim().parse::<u16>() == Ok(self.port)
            && (host.eq_ignore_ascii_case(self.host.trim_end_matches('.'))
                || host.eq_ignore_ascii_case(self.hostname.trim_end_matches('.')))
    }
}

mod discovery;
pub use discovery::{discover, discover_with_updates};

/// Estimate whether a standard session should use reduced color from its connected peer.
pub fn prefers_reduced_color(peer: IpAddr) -> bool {
    match peer.to_canonical() {
        IpAddr::V4(ip) => !(ip.is_private() || ip.is_loopback() || ip.is_link_local()),
        IpAddr::V6(ip) => !(ip.is_unique_local() || ip.is_loopback() || ip.is_unicast_link_local()),
    }
}

fn magic_packet(mac: &str) -> io::Result<[u8; 102]> {
    let text = mac.trim().replace([':', '-'], "");
    if text.len() != 12 || !text.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(io::Error::other("请输入 6 组十六进制 MAC 地址"));
    }
    let mut bytes = [0u8; 6];
    for (i, b) in bytes.iter_mut().enumerate() {
        *b = u8::from_str_radix(&text[i * 2..i * 2 + 2], 16).map_err(io::Error::other)?;
    }
    let mut packet = [255u8; 102];
    for chunk in packet[6..].as_chunks_mut::<6>().0 {
        chunk.copy_from_slice(&bytes);
    }
    Ok(packet)
}

pub fn valid_wake_address(mac: &str) -> bool {
    magic_packet(mac.trim()).is_ok()
}

pub fn wake(mac: &str) -> io::Result<()> {
    let packet = magic_packet(mac)?;
    let socket = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0))?;
    socket.set_broadcast(true)?;
    socket.send_to(&packet, (Ipv4Addr::BROADCAST, 9))?;
    Ok(())
}

pub struct SshConfig {
    pub host: String,
    pub port: u16,
    pub user: String,
    pub identity: Option<PathBuf>,
    pub rfb_port: u16,
}
/// Bytes of OpenSSH diagnostics kept for a startup failure message.
const STDERR_TAIL: usize = 8192;
/// Reads stderr until ssh exits so a full pipe can never block its main
/// loop. Returns only the last `STDERR_TAIL` bytes.
fn drain_stderr(mut stderr: impl Read) -> VecDeque<u8> {
    let mut tail = VecDeque::with_capacity(STDERR_TAIL);
    let mut chunk = [0; 1024];
    loop {
        match stderr.read(&mut chunk) {
            Ok(0) => break,
            Ok(n) => {
                let overflow = (tail.len() + n).saturating_sub(STDERR_TAIL);
                tail.drain(..overflow);
                tail.extend(&chunk[..n]);
            }
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(_) => break,
        }
    }
    tail
}
pub struct Tunnel {
    child: Child,
    port: u16,
}
impl Drop for Tunnel {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}
impl Tunnel {
    pub fn port(&self) -> u16 {
        self.port
    }
    pub fn open(c: &SshConfig) -> io::Result<Self> {
        if c.host.is_empty()
            || c.host.starts_with('-')
            || !c
                .host
                .chars()
                .all(|v| v.is_alphanumeric() || ".-:%_".contains(v))
            || c.user.is_empty()
            || c.user.chars().any(|v| v.is_control() || v.is_whitespace())
            || c.port == 0
            || c.rfb_port == 0
        {
            return Err(io::Error::other("SSH 地址、用户或端口无效"));
        }
        let reservation = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
        let port = reservation.local_addr()?.port();
        let mut cmd = Command::new("ssh.exe");
        cmd.creation_flags(0x08000000).args([
            "-N",
            "-T",
            "-o",
            "BatchMode=yes",
            "-o",
            "ExitOnForwardFailure=yes",
            "-o",
            "StrictHostKeyChecking=accept-new",
            "-o",
            "ConnectTimeout=8",
            "-o",
            "ServerAliveInterval=30",
            "-o",
            "ServerAliveCountMax=2",
            "-o",
            "LogLevel=ERROR",
            "-p",
            &c.port.to_string(),
            "-l",
            &c.user,
            "-L",
            &format!("127.0.0.1:{port}:127.0.0.1:{}", c.rfb_port),
        ]);
        if let Some(key) = &c.identity {
            cmd.arg("-o").arg("IdentitiesOnly=yes").arg("-i").arg(key);
        }
        cmd.arg("--")
            .arg(&c.host)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped());
        drop(reservation);
        let mut tunnel = Tunnel {
            child: cmd.spawn()?,
            port,
        };
        let stderr = tunnel
            .child
            .stderr
            .take()
            .map(|stderr| {
                let (send, tail) = std::sync::mpsc::sync_channel(1);
                std::thread::Builder::new()
                    .name("ssh-stderr".into())
                    .spawn(move || {
                        let _ = send.send(drain_stderr(stderr));
                    })
                    .map(|_| tail)
            })
            .transpose()?;
        let end = Instant::now() + Duration::from_secs(12);
        let addr = SocketAddrV4::new(Ipv4Addr::LOCALHOST, port);
        loop {
            if tunnel.child.try_wait()?.is_some() {
                // ssh has exited; the reader ends at EOF with its last output.
                let mut tail = stderr
                    .and_then(|tail| tail.recv_timeout(Duration::from_millis(250)).ok())
                    .unwrap_or_default();
                let message = String::from_utf8_lossy(tail.make_contiguous());
                return Err(io::Error::other(format!("OpenSSH: {}", message.trim())));
            }
            if TcpStream::connect_timeout(&addr.into(), Duration::from_millis(80)).is_ok() {
                return Ok(tunnel);
            }
            if Instant::now() >= end {
                return Err(io::Error::other("SSH 隧道启动超时"));
            }
            std::thread::sleep(Duration::from_millis(75));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn long_ssh_diagnostics_keep_the_last_eight_kibibytes() {
        let mut data = vec![b'a'; 100_000];
        data.extend_from_slice(b"final reason");
        let tail = drain_stderr(data.as_slice());
        assert_eq!(Vec::from(tail), data[data.len() - STDERR_TAIL..]);
    }
    #[test]
    fn standard_quality_distinguishes_local_and_remote_peers() {
        for address in [
            "10.0.1.2",
            "172.16.4.3",
            "172.31.2.3",
            "192.168.1.2",
            "127.2.3.4",
            "169.254.2.3",
            "::1",
            "fe80::1234",
            "fe9f::1",
            "fc12::1",
            "fd7a:115c:a1e0::1",
            "::ffff:192.168.1.2",
            "::ffff:127.0.0.1",
        ] {
            assert!(
                !prefers_reduced_color(address.parse().unwrap()),
                "{address}"
            );
        }
        for address in [
            "1.1.1.1",
            "172.15.2.3",
            "172.32.2.3",
            "100.64.1.2",
            "100.127.255.254",
            "2606:4700::1111",
            "::ffff:1.1.1.1",
        ] {
            assert!(prefers_reduced_color(address.parse().unwrap()), "{address}");
        }
    }

    #[test]
    fn wake_packet_repeats_exact_hardware_address() {
        let p = magic_packet("01-23-45-67-89-ab").unwrap();
        assert_eq!(&p[..6], &[255; 6]);
        assert!(
            p[6..]
                .as_chunks::<6>()
                .0
                .iter()
                .all(|c| *c == [1, 35, 69, 103, 137, 171])
        );
        assert!(magic_packet("01-23-45-67-89-aø").is_err());
    }
}
