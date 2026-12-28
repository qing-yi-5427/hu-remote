use ard_core::identity::HostIdentity;
use ssh2::{
    Channel, ExtendedData, HashType, KeyboardInteractivePrompt, MethodType, Prompt, Session,
};
use std::{
    io::{self, Read, Write},
    net::{IpAddr, SocketAddr, TcpStream},
    path::PathBuf,
    sync::mpsc::{self, Receiver, Sender, TryRecvError},
    thread,
    time::{Duration, Instant},
};
use zeroize::Zeroizing;

const RENEWAL_INTERVAL: Duration = Duration::from_secs(8);
// Each renewal starts a fresh timed assertion before releasing the previous one.
// EOF closes the assertion promptly. A dropped network cannot extend the timer.
const REMOTE_LEASE: &str = r#"exec /bin/sh -c '
    pid=
    release() {
        if [ -n "$pid" ]; then
            kill "$pid" 2>/dev/null || :
            wait "$pid" 2>/dev/null || :
        fi
    }
    trap release EXIT
    trap "exit 1" HUP INT TERM
    [ -x /usr/bin/caffeinate ] || exit 1
    while IFS= read -r request; do
        [ "$request" = renew ] || exit 1
        previous=$pid
        /usr/bin/caffeinate -di -t 30 </dev/null >/dev/null &
        pid=$!
        /bin/sleep 0.1
        if [ -n "$previous" ]; then
            kill "$previous" 2>/dev/null || :
            wait "$previous" 2>/dev/null || :
        fi
        kill -0 "$pid" 2>/dev/null || exit 1
        printf . || exit 1
    done
'"#;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Failure {
    Connection,
    HostKey,
    Authentication,
    Assertion,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Status {
    Active,
    Failed(Failure),
}

pub struct KeepAwake {
    stop: Sender<()>,
}

struct Destination {
    host: String,
    port: u16,
    peer: Option<SocketAddr>,
}

impl KeepAwake {
    pub fn start(
        host: &str,
        port: u16,
        username: &str,
        password: Option<&str>,
        on_status: impl Fn(Status) + Send + 'static,
    ) -> io::Result<Self> {
        Self::start_at(host, port, None, username, password, on_status)
    }

    /// Dial the authenticated desktop's actual TCP peer. Retain the saved
    /// SSH identity under the configured Mac name, including on fallback.
    /// Call only for direct sessions. A tunnel peer is a local forwarder.
    pub fn start_for_peer(
        host: &str,
        peer: SocketAddr,
        username: &str,
        password: Option<&str>,
        on_status: impl Fn(Status) + Send + 'static,
    ) -> io::Result<Self> {
        Self::start_at(host, peer.port(), Some(peer), username, password, on_status)
    }

    fn start_at(
        host: &str,
        port: u16,
        peer: Option<SocketAddr>,
        username: &str,
        password: Option<&str>,
        on_status: impl Fn(Status) + Send + 'static,
    ) -> io::Result<Self> {
        let host = host.trim_end_matches('.').to_ascii_lowercase();
        let destination = Destination { host, port, peer };
        let username = username.to_owned();
        let password = password.map(|value| Zeroizing::new(value.to_owned()));
        let (stop, stopped) = mpsc::channel();
        thread::Builder::new()
            .name("studio-display-lease".into())
            .spawn(move || {
                let mut last_status = None;
                let mut report = |status| {
                    if last_status != Some(status) {
                        last_status = Some(status);
                        on_status(status);
                    }
                };
                while active(&stopped) {
                    let result = run(
                        &destination,
                        &username,
                        password.as_ref().map(|s| s.as_str()),
                        &stopped,
                        &mut report,
                    );
                    let Err(failure) = result else { break };
                    if !active(&stopped) {
                        break;
                    }
                    report(Status::Failed(failure));
                    if !matches!(failure, Failure::Connection | Failure::Assertion)
                        || stopped.recv_timeout(Duration::from_secs(30))
                            != Err(mpsc::RecvTimeoutError::Timeout)
                    {
                        break;
                    }
                }
            })?;
        Ok(Self { stop })
    }
}

