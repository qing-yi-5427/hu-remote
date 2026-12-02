use axum::serve::ListenerExt;
use axum::{
    Router,
    body::Body,
    extract::{
        Path, Query, Request, State, WebSocketUpgrade,
        ws::{CloseFrame, Message, WebSocket},
    },
    http::{HeaderMap, Method, StatusCode, header},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use bytes::{BufMut, Bytes, BytesMut};
use futures_util::{SinkExt, StreamExt};
use rust_embed::RustEmbed;
use socket2::{Domain, Protocol, Socket, Type};
use std::{
    io,
    net::{IpAddr, SocketAddr},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream, UdpSocket},
    sync::{OnceCell, Semaphore},
};

use crate::srtp::{self, MediaReceiver};

#[derive(RustEmbed)]
#[folder = "../../vendor/viewer/"]
#[exclude = "**/sources/**"]
#[exclude = "tools/**"]
#[exclude = "ard/tests/**"]
#[exclude = "licenses/upstream-texts.json"]
pub(crate) struct Assets;

#[derive(Clone)]
pub(crate) enum Target {
    Fixed(SocketAddr),
    LocalName {
        host: String,
        port: u16,
        discovered: Option<IpAddr>,
    },
}

struct CancelAddressLookup(Arc<AtomicBool>);

impl Drop for CancelAddressLookup {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Release);
    }
}

impl Target {
    async fn connect(&self) -> io::Result<TcpStream> {
        let deadline = Duration::from_secs(10);
        let end = Instant::now() + deadline;
        tokio::time::timeout(deadline, async {
            match self {
                Self::Fixed(address) => TcpStream::connect(address).await,
                Self::LocalName {
                    host,
                    port,
                    discovered,
                } => {
                    let (host, port, discovered) = (host.clone(), *port, *discovered);
                    let cancel = CancelAddressLookup(Arc::new(AtomicBool::new(false)));
                    let cancelled = Arc::clone(&cancel.0);
                    let stream = tokio::task::spawn_blocking(move || {
                        ard_links::connect_local(&host, port, discovered, end, || {
                            cancelled.load(Ordering::Acquire)
                        })
                    })
                    .await
                    .map_err(io::Error::other)??;
                    stream.set_nonblocking(true)?;
                    TcpStream::from_std(stream)
                }
            }
        })
        .await?
    }
}

struct WirePeer(Arc<Mutex<Option<SocketAddr>>>);

impl Drop for WirePeer {
    fn drop(&mut self) {
        *self.0.lock().unwrap() = None;
    }
}

#[derive(Clone)]
struct Session {
    target: Target,
    identity: Option<ard_core::identity::HostIdentity>,
    peer: Arc<Mutex<Option<SocketAddr>>>,
    authority: String,
    origin: String,
    wire: Arc<Semaphore>,
    media: Arc<Semaphore>,
    decoders: Arc<Semaphore>,
    hevc_available: Arc<OnceCell<bool>>,
    allow_media: bool,
    allow_clipboard: bool,
    images: Arc<std::sync::Mutex<crate::image_clipboard::Images>>,
    hevc_shared: crate::hevc_shared::Broker,
    hevc_gpu: Option<GpuRelay>,
}

