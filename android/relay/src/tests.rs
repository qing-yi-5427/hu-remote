use super::*;
use crate::route::{Peer, Target};
use futures_util::{SinkExt, StreamExt};
use rsa::{BigUint, RsaPublicKey, pkcs1::EncodeRsaPublicKey, pkcs8::EncodePublicKey};
use serde_json::{Value, json};
use std::{net::SocketAddr, time::Duration};
use tempfile::TempDir;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
    time::timeout,
};
use tokio_tungstenite::{
    MaybeTlsStream, WebSocketStream, connect_async,
    tungstenite::{Error as WsError, Message, client::IntoClientRequest},
};

type Client = WebSocketStream<MaybeTlsStream<TcpStream>>;

fn config(dir: &TempDir, remote: SocketAddr) -> Value {
    json!({"identityDir":dir.path(), "host":remote.ip().to_string(), "port":remote.port()})
}

struct Page {
    authority: String,
    prefix: String,
    ssh_fallback: Arc<SshFallback>,
}

impl Page {
    async fn new(config: Value) -> Self {
        let (url, ssh_fallback) = server::listen(serde_json::from_value(config).unwrap())
            .await
            .unwrap();
        let (authority, prefix) = url
            .strip_prefix("http://")
            .unwrap()
            .split_once('/')
            .unwrap();
        assert!(authority.starts_with("127.0.0.1:"));
        assert_eq!(prefix.len(), 33);
        assert!(prefix.ends_with('/') && prefix[..32].chars().all(|c| c.is_ascii_hexdigit()));
        Self {
            authority: authority.into(),
            prefix: prefix.into(),
            ssh_fallback,
        }
    }

    async fn request(&self, path: &str, bytes: &[u8], host: &str, origin: &str) -> String {
        let mut conn = TcpStream::connect(&self.authority).await.unwrap();
        let head = format!(
            "POST /{}{path} HTTP/1.1\r\nHost: {host}\r\nOrigin: {origin}\r\nConnection: close\r\nContent-Length: {}\r\n\r\n",
            self.prefix,
            bytes.len()
        );
        conn.write_all(head.as_bytes()).await.unwrap();
        conn.write_all(bytes).await.unwrap();
        let mut reply = String::new();
        timeout(Duration::from_secs(3), conn.read_to_string(&mut reply))
            .await
            .unwrap()
            .unwrap();
        reply
    }

    async fn post(&self, path: &str, bytes: &[u8]) -> String {
        self.request(
            path,
            bytes,
            &self.authority,
            &format!("http://{}", self.authority),
        )
        .await
    }

    async fn ws(&self, path: &str, protocol: &str, same_origin: bool) -> Result<Client, WsError> {
        let mut req = format!("ws://{}/{}{path}", self.authority, self.prefix)
            .into_client_request()
            .unwrap();
        let origin = if same_origin {
            format!("http://{}", self.authority)
        } else {
            "https://example.invalid".to_string()
        };
        req.headers_mut().insert("Origin", origin.parse().unwrap());
        req.headers_mut()
            .insert("Sec-WebSocket-Protocol", protocol.parse().unwrap());
        let (stream, response) = connect_async(req).await?;
        assert_eq!(response.headers()["sec-websocket-protocol"], protocol);
        Ok(stream)
    }

    async fn connect(&self, peer: &TcpListener) -> (Client, TcpStream) {
        let mut ws = self.ws("wire", "binary", true).await.unwrap();
        let mut tcp = timeout(Duration::from_secs(3), peer.accept())
            .await
            .unwrap()
            .unwrap()
            .0;
        tcp.write_all(b"RFB 003.889\n").await.unwrap();
        let banner = timeout(Duration::from_secs(3), ws.next())
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        assert_eq!(banner.into_data().as_ref(), b"RFB 003.889\n");
        (ws, tcp)
    }

    /// The failure must be claimable by the time WebView sees the close.
    async fn failed_dial(&self) {
        let mut wire = self.ws("wire", "binary", true).await.unwrap();
        let packet = timeout(Duration::from_secs(9), wire.next()).await.unwrap();
        let Some(Ok(Message::Close(Some(reason)))) = packet else {
            panic!("a direct dial error must have an explicit status");
        };
        assert_eq!(u16::from(reason.code), 4101);
        assert_eq!(reason.reason, "dial");
    }
}

fn rejected(result: Result<Client, WsError>, status: u16) {
    let Err(WsError::Http(err)) = result else {
        panic!("expected HTTP rejection")
    };
    assert_eq!(err.status().as_u16(), status);
}

