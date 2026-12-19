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
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream, UdpSocket},
    sync::{OnceCell, Semaphore, oneshot},
};

use crate::srtp::{self, MediaReceiver};

mod media_ring;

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
    Direct {
        fallback: Option<(String, u16)>,
        wake: Option<String>,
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
        let Self::Direct {
            host,
            port,
            discovered,
            fallback,
            wake,
        } = self
        else {
            let Self::Fixed(addr) = self else {
                unreachable!()
            };
            return tokio::time::timeout(Duration::from_secs(10), TcpStream::connect(addr)).await?;
        };
        let try_main = || dial(host, *port, *discovered);
        let mut primary = try_main().await;
        if primary.is_err()
            && let Some(mac) = wake
            && ard_links::wake(mac).is_ok()
        {
            tokio::time::sleep(Duration::from_millis(800)).await;
            primary = try_main().await;
        }
        match (primary, fallback) {
            (Err(_), Some((name, port))) => dial(name, *port, None).await,
            (result, _) => result,
        }
    }
}

// Only try another endpoint before any protocol or authentication data is sent.
async fn dial(host: &str, port: u16, discovered: Option<IpAddr>) -> io::Result<TcpStream> {
    let end = Instant::now() + Duration::from_secs(9);
    let host = host.to_owned();
    let cancel = CancelAddressLookup(Arc::new(AtomicBool::new(false)));
    let stop = cancel.0.clone();
    let worker = tokio::task::spawn_blocking(move || {
        let cancelled = || stop.load(Ordering::Acquire);
        if ard_links::is_local_name(&host) {
            return ard_links::connect_local(&host, port, discovered, end, cancelled);
        }
        let mut addresses = ard_links::resolve_host(&host, port, end, cancelled)?;
        addresses.sort_by_key(SocketAddr::is_ipv6);
        let mut last = io::Error::from(io::ErrorKind::NotFound);
        for addr in addresses.into_iter().take(8) {
            let left = end.saturating_duration_since(Instant::now());
            if cancelled() || left.is_zero() {
                break;
            }
            match std::net::TcpStream::connect_timeout(&addr, left.min(Duration::from_secs(3))) {
                Ok(stream) => return Ok(stream),
                Err(err) => last = err,
            }
        }
        Err(last)
    });
    let stream = tokio::time::timeout(Duration::from_secs(10), worker)
        .await?
        .map_err(io::Error::other)??;
    stream.set_nonblocking(true)?;
    TcpStream::from_std(stream)
}

pub(crate) enum MediaMode {
    Disabled,
    Available,
    AutoStart { probe_hevc: bool },
}

// A user-initiated direct connection can resolve the Mac and open TCP while
// WebView2 loads. Only the first authorized /wire upgrade may take the socket.
// No RFB bytes, credentials, or media peer are supplied before that upgrade.
struct WireTarget {
    target: Target,
    initial: Mutex<Option<oneshot::Receiver<io::Result<TcpStream>>>>,
}

impl WireTarget {
    fn new(target: Target, preconnect: bool, lifetime: Duration) -> Arc<Self> {
        let route = Arc::new(Self {
            target,
            initial: Mutex::new(None),
        });
        if preconnect && !matches!(route.target, Target::Direct { wake: Some(_), .. }) {
            let (mut send, receive) = oneshot::channel();
            *route.initial.lock().unwrap() = Some(receive);
            let target = route.target.clone();
            let owner = Arc::downgrade(&route);
            tokio::spawn(async move {
                let result = tokio::select! {
                    _ = send.closed() => return,
                    result = target.connect() => result,
                };
                if send.send(result).is_ok() {
                    // A slow or abandoned navigation must not pin a remote
                    // connection. Never time out a socket already claimed.
                    tokio::time::sleep(lifetime).await;
                    if let Some(route) = owner.upgrade() {
                        route.initial.lock().unwrap().take();
                    }
                }
            });
        }
        route
    }