#[derive(Clone)]
struct GpuRelay {
    window: Arc<crate::hevc::gpu::WindowSurface>,
    slots: Arc<Semaphore>,
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct HevcGpuQuery {
    gpu: u8,
    width: u16,
    height: u16,
    stripes: u8,
    #[serde(default)]
    wide: u8,
}

pub async fn start(
    target: Target,
    identity: Option<ard_core::identity::HostIdentity>,
    allow_media: bool,
    allow_clipboard: bool,
    clipboard_owner: isize,
    hevc_shared: crate::hevc_shared::Broker,
    hevc_gpu: Option<Arc<crate::hevc::gpu::WindowSurface>>,
) -> io::Result<String> {
    let listener = TcpListener::bind(("127.0.0.1", 0)).await?;
    let authority = listener.local_addr()?.to_string();
    let origin = format!("http://{authority}");
    let prefix = format!("/{}", uuid::Uuid::new_v4().simple());
    let state = Session {
        target,
        identity,
        peer: Arc::new(Mutex::new(None)),
        authority,
        origin: origin.clone(),
        wire: Arc::new(Semaphore::new(1)),
        media: Arc::new(Semaphore::new(1)),
        decoders: Arc::new(Semaphore::new(16)),
        hevc_available: Arc::new(OnceCell::new()),
        allow_media,
        allow_clipboard,
        hevc_shared,
        hevc_gpu: hevc_gpu.map(|window| GpuRelay {
            window,
            // The previous picture can remain visible until its replacement commits.
            slots: Arc::new(Semaphore::new(2)),
        }),
        images: Arc::new(std::sync::Mutex::new(crate::image_clipboard::Images::new(
            clipboard_owner,
        ))),
    };
    let routes = Router::new()
        .route("/wire", get(wire))
        .route(
            "/host-identity",
            post(host_identity).layer(axum::extract::DefaultBodyLimit::max(8192)),
        )
        .route("/media", get(media))
        .route("/avc", get(decode_avc))
        .route("/hevc", get(decode_hevc))
        .route(
            "/clipboard-image",
            post(clipboard_image).layer(axum::extract::DefaultBodyLimit::max(8 * 1024 * 1024)),
        )
        .route("/{*asset}", get(asset))
        .with_state(state.clone());
    let router = Router::new()
        .nest(&prefix, routes)
        .layer(middleware::from_fn_with_state(state, gate));
    tokio::spawn(async move {
        let _ = axum::serve(
            listener.tap_io(|stream| {
                let _ = stream.set_nodelay(true);
            }),
            router,
        )
        .await;
    });
    Ok(format!("{origin}{prefix}/"))
}
async fn gate(State(s): State<Session>, req: Request, next: Next) -> Response {
    if req
        .headers()
        .get(header::HOST)
        .and_then(|h| h.to_str().ok())
        != Some(&s.authority)
    {
        return StatusCode::NOT_FOUND.into_response();
    }
    let mut response = next.run(req).await;
    let h = response.headers_mut();
    h.insert(header::REFERRER_POLICY, "no-referrer".parse().unwrap());
    h.insert(header::CACHE_CONTROL, "no-store".parse().unwrap());
    h.insert(header::X_CONTENT_TYPE_OPTIONS, "nosniff".parse().unwrap());
    h.insert(header::CONTENT_SECURITY_POLICY,format!("default-src 'self'; script-src 'self' 'unsafe-inline' 'wasm-unsafe-eval' blob:; style-src 'self' 'unsafe-inline'; img-src 'self' data: blob:; connect-src 'self' ws://{}; worker-src 'self' blob:; media-src 'self' blob:; frame-ancestors 'none'; object-src 'none'; base-uri 'none'; form-action 'none'",s.authority).parse().unwrap());
    response
}
async fn decode_avc(
    State(s): State<Session>,
    headers: HeaderMap,
    ws: WebSocketUpgrade,
) -> Response {
    if !s.allow_media || !same_origin(&s, &headers) {
        return StatusCode::FORBIDDEN.into_response();
    }
    let Ok(permit) = s.decoders.try_acquire_owned() else {
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    };
    ws.max_message_size(8 << 20)
        .on_upgrade(move |ws| async move {
            let _permit = permit;
            crate::avc::serve(ws).await
        })
        .into_response()
}

async fn probe_hevc() -> bool {
    use std::process::Stdio;
    if std::env::var_os("HU_REMOTE_DISABLE_NVDEC").is_some() {
        return false;
    }
    let Ok(executable) = std::env::current_exe() else {
        return false;
    };
    // Driver initialization can terminate the calling process on a faulty
    // adapter. Probe once per viewer, without a Mac address or login channel.
    let mut command = tokio::process::Command::new(executable);
    command
        .args(["--studio", "--probe-hevc"])
        .kill_on_drop(true)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    matches!(tokio::time::timeout(Duration::from_millis(1500), command.status()).await,
        Ok(Ok(status)) if status.success())
}

async fn decode_hevc(
    State(s): State<Session>,
    uri: axum::http::Uri,
    headers: HeaderMap,
    ws: WebSocketUpgrade,
) -> Response {
    if !s.allow_media || !same_origin(&s, &headers) {
        return StatusCode::FORBIDDEN.into_response();
    }
    if !*s.hevc_available.get_or_init(probe_hevc).await {
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    }
    if uri.query() == Some("probe") {
        return ws
            .on_upgrade(|mut ws| async move {
                let _ = ws.send(Message::Text("ready".into())).await;
                let _ = ws.close().await;
            })
            .into_response();
    }
    let (gpu, gpu_permit) = if uri
        .query()
        .is_some_and(|query| query.split('&').any(|field| field.starts_with("gpu=")))
    {
        let Some(relay) = s.hevc_gpu else {
            return StatusCode::FORBIDDEN.into_response();
        };
        let Ok(Query(query)) = Query::<HevcGpuQuery>::try_from_uri(&uri) else {
            return StatusCode::BAD_REQUEST.into_response();
        };
        if query.gpu != 1 || query.wide > 1 {
            return StatusCode::BAD_REQUEST.into_response();
        }
        let Some(target) = crate::hevc::GpuTarget::new(
            relay.window,
            query.width,
            query.height,
            query.stripes,
            query.wide == 1,
        ) else {
            return StatusCode::BAD_REQUEST.into_response();
        };
        let Ok(gpu_permit) = relay.slots.try_acquire_owned() else {
            return StatusCode::SERVICE_UNAVAILABLE.into_response();
        };
        (Some(target), Some(gpu_permit))
    } else {
        (None, None)
    };
    let Ok(permit) = s.decoders.try_acquire_owned() else {
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    };
    let shared = (uri.query() == Some("shared=1")).then(|| s.hevc_shared.open());
    ws.max_message_size(8 << 20)
        .on_upgrade(move |ws| async move {
            let _permit = permit;
            let _gpu_permit = gpu_permit;
            crate::hevc::serve(ws, shared, gpu).await;
        })
        .into_response()
}
async fn asset(Path(path): Path<String>, method: Method) -> Response {
    let name = if path == "package.json" || path.starts_with("app/locale/") {
        format!("noVNC/{path}")
    } else {
        path
    };
    let Some(file) = Assets::get(&name) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let mime = mime_guess::from_path(&name)
        .first_or_octet_stream()
        .to_string();
    let size = file.data.len();
    let body = if method == Method::HEAD {
        Body::empty()
    } else {
        Body::from(Bytes::from_owner(file.data))
    };
    Response::builder()
        .header(header::CONTENT_TYPE, mime)
        .header(header::CONTENT_LENGTH, size)
        .body(body)
        .unwrap()
}
fn same_origin(s: &Session, h: &HeaderMap) -> bool {
    h.get(header::ORIGIN).and_then(|v| v.to_str().ok()) == Some(&s.origin)
}
async fn host_identity(State(s): State<Session>, headers: HeaderMap, bytes: Bytes) -> Response {
    if !same_origin(&s, &headers) {
        return StatusCode::FORBIDDEN.into_response();
    }
    let Some(identity) = s.identity else {
        return StatusCode::NO_CONTENT.into_response();
    };
    if bytes.is_empty() {
        return (StatusCode::FORBIDDEN, ard_core::identity::NO_IDENTITY).into_response();
    }
    match tokio::task::spawn_blocking(move || identity.verify_der(&bytes)).await {
        Ok(Ok(())) => StatusCode::NO_CONTENT.into_response(),
        Ok(Err(err)) => (StatusCode::FORBIDDEN, err.to_string()).into_response(),
        Err(_) => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    }
}
async fn clipboard_image(State(s): State<Session>, headers: HeaderMap, bytes: Bytes) -> Response {
    if !s.allow_clipboard || !same_origin(&s, &headers) {
        return StatusCode::FORBIDDEN.into_response();
    }
    tokio::task::spawn_blocking(move || {
        let Ok(mut images) = s.images.lock() else {
            return StatusCode::SERVICE_UNAVAILABLE.into_response();
        };
        let Some(sequence) = headers
            .get("x-perch-clipboard-sequence")
            .and_then(|value| value.to_str().ok()?.parse::<u32>().ok())
            .filter(|&sequence| sequence != 0)
        else {
            return StatusCode::BAD_REQUEST.into_response();
        };
        if bytes.is_empty() {
            match images.read(sequence) {
                Ok(Some(data)) => ([(header::CONTENT_TYPE, "image/png")], data).into_response(),
                Ok(None) => StatusCode::NO_CONTENT.into_response(),
                Err(status) => status.into_response(),
            }
        } else {
            match images.write(&bytes, sequence) {
                Ok(()) => StatusCode::NO_CONTENT.into_response(),
                Err(status) => status.into_response(),
            }
        }
    })
    .await
    .unwrap_or_else(|_| StatusCode::SERVICE_UNAVAILABLE.into_response())
}
async fn wire(State(s): State<Session>, h: HeaderMap, ws: WebSocketUpgrade) -> Response {
    if !same_origin(&s, &h) {
        return StatusCode::FORBIDDEN.into_response();
    }
    let Ok(slot) = s.wire.try_acquire_owned() else {
        return StatusCode::CONFLICT.into_response();
    };
    ws.protocols(["binary"])
        .max_message_size(32 << 20)
        .on_upgrade(move |ws| async move {
            let _slot = slot;
            let (mut rx, mut tx) = ws.split();
            let dial = s.target.connect();
            tokio::pin!(dial);
            let mut early_input = None;
            let connected = tokio::select! {
                result = &mut dial => result,
                message = async {
                    loop {
                        match tx.next().await {
                            Some(Ok(Message::Binary(data))) => break Some(data),
                            Some(Ok(Message::Ping(_) | Message::Pong(_))) => (),
                            _ => break None,
                        }
                    }
                } => {
                    let Some(data) = message else { return; };
                    early_input = Some(data);
                    dial.await
                }
            };
            let Ok(tcp) = connected else {
                return;
            };
            let Ok(peer) = tcp.peer_addr() else {
                return;
            };
            *s.peer.lock().unwrap() = Some(peer);
            // The wire semaphore prevents another connection from changing
            // the peer while this one is still carrying RFB.
            let _peer = WirePeer(s.peer.clone());
            let _ = tcp.set_nodelay(true);
            let (mut read, mut write) = tcp.into_split();
            let outgoing = async {
                let mut buf = BytesMut::with_capacity(65536);
                loop {
                    buf.reserve(65536);
                    if read.read_buf(&mut buf).await? == 0 {
                        return Ok::<_, io::Error>(());
                    }
                    rx.send(Message::Binary(buf.split().freeze()))
                        .await
                        .map_err(io::Error::other)?;
                }
            };
            let incoming = async {
                if let Some(data) = early_input {
                    write.write_all(&data).await?;
                }
                while let Some(Ok(msg)) = tx.next().await {
                    match msg {
                        Message::Binary(b) => write.write_all(&b).await?,
                        Message::Pong(_) | Message::Ping(_) => {}
                        _ => break,
                    }
                }
                Ok::<_, io::Error>(())
            };
            tokio::select! { _=outgoing=>{}, _=incoming=>{} }
        })
        .into_response()
}

fn bind_media(ip: IpAddr) -> io::Result<[UdpSocket; 2]> {
    if !ip.is_ipv4() {
        return Err(io::Error::other("HP media requires IPv4"));
    }
    let route = std::net::UdpSocket::bind("0.0.0.0:0")?;
    route.connect((ip, 5900))?;
    let local = route.local_addr()?.ip();
    let bind = |port| {
        let s = Socket::new(Domain::IPV4, Type::DGRAM, Some(Protocol::UDP))?;
        s.set_recv_buffer_size(4 << 20)?;
        s.bind(&SocketAddr::new(local, port).into())?;
        s.set_nonblocking(true)?;
        UdpSocket::from_std(s.into())
    };
    Ok([bind(5900)?, bind(5901)?])
}
async fn media(
    State(s): State<Session>,
    uri: axum::http::Uri,
    h: HeaderMap,
    ws: WebSocketUpgrade,
) -> Response {
    if !same_origin(&s, &h) || !s.allow_media {
        return StatusCode::FORBIDDEN.into_response();
    }
    let ws = ws
        .protocols([srtp::SUBPROTOCOL, "ard-media"])
        .max_message_size(65508);
    if uri.query() == Some("probe") {
        let reason = if let Ok(_guard) = s.media.try_acquire() {
            "free"
        } else {
            "busy"
        };
        return ws
            .on_upgrade(move |mut ws| async move {
                let _ = ws
                    .send(Message::Close(Some(CloseFrame {
                        code: 1000,
                        reason: reason.into(),
                    })))
                    .await;
            })
            .into_response();
    }
    let Ok(slot) = s.media.try_acquire_owned() else {
        return StatusCode::CONFLICT.into_response();
    };
    let peer = match &s.target {
        Target::Fixed(address) => Some(*address),
        Target::LocalName { .. } => *s.peer.lock().unwrap(),
    };
    let Some(mac) = peer.map(|address| address.ip()) else {
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    };
    let Ok(udp) = bind_media(mac) else {
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    };
    // Prime return traffic before the Mac sends its one-off codec headers.
    // Waiting for the first periodic receiver report can lose the initial burst
    // on Windows hosts with stateful inbound filtering.
    for (channel, socket) in udp.iter().enumerate() {
        let _ = socket.send_to(&[], (mac, 5900 + channel as u16)).await;
    }
    let native = ws
        .selected_protocol()
        .is_some_and(|protocol| protocol == srtp::SUBPROTOCOL);
    let lifetime = if native {
        s.hevc_gpu
            .as_ref()
            .and_then(|relay| relay.window.begin_media())
    } else {
        None
    };
    ws.on_upgrade(move |ws| async move {
        let _slot = slot;
        let _lifetime = lifetime;
        let _ = relay_media(ws, &udp, mac, native).await;
    })
    .into_response()
}

async fn relay_media(
    ws: WebSocket,
    udp: &[UdpSocket; 2],
    mac: IpAddr,
    native: bool,
) -> io::Result<()> {
    let (mut sink, mut stream) = ws.split();
    let (sender, mut packets) = tokio::sync::mpsc::channel::<BytesMut>(2048);
    let audio = capture_packets(0, &udp[0], mac, sender.clone());
    let video = capture_packets(1, &udp[1], mac, sender);
    let relay = async {
        let mut ports = [5900u16, 5901];
        let mut srtp = MediaReceiver::default();
        loop {
            tokio::select! {
                biased;
                message = stream.next() => {
                    match message {
                        Some(Ok(Message::Binary(b))) if b.len() == 5 && b[0] == 2 => {
                            let announced = [u16::from_be_bytes([b[1], b[2]]), u16::from_be_bytes([b[3], b[4]])];
                            if announced.iter().all(|p| *p >= 1024) {
                                ports = announced;
                                for i in 0..2 { udp[i].send_to(&[], (mac, ports[i])).await?; }
                            }
                        }
                        Some(Ok(Message::Binary(b))) if b.len() > 1 && b[0] < 2 => {
                            let channel = b[0] as usize;
                            udp[channel].send_to(&b[1..], (mac, ports[channel])).await?;
                        }
                        Some(Ok(Message::Binary(b))) if native && b.first() == Some(&srtp::CONFIGURE) => {
                            let epoch = srtp.configure(&b).ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "Invalid media key negotiation"))?;
                            let mut ready = [srtp::READY, 0, 0, 0, 0];
                            ready[1..].copy_from_slice(&epoch.to_be_bytes());
                            sink.send(Message::Binary(Bytes::copy_from_slice(&ready))).await.map_err(io::Error::other)?;
                        }
                        Some(Ok(Message::Binary(b))) if native && b.first() == Some(&srtp::COMMIT) => {
                            if !srtp.commit(&b) { return Err(io::Error::new(io::ErrorKind::InvalidData, "Invalid media stream switch")); }
                        }
                        None | Some(Err(_)) | Some(Ok(Message::Close(_))) => break,
                        _ => ()
                    }
                }
                first = packets.recv() => {
                    let Some(first) = first else { break; };
                    let mut batch = BytesMut::new();
                    for mut packet in std::iter::once(first).chain(std::iter::from_fn(|| packets.try_recv().ok())).take(64) {
                        if !native {
                            sink.feed(Message::Binary(packet.freeze())).await.map_err(io::Error::other)?;
                            continue;
                        }
                        let channel = packet[0];
                        if let Some((epoch, length)) = srtp.open(channel, &mut packet[1..]) {
                            if batch.len() + 7 + length > 65_536 {
                                batch[1..5].copy_from_slice(&srtp.rejected().to_be_bytes());
                                sink.feed(Message::Binary(batch.split().freeze())).await.map_err(io::Error::other)?;
                            }
                            if batch.is_empty() { batch.extend_from_slice(&[srtp::BATCH, 0, 0, 0, 0]); }
                            batch.extend_from_slice(&epoch.to_be_bytes());
                            batch.extend_from_slice(&[channel]);
                            batch.extend_from_slice(&(length as u16).to_be_bytes());
                            batch.extend_from_slice(&packet[1..1 + length]);
                        }
                    }
                    if !batch.is_empty() {
                        batch[1..5].copy_from_slice(&srtp.rejected().to_be_bytes());
                        sink.feed(Message::Binary(batch.freeze())).await.map_err(io::Error::other)?;
                    }
                    sink.flush().await.map_err(io::Error::other)?;
                }
            }
        }
        Ok::<_, io::Error>(())
    };
    tokio::select! { r=relay=>r, r=audio=>r, r=video=>r }
}