fn public_key(tail: u32) -> RsaPublicKey {
    RsaPublicKey::new(
        (BigUint::from(1u32) << 1023) + BigUint::from(tail),
        65537u32.into(),
    )
    .unwrap()
}

#[test]
fn rejects_malformed_targets_and_unknown_config_keys() {
    let dir = tempfile::tempdir().unwrap();
    let input = config(&dir, "127.0.0.1:5900".parse().unwrap());
    for (key, value) in [
        ("host", json!("")),
        ("host", json!("a/b")),
        ("host", json!("[::1")),
        ("host", json!("name:5900")),
        ("host", json!("localhost\n")),
        ("port", json!(0)),
        ("port", json!(65_536)),
        ("sshPort", json!(0)),
        ("allowSshFallback", json!("yes")),
        ("fallbackHost", json!("127.0.0.1")),
        ("resolvedHost", json!("name.invalid")),
        ("identityDir", json!("relative/path")),
        ("password", json!("blocked")),
    ] {
        let mut bad = input.clone();
        bad[key] = value;
        assert!(
            serde_json::from_value::<Config>(bad)
                .ok()
                .and_then(|c| Target::try_from(c).ok())
                .is_none()
        );
    }
    assert!(route::valid_host("fe80::1%6"));
    assert!(route::valid_host("[::1]"));
    assert!(route::valid_host("[::ffff:127.0.0.1]"));
    assert!(route::valid_host("fixture.local."));
    assert!(!route::valid_host("fe80::1%0"));
}

#[test]
fn automatic_color_quality_uses_the_primary_ip_but_always_reduces_on_remote_routes() {
    for (remote, expected) in [
        ("127.0.0.1:5900", false),
        ("[::1]:5900", false),
        ("[::ffff:192.168.0.1]:5900", false),
        ("[fe80::1%6]:5900", false),
        ("[fd00::1]:5900", false),
        ("192.168.1.2:5900", false),
        ("169.254.12.3:5900", false),
        ("100.64.1.2:5900", true),
        ("203.0.113.50:5900", true),
        ("[2001:db8::5]:5900", true),
    ] {
        let peer = Peer {
            remote: remote.parse().unwrap(),
            local: "127.0.0.1:5900".parse().unwrap(),
            ssh: false,
            fallback: false,
        };
        assert_eq!(peer.reduced_color(), expected);
        assert!(Peer { ssh: true, ..peer }.reduced_color());
        assert!(
            Peer {
                fallback: true,
                ..peer
            }
            .reduced_color()
        );
    }
}

#[tokio::test]
async fn wrong_origin_host_or_capability_never_dials_or_discloses() {
    let dir = tempfile::tempdir().unwrap();
    let peer = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let input = config(&dir, peer.local_addr().unwrap());
    let page = Page::new(input.clone()).await;
    let other = Page::new(input).await;
    assert_ne!(page.prefix, other.prefix);
    let origin = format!("http://{}", page.authority);
    for (host, caller) in [
        ("other.invalid", &origin[..]),
        (&page.authority, "null"),
        (&page.authority, "https://example.invalid"),
    ] {
        assert!(
            page.request("media-stats", &[], host, caller)
                .await
                .starts_with("HTTP/1.1 404")
        );
    }
    let wrong = Page {
        authority: page.authority.clone(),
        prefix: other.prefix,
        ssh_fallback: other.ssh_fallback,
    };
    assert!(
        wrong
            .post("media-stats", &[])
            .await
            .starts_with("HTTP/1.1 404")
    );
    rejected(page.ws("wire", "binary", false).await, 404);
    rejected(wrong.ws("wire", "binary", true).await, 404);
    rejected(page.ws("media", srtp::SUBPROTOCOL, true).await, 503);
    rejected(page.ws("media", "unknown", true).await, 400);
    assert!(
        page.post("host-identity", &[])
            .await
            .starts_with("HTTP/1.1 503")
    );
    assert!(
        page.post("host-identity", &[0; 8193])
            .await
            .starts_with("HTTP/1.1 413")
    );
    assert!(
        timeout(Duration::from_millis(40), peer.accept())
            .await
            .is_err()
    );
    let reply = page.post("media-stats", &[]).await;
    assert!(reply.starts_with("HTTP/1.1 200"));
    assert!(reply.contains("cache-control: no-store"));
    assert!(!reply.contains(&page.prefix));
    assert!(!reply.contains(&page.authority));
}