    async fn connect(&self) -> io::Result<TcpStream> {
        let initial = self.initial.lock().unwrap().take();
        if let Some(receive) = initial
            && let Ok(result) = receive.await
        {
            return result;
        }
        // Reconnects always use a fresh lookup, including after expiry.
        self.target.connect().await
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
    connection: Arc<WireTarget>,
    identity: Option<ard_core::identity::HostIdentity>,
    peer: Arc<Mutex<Option<SocketAddr>>>,
    authority: String,
    origin: String,
    wire: Arc<Semaphore>,
    media: Arc<Semaphore>,
    timing: Arc<RelayTiming>,
    decoders: Arc<Semaphore>,
    hevc_available: Arc<OnceCell<bool>>,
    avc_available: Arc<OnceCell<bool>>,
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
struct GpuQuery {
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
    media_mode: MediaMode,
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
        connection: WireTarget::new(
            target,
            matches!(media_mode, MediaMode::AutoStart { .. }),
            Duration::from_secs(3),
        ),
        identity,
        peer: Arc::new(Mutex::new(None)),
        authority,
        origin: origin.clone(),
        wire: Arc::new(Semaphore::new(1)),
        media: Arc::new(Semaphore::new(1)),
        timing: Default::default(),
        decoders: Arc::new(Semaphore::new(16)),
        hevc_available: Arc::new(OnceCell::new()),
        avc_available: Arc::new(OnceCell::new()),
        allow_media: !matches!(media_mode, MediaMode::Disabled),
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
    if matches!(media_mode, MediaMode::AutoStart { probe_hevc: true }) {
        preflight_hevc(state.hevc_available.clone());
    }
    let routes = Router::new()
        .route("/wire", get(wire))
        .route(
            "/host-identity",
            post(host_identity).layer(axum::extract::DefaultBodyLimit::max(8192)),
        )
        .route("/media", get(media))
        .route("/media-stats", post(media_stats))
        .route("/avc", get(decode_avc))
        .route("/avc-gpu", get(decode_native))
        .route("/hevc", get(decode_native))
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
// The direct launcher, manual page navigation and decoder endpoint all
// share the result of one isolated driver check per viewer.
fn preflight_hevc(available: Arc<OnceCell<bool>>) {
    tokio::spawn(async move {
        available
            .get_or_init(|| probe_nvdec(crate::hevc::NativeFormat::Hevc444))
            .await;
    });
}

fn needs_hevc_probe(query: &str) -> bool {
    let mut high_performance = false;
    for (key, value) in url::form_urlencoded::parse(query.as_bytes()) {
        match key.as_ref() {
            "ardSessionType" => high_performance = value == "highperf",
            "ardVideoCodec" if value.eq_ignore_ascii_case("h264") => return false,
            _ => {}
        }
    }
    high_performance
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
    let preflight = s.allow_media
        && req.method() == Method::GET
        && req.uri().path().ends_with("/ard.html")
        && !s.hevc_available.initialized()
        && req.uri().query().is_some_and(needs_hevc_probe);
    let mut response = next.run(req).await;
    if preflight && response.status().is_success() {
        preflight_hevc(s.hevc_available);
    }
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

async fn probe_nvdec(kind: crate::hevc::NativeFormat) -> bool {
    use std::process::Stdio;
    if std::env::var_os("HU_REMOTE_DISABLE_NVDEC").is_some() {
        return false;
    }
    let Ok(executable) = std::env::current_exe() else {
        return false;
    };
    // Driver initialization can terminate the calling process on a faulty
    // adapter. Probe each requested format once per viewer, without a Mac
    // address or login channel. AVC never requires HEVC support.
    let mut command = tokio::process::Command::new(executable);
    command
        .args(["--studio", kind.probe_arg()])
        .kill_on_drop(true)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    // AVC is opportunistic. Keep the longer cold-start window for HEVC.
    let timeout = match kind {
        crate::hevc::NativeFormat::Hevc444 => Duration::from_secs(7),
        crate::hevc::NativeFormat::Avc420 => Duration::from_millis(650),
    };
    matches!(
        tokio::time::timeout(timeout, command.status()).await,
        Ok(Ok(status)) if status.success()
    )
}

async fn decode_native(
    State(s): State<Session>,
    uri: axum::http::Uri,
    headers: HeaderMap,
    ws: WebSocketUpgrade,
) -> Response {
    if !s.allow_media || !same_origin(&s, &headers) {
        return StatusCode::FORBIDDEN.into_response();
    }
    use crate::hevc::NativeFormat;
    let avc = uri.path().ends_with("/avc-gpu");
    let (kind, available) = if avc {
        (NativeFormat::Avc420, &s.avc_available)
    } else {
        (NativeFormat::Hevc444, &s.hevc_available)
    };
    if !avc && uri.query() == Some("probe") {
        if !*available.get_or_init(|| probe_nvdec(kind)).await {
            return StatusCode::SERVICE_UNAVAILABLE.into_response();
        }
        return ws
            .on_upgrade(|mut ws| async move {
                let _ = ws.send(Message::Text("ready".into())).await;
                let _ = ws.close().await;
            })
            .into_response();
    }
    let (gpu, gpu_permit) = if avc
        || uri
            .query()
            .is_some_and(|query| query.split('&').any(|field| field.starts_with("gpu=")))
    {
        let Some(relay) = s.hevc_gpu else {
            return StatusCode::FORBIDDEN.into_response();
        };
        let Ok(Query(query)) = Query::<GpuQuery>::try_from_uri(&uri) else {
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
            kind,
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
    if !*available.get_or_init(|| probe_nvdec(kind)).await {
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    }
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
            let explicit = headers
                .get("x-perch-clipboard-paste")
                .is_some_and(|v| v == "1");
            match images.read(sequence, explicit) {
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
            let dial = s.connection.connect();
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
                // Only a direct TCP dial, before any RFB handshake. Never
                // infer retryability from a generic WebSocket close.
                // Both numeric IPs (Fixed) and resolved hosts have a
                // direct host identity. SSH uses Fixed without one.
                if s.identity.is_some() {
                    let _ = rx
                        .send(Message::Close(Some(CloseFrame {
                            code: 4101,
                            reason: "dial".into(),
                        })))
                        .await;
                }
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
// A burst of receiver reports shares a socket with the stream. Limit
// consecutive commands only when media is already waiting, so the biased
// select cannot starve a queued picture while draining a busy WebView.
const CONTROL_BURST: u8 = 16;
const MEDIA_BATCH: usize = 64;
// Both UDP readers and the WebSocket writer run in the same task. Leave
// enough of a turn for audio and video even after a long scheduling gap.
const RECEIVE_BURST: usize = MEDIA_BATCH / 2;

fn service_control(consecutive: u8, waiting: bool) -> bool {
    consecutive < CONTROL_BURST || !waiting
}

// An isolated error can relate to an earlier UDP probe. Retry the receive
// without replaying a datagram. Persistent and unrelated errors still end it.
fn retry_receive(error: &io::Error, consecutive: u8) -> bool {
    consecutive < 3
        && matches!(
            error.kind(),
            io::ErrorKind::ConnectionReset
                | io::ErrorKind::ConnectionRefused
                | io::ErrorKind::Interrupted
        )
}

#[derive(Default)]
struct RelayTiming {
    queued: [AtomicU64; 2],
    wait_us: AtomicU64,
    batch_us: AtomicU64,
    flush_us: AtomicU64,
    queued_peak: AtomicU64,
    resume_us: AtomicU64,
    control_yields: AtomicU64,
    feedback_messages: AtomicU64,
    feedback_reports: AtomicU64,
    shared_batches: AtomicU64,
    shared_bytes: AtomicU64,
    inline_bytes: AtomicU64,
    busy_bytes: AtomicU64,
    receive_retries: AtomicU64,
    last_failure: Mutex<Option<(io::ErrorKind, Option<i32>)>>,
}
async fn media_stats(State(s): State<Session>, headers: HeaderMap) -> Response {
    if !same_origin(&s, &headers) || !s.allow_media {
        return StatusCode::FORBIDDEN.into_response();
    }
    let m = &s.timing;
    let failure = m.last_failure.lock().ok().and_then(|v| *v);
    axum::Json(serde_json::json!({
        "audioPending":m.queued[0].load(Ordering::Relaxed),
        "videoPending":m.queued[1].load(Ordering::Relaxed),
        "peakWaitUs":m.wait_us.load(Ordering::Relaxed),
        "peakBatchUs":m.batch_us.load(Ordering::Relaxed),
        "peakFlushUs":m.flush_us.load(Ordering::Relaxed),
        "peakQueuedPackets":m.queued_peak.load(Ordering::Relaxed),
        "peakResumeUs":m.resume_us.load(Ordering::Relaxed),
        "controlYields":m.control_yields.load(Ordering::Relaxed),
        "feedbackMessages":m.feedback_messages.load(Ordering::Relaxed),
        "feedbackReports":m.feedback_reports.load(Ordering::Relaxed),
        "sharedBatches":m.shared_batches.load(Ordering::Relaxed),
        "sharedBytes":m.shared_bytes.load(Ordering::Relaxed),
        "inlineBytes":m.inline_bytes.load(Ordering::Relaxed),
        "busyBytes":m.busy_bytes.load(Ordering::Relaxed),
        "receiveRetries":m.receive_retries.load(Ordering::Relaxed),
        "lastFailure":failure.map(|(kind,os)| serde_json::json!({"kind": format!("{kind:?}"), "os": os})),
    }))
    .into_response()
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
    let peer = match &s.connection.target {
        Target::Fixed(address) => Some(*address),
        Target::Direct { .. } => *s.peer.lock().unwrap(),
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
    let ring = native.then(|| media_ring::MediaRing::new(s.hevc_shared.open_media()));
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
        let m = &s.timing;
        m.batch_us.store(0, Ordering::Relaxed);
        m.flush_us.store(0, Ordering::Relaxed);
        m.queued_peak.store(0, Ordering::Relaxed);
        m.resume_us.store(0, Ordering::Relaxed);
        m.wait_us.store(0, Ordering::Relaxed);
        m.control_yields.store(0, Ordering::Relaxed);
        m.feedback_messages.store(0, Ordering::Relaxed);
        m.feedback_reports.store(0, Ordering::Relaxed);
        m.shared_batches.store(0, Ordering::Relaxed);
        m.shared_bytes.store(0, Ordering::Relaxed);
        m.inline_bytes.store(0, Ordering::Relaxed);
        m.busy_bytes.store(0, Ordering::Relaxed);
        m.receive_retries.store(0, Ordering::Relaxed);
        if let Err(error) = relay_media(ws, &udp, mac, ring, m).await
            && let Ok(mut failure) = m.last_failure.lock()
        {
            // Keep the last fault across a successful local bridge restart.
            *failure = Some((error.kind(), error.raw_os_error()));
        }
        for queue in &m.queued {
            queue.store(0, Ordering::Relaxed);
        }
    })
    .into_response()
}

fn media_batch(
    batch: &mut BytesMut,
    rejected: u32,
    ring: &mut Option<media_ring::MediaRing>,
    timing: &RelayTiming,
) -> Message {
    batch[1..5].copy_from_slice(&rejected.to_be_bytes());
    let length = batch.len() as u64;
    if let Some(description) = ring.as_mut().and_then(|r| r.describe(batch)) {
        timing.shared_batches.fetch_add(1, Ordering::Relaxed);
        timing.shared_bytes.fetch_add(length, Ordering::Relaxed);
        batch.clear();
        Message::Binary(description)
    } else {
        if ring.as_ref().is_some_and(|r| r.busy(batch.len())) {
            timing.busy_bytes.fetch_add(length, Ordering::Relaxed);
        }
        timing.inline_bytes.fetch_add(length, Ordering::Relaxed);
        Message::Binary(batch.split().freeze())
    }
}

async fn relay_media(
    ws: WebSocket,
    udp: &[UdpSocket; 2],
    mac: IpAddr,
    mut ring: Option<media_ring::MediaRing>,
    timing: &RelayTiming,
) -> io::Result<()> {
    let native = ring.is_some();
    let (mut sink, mut stream) = ws.split();
    if let Some(ring) = &ring {
        sink.send(Message::Text(ring.offer().into()))
            .await
            .map_err(io::Error::other)?;
    }
    let (sender, mut packets) = tokio::sync::mpsc::channel::<(Instant, BytesMut)>(2048);
    let audio = capture_packets(0, &udp[0], mac, sender.clone(), timing);
    let video = capture_packets(1, &udp[1], mac, sender, timing);
    let relay = async {
        let mut ports = [5900u16, 5901];
        let mut srtp = MediaReceiver::default();
        let mut feedback = [0; srtp::FEEDBACK_CAPACITY];
        let mut batch = BytesMut::new();
        let mut ready = Vec::with_capacity(MEDIA_BATCH);
        let mut consecutive = 0u8;
        let mut pending_since = None;
        loop {
            let control = service_control(consecutive, !packets.is_empty());
            tokio::select! {
                biased;
                message = stream.next(), if control => {
                    consecutive = consecutive.saturating_add(1);
                    match message {
                        Some(Ok(Message::Text(text))) if native => {
                            if let Some(ring) = &mut ring { ring.control(text.as_str()); }
                        }
                        Some(Ok(Message::Binary(b))) if native && b.first() == Some(&media_ring::RELEASE) => {
                            if let Some(ring) = &mut ring { ring.release(&b); }
                        }
                        Some(Ok(Message::Binary(b))) if b.len() == 5 && b[0] == 2 => {
                            let announced = [u16::from_be_bytes([b[1], b[2]]), u16::from_be_bytes([b[3], b[4]])];
                            if announced.iter().all(|p| *p >= 1024) {
                                ports = announced;
                                for i in 0..2 { udp[i].send_to(&[], (mac, ports[i])).await?; }
                            }
                        }
                        Some(Ok(Message::Binary(b))) if native && matches!(b.first().copied(), Some(srtp::FEEDBACK | srtp::PICTURE_ACKS)) => {
                            let invalid = || io::Error::new(io::ErrorKind::InvalidData, "Invalid media feedback");
                            let reports = srtp::feedback_records(&b).ok_or_else(invalid)?;
                            consecutive = consecutive.saturating_add((reports.len() - 1) as u8);
                            timing.feedback_messages.fetch_add(1, Ordering::Relaxed);
                            timing.feedback_reports.fetch_add(reports.len() as u64, Ordering::Relaxed);
                            for report in reports {
                                let (channel, length) = srtp.feedback(report, &mut feedback).ok_or_else(invalid)?;
                                udp[channel].send_to(&feedback[..length], (mac, ports[channel])).await?;
                            }
                        }
                        Some(Ok(Message::Binary(b))) if !native && b.len() > 1 && b[0] < 2 => {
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
                        Some(Err(error)) => return Err(io::Error::other(error)),
                        None | Some(Ok(Message::Close(_))) => break,
                        _ => ()
                    }
                    // A ready control stream without any queued packets must
                    // still give both capture loops a chance to run.
                    if consecutive >= CONTROL_BURST && packets.is_empty() {
                        tokio::task::yield_now().await;
                        if packets.is_empty() { consecutive = 0; }
                    }
                }
                // Release queue capacity once per ready burst, never wait for
                // another datagram and give control another turn after it.
                count = packets.recv_many(&mut ready, MEDIA_BATCH) => {
                    if count == 0 { break; }
                    if !control { timing.control_yields.fetch_add(1, Ordering::Relaxed); }
                    consecutive = 0;
                    // Reuse the previous split's allocation once the WebSocket
                    // has flushed it. Never hold a packet to grow a batch.
                    let start=Instant::now();
                    if let Some(previous) = pending_since.take() {
                        timing.resume_us.fetch_max(start.duration_since(previous).as_micros() as u64, Ordering::Relaxed);
                    }
                    timing.queued_peak.fetch_max((count + packets.len()) as u64, Ordering::Relaxed);
                    timing.wait_us.fetch_max(start.duration_since(ready[0].0).as_micros() as u64,Ordering::Relaxed);
                    for (_,mut packet) in ready.drain(..) {
                        timing.queued[packet[0] as usize].fetch_sub(1,Ordering::Relaxed);
                        if !native {
                            sink.feed(Message::Binary(packet.freeze())).await.map_err(io::Error::other)?;
                            continue;
                        }
                        let channel = packet[0];
                        if let Some((epoch, length)) = srtp.open(channel, &mut packet[1..]) {
                            if batch.len() + 7 + length > 65_536 {
                                sink.feed(media_batch(&mut batch, srtp.rejected(), &mut ring, timing)).await.map_err(io::Error::other)?;
                            }
                            if batch.is_empty() {
                                if !batch.try_reclaim(12 + length) {
                                    batch = BytesMut::with_capacity((12 + length).max(8192));
                                }
                                batch.extend_from_slice(&[srtp::BATCH, 0, 0, 0, 0]);
                            }
                            batch.extend_from_slice(&epoch.to_be_bytes());
                            batch.extend_from_slice(&[channel]);
                            batch.extend_from_slice(&(length as u16).to_be_bytes());
                            batch.extend_from_slice(&packet[1..1 + length]);
                        }
                    }
                    if !batch.is_empty() {
                        sink.feed(media_batch(&mut batch, srtp.rejected(), &mut ring, timing)).await.map_err(io::Error::other)?;
                    }
                    let flush = Instant::now();
                    sink.flush().await.map_err(io::Error::other)?;
                    let done = Instant::now();
                    timing.flush_us.fetch_max(done.duration_since(flush).as_micros() as u64, Ordering::Relaxed);
                    timing.batch_us.fetch_max(done.duration_since(start).as_micros() as u64,Ordering::Relaxed);
                    if !packets.is_empty() { pending_since = Some(done); }
                }
            }
        }
        Ok::<_, io::Error>(())
    };
    // The writer must see any pending datagrams before a continuously
    // readable socket consumes the next cooperative scheduling budget.
    let result = tokio::select! {
        biased;
        r = relay => r,
        r = audio => r,
        r = video => r,
    };
    if let Err(error) = &result {
        // Distinguish a rejected message from an interrupted transport.
        let code = match error.kind() {
            io::ErrorKind::InvalidData | io::ErrorKind::InvalidInput => 1008,
            _ => 1011,
        };
        let _ = tokio::time::timeout(
            Duration::from_millis(100),
            sink.send(Message::Close(Some(CloseFrame {
                code,
                reason: "media relay stopped".into(),
            }))),
        )
        .await;
    }
    result
}

async fn capture_packets(
    index: u8,
    socket: &UdpSocket,
    mac: IpAddr,
    sender: tokio::sync::mpsc::Sender<(Instant, BytesMut)>,
    timing: &RelayTiming,
) -> io::Result<()> {
    const DATAGRAM: usize = u16::MAX as usize;
    const ARENA_BYTES: usize = 4 * (DATAGRAM + 1);
    // Split the initialized packet off in place. A burst shares one allocation
    // until the writer has sent or authenticated its packets.
    let mut arena = BytesMut::with_capacity(ARENA_BYTES);
    let mut interruptions = 0;
    let mut burst = 0;
    loop {
        if !arena.try_reclaim(DATAGRAM + 1) {
            // reserve() on a shared tail allocates only the minimum, which
            // would put the next packet back on the allocation path.
            arena = BytesMut::with_capacity(ARENA_BYTES);
        }
        arena.extend_from_slice(&[index]);
        let (len, addr) = match socket
            .recv_buf_from(&mut (&mut arena).limit(DATAGRAM))
            .await
        {
            Ok(value) => value,
            Err(error) if retry_receive(&error, interruptions) => {
                interruptions += 1;
                timing.receive_retries.fetch_add(1, Ordering::Relaxed);
                arena.clear();
                continue;
            }
            Err(error) => return Err(error),
        };
        interruptions = 0;
        if len == 0 || addr.ip() != mac {
            arena.clear();
            continue;
        }
        let packet = (Instant::now(), arena.split());
        let queued = timing.queued[index as usize].fetch_add(1, Ordering::Relaxed) + 1;
        match sender.try_send(packet) {
            Ok(()) => {}
            Err(tokio::sync::mpsc::error::TrySendError::Closed(_)) => return Ok(()),
            Err(tokio::sync::mpsc::error::TrySendError::Full(packet)) => {
                // Preserve ordering and backpressure. Never throw away a
                // reference packet when the local WebSocket is busy.
                if sender.send(packet).await.is_err() {
                    return Ok(());
                }
            }
        }
        burst = if queued == 1 { 1 } else { burst + 1 };
        if burst == RECEIVE_BURST {
            burst = 0;
            tokio::task::yield_now().await;
        }
    }
}

#[cfg(test)]
mod capture_tests {
    use super::*;

    #[tokio::test]
    async fn early_tcp_is_silent_preserves_the_banner_and_is_used_only_once() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let target = Target::Fixed(listener.local_addr().unwrap());
        let route = WireTarget::new(target, true, Duration::from_secs(3));
        let (mut mac, first) = tokio::time::timeout(Duration::from_secs(2), listener.accept())
            .await
            .unwrap()
            .unwrap();
        let mut banner = [0; 12];
        assert_eq!(
            mac.try_read(&mut banner).unwrap_err().kind(),
            io::ErrorKind::WouldBlock
        );
        mac.write_all(b"RFB 003.889\n").await.unwrap();
        let mut live = route.connect().await.unwrap();
        assert_eq!(live.local_addr().unwrap(), first);
        live.read_exact(&mut banner).await.unwrap();
        assert_eq!(&banner, b"RFB 003.889\n");
        let second = route.connect().await.unwrap();
        assert_ne!(second.local_addr().unwrap(), first);
        assert_eq!(
            listener.accept().await.unwrap().1,
            second.local_addr().unwrap()
        );
    }

    #[tokio::test]
    async fn unused_preconnect_expires_and_a_later_connection_can_start() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let target = Target::Fixed(listener.local_addr().unwrap());
        let route = WireTarget::new(target, true, Duration::from_millis(30));
        let (mut mac, _) = listener.accept().await.unwrap();
        let mut byte = [0];
        let read = tokio::time::timeout(Duration::from_secs(2), mac.read(&mut byte))
            .await
            .unwrap();
        assert_eq!(read.unwrap(), 0);
        let connected = route.connect().await.unwrap();
        assert_eq!(
            listener.accept().await.unwrap().1,
            connected.local_addr().unwrap()
        );
    }

    #[tokio::test]
    async fn manual_and_wake_routes_only_connect_on_demand() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let manual = WireTarget::new(Target::Fixed(addr), false, Duration::from_secs(3));
        let wake = WireTarget::new(
            Target::Direct {
                host: addr.ip().to_string(),
                port: addr.port(),
                wake: Some(String::new()),
                discovered: None,
                fallback: None,
            },
            true,
            Duration::from_secs(3),
        );
        assert!(manual.initial.lock().unwrap().is_none());
        assert!(wake.initial.lock().unwrap().is_none());
        assert!(
            tokio::time::timeout(Duration::from_millis(40), listener.accept())
                .await
                .is_err()
        );
    }

    #[tokio::test]
    async fn direct_route_uses_backup_only_when_tcp_fails() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let unused = TcpListener::bind("127.0.0.1:0")
            .await
            .unwrap()
            .local_addr()
            .unwrap();
        let route = Target::Direct {
            host: "127.0.0.1".into(),
            port: unused.port(),
            discovered: None,
            wake: None,
            fallback: Some(("127.0.0.1".into(), addr.port())),
        };
        assert_eq!(route.connect().await.unwrap().peer_addr().unwrap(), addr);
    }

    #[test]
    fn preflight_is_limited_to_high_performance_sessions_that_can_use_hevc() {
        assert!(needs_hevc_probe("ardSessionType=highperf"));
        assert!(needs_hevc_probe(
            "ardVideoCodec=hevc&ardSessionType=highperf"
        ));
        for query in [
            "",
            "ardSessionType=share",
            "ardSessionType=virtual&ardVideoCodec=hevc",
            "ardSessionType=highperf&ardVideoCodec=h264",
            "ardVideoCodec=H264&ardSessionType=highperf",
            "requester=ardSessionType%3Dhighperf",
        ] {
            assert!(!needs_hevc_probe(query));
        }
    }

    #[test]
    fn media_always_gets_a_turn_after_a_control_burst() {
        assert!(service_control(CONTROL_BURST - 1, true));
        assert!(!service_control(CONTROL_BURST, true));
        assert!(!service_control(u8::MAX, true));
        assert!(service_control(u8::MAX, false));
        assert!(service_control(0, true));
    }

    #[test]
    fn retries_only_bounded_temporary_udp_receive_errors() {
        use io::ErrorKind::*;
        for kind in [ConnectionReset, ConnectionRefused, Interrupted] {
            assert!(retry_receive(&kind.into(), 0));
            assert!(retry_receive(&kind.into(), 2));
            assert!(!retry_receive(&kind.into(), 3));
        }
        for kind in [InvalidData, InvalidInput, PermissionDenied, OutOfMemory] {
            assert!(!retry_receive(&kind.into(), 0));
        }
    }

    #[tokio::test]
    async fn bounded_capture_yields_to_the_writer_and_preserves_datagrams() {
        for capacity in [1, MEDIA_BATCH * 2] {
            let input = UdpSocket::bind("127.0.0.1:0").await.unwrap();
            let address = input.local_addr().unwrap();
            let source = UdpSocket::bind("127.0.0.1:0").await.unwrap();
            let (tx, mut rx) = tokio::sync::mpsc::channel(capacity);
            let timing = RelayTiming::default();
            for id in 0..MEDIA_BATCH {
                source.send_to(&[id as u8], address).await.unwrap();
            }
            let capture = capture_packets(1, &input, address.ip(), tx, &timing);
            let writer = async {
                let mut expected = 0;
                let mut ready = Vec::new();
                while expected < MEDIA_BATCH {
                    let count = rx.recv_many(&mut ready, MEDIA_BATCH).await;
                    assert!((1..=RECEIVE_BURST).contains(&count));
                    for (_, packet) in ready.drain(..) {
                        assert_eq!(&packet[..], &[1, expected as u8]);
                        timing.queued[1].fetch_sub(1, Ordering::Relaxed);
                        expected += 1;
                    }
                }
            };
            tokio::select! {
                biased;
                () = writer => {}
                result = capture => panic!("unexpected capture completion: {result:?}"),
                _ = tokio::time::sleep(Duration::from_secs(3)) => panic!("stalled media queue"),
            }
            assert_eq!(timing.queued[1].load(Ordering::Relaxed), 0);
        }
    }

    #[tokio::test]
    async fn udp_capture_splits_exact_lengths_and_ignores_empty_packets() {
        let socket = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let address = socket.local_addr().unwrap();
        let source = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let (tx, mut rx) = tokio::sync::mpsc::channel(4);
        let task = tokio::spawn(async move {
            capture_packets(1, &socket, address.ip(), tx, &RelayTiming::default()).await
        });
        for packet in [&[4, 5, 6][..], &[], &[8][..]] {
            source.send_to(packet, address).await.unwrap();
        }
        let (first, second) = tokio::time::timeout(Duration::from_secs(2), async {
            (rx.recv().await.unwrap(), rx.recv().await.unwrap())
        })
        .await
        .unwrap();
        // The first allocation is still held while later packets land.
        assert_eq!(&first.1[..], &[1, 4, 5, 6]);
        assert_eq!(&second.1[..], &[1, 8]);
        task.abort();
    }
}