async fn capture_packets(
    index: u8,
    socket: &UdpSocket,
    mac: IpAddr,
    sender: tokio::sync::mpsc::Sender<BytesMut>,
) -> io::Result<()> {
    const DATAGRAM: usize = u16::MAX as usize;
    const ARENA_BYTES: usize = 4 * (DATAGRAM + 1);
    // Split the initialized packet off in place. A burst shares one allocation
    // until the writer has sent or authenticated its packets.
    let mut arena = BytesMut::with_capacity(ARENA_BYTES);
    loop {
        if !arena.try_reclaim(DATAGRAM + 1) {
            // reserve() on a shared tail allocates only the minimum, which
            // would put the next packet back on the allocation path.
            arena = BytesMut::with_capacity(ARENA_BYTES);
        }
        arena.extend_from_slice(&[index]);
        let (len, addr) = socket
            .recv_buf_from(&mut (&mut arena).limit(DATAGRAM))
            .await?;
        if len == 0 || addr.ip() != mac {
            arena.clear();
            continue;
        }
        if sender.send(arena.split()).await.is_err() {
            return Ok(());
        }
    }
}

#[cfg(test)]
mod capture_tests {
    use super::*;

    #[tokio::test]
    async fn udp_capture_splits_exact_lengths_and_ignores_empty_packets() {
        let socket = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let address = socket.local_addr().unwrap();
        let source = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let (tx, mut rx) = tokio::sync::mpsc::channel(4);
        let task = tokio::spawn(async move { capture_packets(1, &socket, address.ip(), tx).await });
        for packet in [&[4, 5, 6][..], &[], &[8][..]] {
            source.send_to(packet, address).await.unwrap();
        }
        let (first, second) = tokio::time::timeout(Duration::from_secs(2), async {
            (rx.recv().await.unwrap(), rx.recv().await.unwrap())
        })
        .await
        .unwrap();
        // The first allocation is still held while later packets land.
        assert_eq!(&first[..], &[1, 4, 5, 6]);
        assert_eq!(&second[..], &[1, 8]);
        task.abort();
    }
}