#[tokio::test]
async fn preflight_does_not_dial_and_an_unroutable_direct_peer_reports_dial_only() {
    let dir = tempfile::tempdir().unwrap();
    let destination = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let page = Page::new(config(&dir, destination.local_addr().unwrap())).await;
    let mut probe = page.ws("media?probe", "ard-media", true).await.unwrap();
    let packet = timeout(Duration::from_secs(1), probe.next()).await.unwrap();
    let Some(Ok(Message::Close(Some(reason)))) = packet else {
        panic!("media preflight should return a close status");
    };
    assert_eq!(u16::from(reason.code), 1000);
    assert_eq!(reason.reason, "free");
    assert!(
        timeout(Duration::from_millis(30), destination.accept())
            .await
            .is_err()
    );

    // An unspecified IP is invalid in connect_one, so no network access
    // is possible even if another process listens on the configured port.
    let mut invalid = config(&dir, "0.0.0.0:5900".parse().unwrap());
    invalid["allowSshFallback"] = json!(true);
    let page = Page::new(invalid).await;
    page.failed_dial().await;
    assert!(!page.ssh_fallback.claim());
    assert!(
        page.post("host-identity", &[])
            .await
            .starts_with("HTTP/1.1 503")
    );
}

#[tokio::test]
async fn optional_ssh_requires_all_direct_tcp_dials_to_fail_and_can_be_claimed_once() {
    let dir = tempfile::tempdir().unwrap();
    let direct = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let backup = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = direct.local_addr().unwrap();
    let mut input = config(&dir, addr);
    let legacy = Page::new(input.clone()).await;
    input["allowSshFallback"] = json!(true);
    input["fallbackHost"] = json!("127.0.0.1");
    input["fallbackPort"] = json!(backup.local_addr().unwrap().port());
    let page = Page::new(input).await;
    assert!(!page.ssh_fallback.claim());
    rejected(page.ws("wire", "binary", false).await, 404);
    assert!(!page.ssh_fallback.claim());
    drop(direct);
    drop(backup);
    tokio::join!(page.failed_dial(), legacy.failed_dial());
    assert!(!legacy.ssh_fallback.claim());
    let claimed = std::thread::scope(|scope| {
        let once = scope.spawn(|| page.ssh_fallback.claim());
        let twice = page.ssh_fallback.claim();
        (once.join().unwrap(), twice)
    });
    assert_ne!(claimed.0, claimed.1);
    assert!(!page.ssh_fallback.claim());
    // A queued viewer retry must not dial the old endpoint after the app
    // has claimed exclusive ownership of the route change.
    let revived = TcpListener::bind(addr).await.unwrap();
    page.failed_dial().await;
    assert!(
        timeout(Duration::from_millis(60), revived.accept())
            .await
            .is_err()
    );
}

#[tokio::test]
async fn optional_ssh_never_replaces_a_connected_or_rejected_peer_even_on_later_outage() {
    let dir = tempfile::tempdir().unwrap();
    let direct = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let backup = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let mut input = config(&dir, direct.local_addr().unwrap());
    input["allowSshFallback"] = json!(true);
    input["fallbackHost"] = json!("127.0.0.1");
    input["fallbackPort"] = json!(backup.local_addr().unwrap().port());
    let page = Page::new(input).await;
    drop(direct);
    let (mut ws, tcp) = page.connect(&backup).await;
    let info = page.post("route-info", &[]).await;
    assert!(info.contains("\"media\":true") && info.contains("\"fallback\":true"));
    assert!(!page.ssh_fallback.claim());
    let a = public_key(3).to_pkcs1_der().unwrap();
    let b = public_key(5).to_pkcs1_der().unwrap();
    assert!(
        page.post("host-identity", a.as_bytes())
            .await
            .starts_with("HTTP/1.1 204")
    );
    assert!(
        page.post("host-identity", b.as_bytes())
            .await
            .contains(ard_core::identity::CHANGED)
    );
    assert!(!page.ssh_fallback.claim());
    drop(tcp);
    drop(backup);
    let _ = timeout(Duration::from_secs(2), ws.next()).await.unwrap();
    page.failed_dial().await;
    assert!(!page.ssh_fallback.claim());
}

