use crate::{
    media::{self, Stats},
    route::{Config, Peer, SshFallback, Target},
};
use ard_core::identity;
use axum::{
    Router,
    extract::{
        DefaultBodyLimit, Request, State, WebSocketUpgrade,
        ws::{CloseFrame, Message, WebSocket},
    },
    http::{StatusCode, header},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::{get, post},
    serve::ListenerExt,
};
use bytes::{Bytes, BytesMut};
use futures_util::{SinkExt, StreamExt};
use rand::RngCore;
use std::{io, sync::Arc, time::Duration};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpListener,
    sync::{Semaphore, watch},
};

#[derive(Clone, Copy)]
pub(crate) enum Route {
    Dialing,
    Connected(Peer),
    Closed,
}

pub(crate) struct Session {
    authority: String,
    origin: String,
    wire: Arc<Semaphore>,
    pub target: Target,
    pub route: watch::Sender<Route>,
    pub media: Arc<Semaphore>,
    pub stats: Stats,
}

pub(crate) async fn listen(config: Config) -> io::Result<(String, Arc<SshFallback>)> {
    let target = Target::try_from(config)?;
    let ssh_fallback = target.ssh_fallback.clone();
    let listener = TcpListener::bind(("127.0.0.1", 0)).await?;
    let authority = listener.local_addr()?.to_string();
    let origin = format!("http://{authority}");
    let mut token = [0; 16];
    rand::rngs::OsRng
        .try_fill_bytes(&mut token)
        .map_err(io::Error::other)?;
    let prefix = format!("/{:032x}", u128::from_be_bytes(token));
    let session = Arc::new(Session {
        authority,
        origin: origin.clone(),
        target,
        route: watch::channel(Route::Dialing).0,
        wire: Arc::new(Semaphore::new(1)),
        media: Arc::new(Semaphore::new(1)),
        stats: Stats::default(),
    });
    // WebView serves the static viewer from APK assets at this origin.
    // Nothing here serves arbitrary files or accepts a target from the page.
    let routes = Router::new()
        .route("/wire", get(wire))
        .route(
            "/host-identity",
            post(host_identity).layer(DefaultBodyLimit::max(8192)),
        )
        .route("/route-info", post(route_info))
        .route("/media", get(media::upgrade))
        .route("/media-stats", post(media::stats))
        .with_state(session.clone());
    let app = Router::new()
        .nest(&prefix, routes)
        .layer(middleware::from_fn_with_state(session, gate));
    tokio::spawn(async move {
        let listener = listener.tap_io(|socket| {
            let _ = socket.set_nodelay(true);
        });
        let _ = axum::serve(listener, app).await;
    });
    Ok((format!("{origin}{prefix}/"), ssh_fallback))
}

async fn gate(State(s): State<Arc<Session>>, req: Request, next: Next) -> Response {
    let headers = req.headers();
    if headers.get(header::HOST).and_then(|h| h.to_str().ok()) != Some(&s.authority)
        || headers.get(header::ORIGIN).and_then(|h| h.to_str().ok()) != Some(&s.origin)
    {
        return StatusCode::NOT_FOUND.into_response();
    }
    let mut response = next.run(req).await;
    let headers = response.headers_mut();
    headers.insert(header::CACHE_CONTROL, "no-store".parse().unwrap());
    headers.insert(header::REFERRER_POLICY, "no-referrer".parse().unwrap());
    headers.insert(header::X_CONTENT_TYPE_OPTIONS, "nosniff".parse().unwrap());
    response
}

async fn route_info(State(s): State<Arc<Session>>) -> Response {
    // The viewer can issue this before the WebSocket finishes opening.
    let mut route = s.route.subscribe();
    let wait = async {
        loop {
            if let Route::Connected(peer) = *route.borrow_and_update() {
                return Some(peer);
            }
            route.changed().await.ok()?;
            if matches!(*route.borrow(), Route::Closed) {
                return None;
            }
        }
    };
    let Ok(Some(peer)) = tokio::time::timeout(Duration::from_secs(20), wait).await else {
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    };
    axum::Json(serde_json::json!({
        "reducedColor": peer.reduced_color(),
        "ipv6": peer.remote.is_ipv6(),
        "fallback": peer.fallback,
        "media": !peer.ssh,
    }))
    .into_response()
}

async fn host_identity(State(s): State<Arc<Session>>, bytes: Bytes) -> Response {
    let Route::Connected(peer) = *s.route.borrow() else {
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    };
    let ok = || {
        (
            StatusCode::NO_CONTENT,
            [(
                "x-hu-reduced-color",
                if peer.reduced_color() { "1" } else { "0" },
            )],
        )
            .into_response()
    };
    let Some(identity) = s.target.identity.clone() else {
        // The SSH session already verified the server key.
        return ok();
    };
    if bytes.is_empty() {
        return (StatusCode::FORBIDDEN, identity::NO_IDENTITY).into_response();
    }
    match tokio::task::spawn_blocking(move || identity.verify_der(&bytes)).await {
        Ok(Ok(())) => ok(),
        Ok(Err(err)) => (StatusCode::FORBIDDEN, err.to_string()).into_response(),
        Err(_) => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    }
}

async fn wire(State(s): State<Arc<Session>>, ws: WebSocketUpgrade) -> Response {
    let Ok(slot) = s.wire.clone().try_acquire_owned() else {
        return StatusCode::CONFLICT.into_response();
    };
    ws.protocols(["binary"])
        .max_message_size(32 << 20)
        .on_upgrade(move |socket| async move {
            let _permit = slot;
            s.route.send_replace(Route::Dialing);
            let _ = forward(&s, socket).await;
            // A previous media socket must not survive the control session,
            // including if the next dial resolves to the same address.
            s.route.send_replace(Route::Closed);
        })
        .into_response()
}

async fn forward(s: &Session, ws: WebSocket) -> io::Result<()> {
    let (mut outgoing, mut incoming) = ws.split();
    let dial = s.target.connect();
    tokio::pin!(dial);
    let mut early = None;
    let result = loop {
        tokio::select! {
            result = &mut dial => break result,
            message = incoming.next() => match message {
                Some(Ok(Message::Ping(_) | Message::Pong(_))) => continue,
                Some(Ok(Message::Binary(bytes))) => {
                    early = Some(bytes);
                    break dial.await;
                }
                _ => return Ok(()),
            },
        }
    };
    let Ok((tcp, peer)) = result else {
        if s.target.identity.is_some() {
            let _ = outgoing
                .send(Message::Close(Some(CloseFrame {
                    code: 4101,
                    reason: "dial".into(),
                })))
                .await;
        }
        return Ok(());
    };
    s.route.send_replace(Route::Connected(peer));
    let (mut read, mut write) = tcp.into_split();
    let to_page = async {
        let mut bytes = BytesMut::with_capacity(65536);
        loop {
            bytes.reserve(65536);
            if read.read_buf(&mut bytes).await? == 0 {
                return Ok(());
            }
            outgoing
                .send(Message::Binary(bytes.split().freeze()))
                .await
                .map_err(io::Error::other)?;
        }
    };
    let from_page = async {
        if let Some(bytes) = early {
            write.write_all(&bytes).await?;
        }
        while let Some(Ok(message)) = incoming.next().await {
            match message {
                Message::Binary(bytes) => write.write_all(&bytes).await?,
                Message::Ping(_) | Message::Pong(_) => (),
                _ => break,
            }
        }
        Ok(())
    };
    tokio::select! { r = to_page => r, r = from_page => r }
}