impl Drop for KeepAwake {
    fn drop(&mut self) {
        let _ = self.stop.send(());
    }
}

fn active(stopped: &Receiver<()>) -> bool {
    // Cancellation is sent at drop, which also disconnects the sender.
    matches!(stopped.try_recv(), Err(TryRecvError::Empty))
}

fn run(
    destination: &Destination,
    username: &str,
    password: Option<&str>,
    stopped: &Receiver<()>,
    on_status: &mut impl FnMut(Status),
) -> Result<(), Failure> {
    let stream = if let Some(peer) = destination.peer {
        TcpStream::connect_timeout(&peer, Duration::from_secs(2))
    } else {
        connect(&destination.host, destination.port, stopped)
    }
    .map_err(|_| Failure::Connection)?;
    let mut session = Session::new().map_err(|_| Failure::Connection)?;
    session.set_tcp_stream(stream);
    session.set_timeout(5_000);
    // Keep host authentication on modern signature algorithms.
    session
        .method_pref(
            MethodType::HostKey,
            "ecdsa-sha2-nistp256,ecdsa-sha2-nistp384,ecdsa-sha2-nistp521,rsa-sha2-512,rsa-sha2-256",
        )
        .map_err(|_| Failure::Connection)?;
    session.handshake().map_err(|_| Failure::Connection)?;
    if !active(stopped) {
        return Ok(());
    }
    pin_host(&session, &destination.host, destination.port).map_err(|_| Failure::HostKey)?;
    if !active(stopped) {
        return Ok(());
    }
    authenticate(&session, username, password, stopped)?;
    if !active(stopped) {
        return Ok(());
    }
    let mut channel = session.channel_session().map_err(|_| Failure::Assertion)?;
    channel
        .handle_extended_data(ExtendedData::Ignore)
        .map_err(|_| Failure::Assertion)?;
    channel.exec(REMOTE_LEASE).map_err(|_| Failure::Assertion)?;
    let result = maintain(&mut channel, stopped, on_status);
    session.set_timeout(1_000);
    if channel.send_eof().is_ok() {
        // Give the remote shell a chance to run its EOF cleanup before closing.
        let _ = channel.wait_eof();
    }
    let _ = channel.close();
    result
}

fn connect(host: &str, port: u16, stopped: &Receiver<()>) -> io::Result<TcpStream> {
    let deadline = Instant::now() + Duration::from_secs(7);
    let cancelled = || !active(stopped);
    if ard_links::is_local_name(host) {
        return ard_links::connect_local(host, port, None, deadline, cancelled);
    }
    for address in ard_links::resolve_host(host, port, deadline, cancelled)? {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() || cancelled() {
            break;
        }
        let ip = address.ip();
        if ip.is_unspecified()
            || ip.is_multicast()
            || ip == IpAddr::V4(std::net::Ipv4Addr::BROADCAST)
        {
            continue;
        }
        if let Ok(stream) =
            TcpStream::connect_timeout(&address, remaining.min(Duration::from_secs(2)))
        {
            return Ok(stream);
        }
    }
    Err(io::ErrorKind::NotConnected.into())
}

fn pin_host(session: &Session, host: &str, port: u16) -> io::Result<()> {
    let fingerprint = session
        .host_key_hash(HashType::Sha256)
        .and_then(|hash| hash.try_into().ok())
        .ok_or(io::ErrorKind::InvalidData)?;
    HostIdentity::for_ssh_endpoint(host, port)?.verify_ssh_key(fingerprint)
}