#[tokio::test]
async fn wire_is_bidirectional_exclusive_and_trust_survives_reconnect() {
    let dir = tempfile::tempdir().unwrap();
    let peer = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = peer.local_addr().unwrap();
    let page = Page::new(config(&dir, address)).await;
    let (reply, (mut ws, mut tcp)) =
        tokio::join!(page.post("route-info", &[]), page.connect(&peer));
    let route: Value = serde_json::from_str(reply.split_once("\r\n\r\n").unwrap().1).unwrap();
    assert_eq!(
        route,
        json!({"reducedColor":false, "media":true, "fallback":false, "ipv6":false})
    );
    rejected(page.ws("wire", "binary", true).await, 409);
    assert!(
        page.post("host-identity", &[])
            .await
            .contains(ard_core::identity::NO_IDENTITY)
    );
    let first = public_key(3);
    let der = first.to_pkcs1_der().unwrap();
    let second = public_key(5).to_pkcs1_der().unwrap();
    let accepted = page.post("host-identity", der.as_bytes()).await;
    assert!(accepted.starts_with("HTTP/1.1 204") && accepted.contains("x-hu-reduced-color: 0"));
    let spki = first.to_public_key_der().unwrap();
    assert!(
        page.post("host-identity", spki.as_bytes())
            .await
            .starts_with("HTTP/1.1 204")
    );
    let payload = vec![0x62; 128 * 1024];
    ws.send(Message::Binary(payload.clone().into()))
        .await
        .unwrap();
    let mut received = vec![0u8; payload.len()];
    timeout(Duration::from_secs(2), tcp.read_exact(&mut received))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(received, payload);
    ws.close(None).await.unwrap();
    assert_eq!(
        timeout(Duration::from_secs(2), tcp.read(&mut [0]))
            .await
            .unwrap()
            .unwrap(),
        0
    );
    let (_new_ws, _new_peer) = page.connect(&peer).await;
    assert!(
        page.post("host-identity", second.as_bytes())
            .await
            .contains(ard_core::identity::CHANGED)
    );
    HostIdentity::at(dir.path(), "127.0.0.1", address.port())
        .forget()
        .unwrap();
    assert!(
        page.post("host-identity", second.as_bytes())
            .await
            .starts_with("HTTP/1.1 204")
    );
}

#[tokio::test]
async fn ipv6_and_discovered_addresses_use_the_actual_peer() {
    let dir = tempfile::tempdir().unwrap();
    let peer = TcpListener::bind("[::1]:0").await.unwrap();
    let mut input = config(&dir, peer.local_addr().unwrap());
    input["host"] = json!("127.0.0.1");
    input["resolvedHost"] = json!("[::1]");
    let page = Page::new(input).await;
    let (_ws, _tcp) = page.connect(&peer).await;
    let route = page.post("route-info", &[]).await;
    assert!(route.contains("\"ipv6\":true"));
    assert!(route.contains("\"media\":true"));
    assert!(route.contains("\"reducedColor\":false"));
}

#[tokio::test]
async fn fallback_occurs_only_before_the_handshake_and_shares_primary_trust() {
    let dir = tempfile::tempdir().unwrap();
    let primary = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = primary.local_addr().unwrap();
    let backup = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let mut input = config(&dir, address);
    input["fallbackHost"] = json!("127.0.0.1");
    input["fallbackPort"] = json!(backup.local_addr().unwrap().port());
    let page = Page::new(input).await;
    let (mut ws, tcp) = page.connect(&primary).await;
    let der = public_key(3).to_pkcs1_der().unwrap();
    let accepted = page.post("host-identity", der.as_bytes()).await;
    assert!(accepted.starts_with("HTTP/1.1 204") && accepted.contains("x-hu-reduced-color: 0"));
    assert!(
        page.post("host-identity", b"malformed")
            .await
            .starts_with("HTTP/1.1 403")
    );
    drop(tcp);
    drop(primary);
    let _ = timeout(Duration::from_secs(2), ws.next()).await.unwrap();
    assert!(
        timeout(Duration::from_millis(40), backup.accept())
            .await
            .is_err()
    );
    let (_new_ws, _new_peer) = page.connect(&backup).await;
    let route = page.post("route-info", &[]).await;
    assert!(route.contains("\"fallback\":true"));
    assert!(route.contains("\"reducedColor\":true"));
    assert!(route.contains("\"media\":true"));
    let accepted = page.post("host-identity", der.as_bytes()).await;
    assert!(accepted.starts_with("HTTP/1.1 204") && accepted.contains("x-hu-reduced-color: 1"));
    let second = public_key(5).to_pkcs1_der().unwrap();
    assert!(
        page.post("host-identity", second.as_bytes())
            .await
            .contains(ard_core::identity::CHANGED)
    );
}

#[tokio::test]
async fn tunnel_is_local_only_without_direct_fallback_or_udp() {
    let dir = tempfile::tempdir().unwrap();
    let direct = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let tunnel = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let mut input = config(&dir, direct.local_addr().unwrap());
    input["sshPort"] = json!(tunnel.local_addr().unwrap().port());
    input["allowSshFallback"] = json!(true);
    input["fallbackHost"] = input["host"].clone();
    input["fallbackPort"] = input["port"].clone();
    let page = Page::new(input).await;
    let (mut ws, peer) = page.connect(&tunnel).await;
    let reply = page.post("host-identity", &[]).await;
    assert!(reply.starts_with("HTTP/1.1 204") && reply.contains("x-hu-reduced-color: 1"));
    assert!(
        page.post("route-info", &[])
            .await
            .contains("\"media\":false")
    );
    rejected(page.ws("media?probe", "ard-media", true).await, 403);
    rejected(page.ws("media", srtp::SUBPROTOCOL, true).await, 403);
    drop(peer);
    drop(tunnel);
    let _ = timeout(Duration::from_secs(2), ws.next()).await.unwrap();
    let mut next = page.ws("wire", "binary", true).await.unwrap();
    let _ = timeout(Duration::from_secs(5), next.next()).await.unwrap();
    assert!(!page.ssh_fallback.claim());
    assert!(
        timeout(Duration::from_millis(30), direct.accept())
            .await
            .is_err()
    );
}

#[test]
fn shutdown_is_idempotent_and_independent_per_viewer() {
    let dir = tempfile::tempdir().unwrap();
    let new = || {
        start(serde_json::from_value(config(&dir, "127.0.0.1:5900".parse().unwrap())).unwrap())
            .unwrap()
    };
    let a = new();
    let b = new();
    let address = |url: &str| {
        url.strip_prefix("http://")
            .unwrap()
            .split_once('/')
            .unwrap()
            .0
            .to_owned()
    };
    let mut old = std::net::TcpStream::connect(address(&a)).unwrap();
    old.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
    close(&a);
    close(&a);
    assert!(!claim_ssh_fallback(&a));
    assert!(!claim_ssh_fallback(&b));
    use std::io::Read;
    match old.read(&mut [0]) {
        Ok(0) => (),
        Err(err)
            if matches!(
                err.kind(),
                io::ErrorKind::ConnectionReset | io::ErrorKind::ConnectionAborted
            ) => {}
        _ => panic!("old relay socket survived shutdown"),
    }
    std::net::TcpStream::connect(address(&b)).unwrap();
    close(&b);
}

/// Full local viewer exercise with synthetic ARD and media peers. Generate
/// the two test bitstreams via android/tests/media-fixtures.py first.
#[test]
#[ignore = "requires Node 24, Python cryptography, ffmpeg and the synthetic Android fixtures"]
fn high_performance_loopback() {
    // Both modes use the production fixed UDP ports and must run serially.
    for stripes in [1, 4] {
        run_hp_fixture(stripes);
    }
}

fn run_hp_fixture(stripes: u8) {
    use std::io::{BufRead, BufReader, Write};
    use std::process::{Command, Stdio};

    let dir = tempfile::tempdir().unwrap();
    let mut child = Command::new("node")
        .arg("../tests/hp-loopback.mjs")
        .arg(stripes.to_string())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut pipe = BufReader::new(child.stdout.take().unwrap());
    let mut line = String::new();
    pipe.read_line(&mut line).unwrap();
    let port: u16 = line
        .trim()
        .parse()
        .expect("synthetic HP peer failed to start");
    let remote = SocketAddr::from(([127, 0, 0, 1], port));
    let url = start(serde_json::from_value(config(&dir, remote)).unwrap()).unwrap();
    // Never pass a relay capability as a command line argument or log it.
    let sent = writeln!(child.stdin.take().unwrap(), "{url}");
    let status = child.wait();
    close(&url);
    sent.unwrap();
    assert!(status.unwrap().success(), "HP loopback verification failed");
    line.clear();
    pipe.read_line(&mut line).unwrap();
    let counts: Value = serde_json::from_str(&line).unwrap();
    for name in ["pictures", "audioFrames", "feedback", "batches"] {
        let total = counts[name].as_u64().unwrap();
        assert!(total >= 30, "{name} too low");
        eprintln!("{stripes} stripe(s), {name} = {total}");
    }
}