fn authenticate(
    session: &Session,
    username: &str,
    password: Option<&str>,
    stopped: &Receiver<()>,
) -> Result<(), Failure> {
    if let Some(password) = password.filter(|password| !password.is_empty()) {
        let methods = session
            .auth_methods(username)
            .map_err(|_| Failure::Authentication)?;
        if session.authenticated() {
            return Ok(());
        }
        if !active(stopped) {
            return Err(Failure::Authentication);
        }
        let mut methods = methods.split(',');
        if methods.clone().any(|method| method == "password") {
            return session
                .userauth_password(username, password)
                .map_err(|_| Failure::Authentication);
        }
        if methods.any(|method| method == "keyboard-interactive") {
            return session
                .userauth_keyboard_interactive(username, &mut PasswordPrompt(Some(password)))
                .map_err(|_| Failure::Authentication);
        }
    }
    if session.userauth_agent(username).is_ok() {
        return Ok(());
    }
    if active(stopped)
        && let Some(home) = std::env::var_os("USERPROFILE")
    {
        let key = PathBuf::from(home).join(".ssh").join("id_rsa");
        if key.is_file()
            && session
                .userauth_pubkey_file(username, None, &key, None)
                .is_ok()
        {
            return Ok(());
        }
    }
    Err(Failure::Authentication)
}

struct PasswordPrompt<'a>(Option<&'a str>);

impl KeyboardInteractivePrompt for PasswordPrompt<'_> {
    fn prompt(&mut self, _: &str, _: &str, prompts: &[Prompt<'_>]) -> Vec<String> {
        match prompts {
            [prompt] if !prompt.echo && prompt.text.trim().eq_ignore_ascii_case("password:") => {
                vec![self.0.take().unwrap_or_default().to_owned()]
            }
            _ => vec![String::new(); prompts.len()],
        }
    }
}

fn maintain(
    channel: &mut Channel,
    stopped: &Receiver<()>,
    on_status: &mut impl FnMut(Status),
) -> Result<(), Failure> {
    let mut first = true;
    while active(stopped) {
        channel
            .write_all(b"renew\n")
            .map_err(|_| Failure::Assertion)?;
        let mut ack = [0];
        channel
            .read_exact(&mut ack)
            .map_err(|_| Failure::Assertion)?;
        if ack != *b"." {
            return Err(Failure::Assertion);
        }
        if first && active(stopped) {
            first = false;
            on_status(Status::Active);
        }
        if !matches!(
            stopped.recv_timeout(RENEWAL_INTERVAL),
            Err(mpsc::RecvTimeoutError::Timeout)
        ) {
            break;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    // A disposable loopback SSH server implements the renew/ack wire protocol.
    #[test]
    #[ignore = "requires a disposable SSH fixture on 127.0.0.1 and isolated LOCALAPPDATA"]
    fn loopback_ssh_fixture() {
        let port = std::env::var("PERCH_AWAKE_TEST_PORT")
            .unwrap()
            .parse()
            .unwrap();
        let case = std::env::var("PERCH_AWAKE_TEST_OUTCOME").unwrap_or_default();
        let outcome = match case.as_str() {
            "host-key" => Status::Failed(Failure::HostKey),
            "authentication" => Status::Failed(Failure::Authentication),
            _ => Status::Active,
        };
        let (send, receive) = mpsc::channel();
        let report = move |status| {
            let _ = send.send(status);
        };
        let lease = if std::env::var_os("PERCH_AWAKE_TEST_PEER").is_some() {
            // .invalid cannot resolve. Only the transport peer reaches the
            // fixture, while the original name must own its SSH pin.
            KeepAwake::start_for_peer(
                "configured.invalid",
                SocketAddr::from(([127, 0, 0, 1], port)),
                "fixture",
                Some("fixture-password"),
                report,
            )
        } else {
            KeepAwake::start(
                "127.0.0.1",
                port,
                "fixture",
                Some("fixture-password"),
                report,
            )
        }
        .unwrap();
        if case == "recover" {
            assert_eq!(
                receive.recv_timeout(Duration::from_secs(18)).unwrap(),
                Status::Failed(Failure::Assertion)
            );
        }
        assert_eq!(
            receive.recv_timeout(Duration::from_secs(45)).unwrap(),
            outcome
        );
        if outcome == Status::Active {
            assert_eq!(
                receive.recv_timeout(RENEWAL_INTERVAL + Duration::from_secs(1)),
                Err(mpsc::RecvTimeoutError::Timeout)
            );
        }
        drop(lease);
        assert_eq!(
            receive.recv_timeout(Duration::from_secs(6)),
            Err(mpsc::RecvTimeoutError::Disconnected)
        );
    }
}
