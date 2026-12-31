//! Direct, cancellable Android sessions. No HTTP server, loopback port, or
//! browser worker. Java receives opaque ids and monotonically increasing
//! connection epochs; neither a stale callback nor a recycled address can
//! redirect input to a subsequent desktop.

mod exchange;
#[cfg(target_os = "android")]
mod gl;
mod input;
mod media;
#[cfg(all(target_os = "android", feature = "resize-clock"))]
mod resize_clock;
#[cfg(any(test, target_os = "android"))]
mod texture;

use crate::{
    jni_result, read,
    route::{Config, Target},
};
use ard_core::{
    AdvancedOptions, Authentication, ConnectCancellation, ConnectionOptions, DisplayMode, Error,
    Event, FrameQuality, Session, SessionControl, StudioEvent, VideoOutcome, VideoRecovery,
    hp_control::Failure, identity,
};
use jni::{
    JNIEnv,
    objects::{JByteArray, JObject, JString, JValue},
    sys::{jboolean, jint, jintArray, jlong},
};
use serde::Deserialize;
use std::{
    cell::Cell,
    collections::HashMap,
    sync::{
        Arc, LazyLock, Mutex,
        atomic::{AtomicBool, AtomicI64, Ordering},
    },
};
use zeroize::Zeroizing;

// An in-memory bookmark for an account reconnect after replacing the route.
// It never carries a connection, authorization or a request for a wire display.
type MonitorBookmark = (Option<u32>, Option<(bool, usize)>);

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Options {
    user: String,
    auth: String,
    mode: String,
    codec: String,
    #[serde(default = "default_standard_fallback")]
    allow_standard_fallback: bool,
    #[serde(default)]
    video_formats: u8,
    reduced: bool,
    #[serde(default)]
    standard_quality: Option<String>,
    read_only: bool,
    observing: bool,
    #[serde(default)]
    virtual_size: Option<(u32, u32, u8)>,
    #[serde(default)]
    monitor_choice: Option<MonitorBookmark>,
}

impl Options {
    fn quality(&self) -> Option<FrameQuality> {
        if self.reduced {
            Some(FrameQuality::ReducedColor)
        } else {
            self.standard_quality
                .as_deref()
                .and_then(FrameQuality::from_code)
        }
    }
}

fn default_standard_fallback() -> bool {
    true
}

struct Connection {
    epoch: jint,
    control: SessionControl,
    read_only: bool,
    observing: AtomicBool,
    exchange: exchange::Transfers,
    confirmation: Option<Mutex<input::Confirmation>>,
    media: Option<Arc<media::Sink>>,
}

impl Drop for Connection {
    fn drop(&mut self) {
        if let Some(media) = &self.media {
            media.stop()
        }
    }
}

impl Connection {
    fn writable(&self) -> bool {
        !self.read_only && !self.observing.load(Ordering::Acquire)
    }
}

struct Route {
    target: Target,
    cancel: ConnectCancellation,
    live: Mutex<Option<Arc<Connection>>>,
    resume_monitor: Mutex<Option<ard_core::MonitorChoice>>,
    running: AtomicBool,
}

static ROUTES: LazyLock<Mutex<HashMap<jlong, Arc<Route>>>> = LazyLock::new(Mutex::default);
static NEXT: AtomicI64 = AtomicI64::new(1);

fn register(config: Config) -> Result<jlong, ()> {
    let target = Target::try_from(config).map_err(|_| ())?;
    let id = NEXT
        .try_update(Ordering::Relaxed, Ordering::Relaxed, |n| n.checked_add(1))
        .map_err(|_| ())?;
    ROUTES.lock().unwrap().insert(
        id,
        Arc::new(Route {
            target,
            cancel: ConnectCancellation::default(),
            live: Mutex::default(),
            resume_monitor: Mutex::default(),
            running: AtomicBool::new(false),
        }),
    );
    Ok(id)
}

fn route(id: jlong) -> Option<Arc<Route>> {
    ROUTES.lock().unwrap().get(&id).cloned()
}

fn connection(id: jlong, epoch: jint) -> Option<Arc<Connection>> {
    route(id)?
        .live
        .lock()
        .unwrap()
        .as_ref()
        .filter(|c| c.epoch == epoch)
        .cloned()
}

fn close(id: jlong) {
    let dropped = ROUTES.lock().unwrap().remove(&id);
    if let Some(route) = dropped {
        route.cancel.cancel();
        if let Some(conn) = route.live.lock().unwrap().take() {
            conn.control.disconnect();
        }
    }
}

#[unsafe(no_mangle)]
extern "system" fn Java_top_qyvega_hu_RelayNative_start(
    env: JNIEnv,
    _: JObject,
    json: JString,
) -> jlong {
    jni_result(env, "Invalid connection settings", |env| {
        register(serde_json::from_str(&read(env, &json)?).map_err(|_| ())?)
    })
}

#[unsafe(no_mangle)]
extern "system" fn Java_top_qyvega_hu_RelayNative_close(env: JNIEnv, _: JObject, id: jlong) {
    jni_result(env, "Unable to close session", |_| {
        close(id);
        Ok(())
    })
}

#[unsafe(no_mangle)]
extern "system" fn Java_top_qyvega_hu_RelayNative_claimSshFallback(
    env: JNIEnv,
    _: JObject,
    id: jlong,
) -> jboolean {
    jni_result(env, "Unable to check connection", |_| {
        Ok(route(id)
            .is_some_and(|r| r.target.ssh_fallback.claim())
            .into())
    })
}

impl Route {
    fn connect(
        &self,
        options: &Options,
        password: String,
        video: Option<ard_core::VideoOptions>,
        on_login_submitted: Option<Arc<dyn Fn() + Send + Sync>>,
    ) -> Result<(Session, bool), Error> {
        let auth = match options.auth.as_str() {
            "account" => Authentication::MacAccount {
                username: options.user.clone(),
                password,
            },
            "control" | "observe" if options.mode == "share" && password.is_empty() => {
                Authentication::Consent {
                    name: options.user.clone(),
                    observe: options.auth == "observe",
                }
            }
            _ => return Err(Error::Input("Invalid authentication mode")),
        };
        let display = match options.mode.as_str() {
            "share" => DisplayMode::Shared,
            "virtual" | "highperf" => DisplayMode::Virtual,
            _ => return Err(Error::Input("Invalid session mode")),
        };
        let (host, port) = self.target.primary();
        let details = ConnectionOptions {
            host: host.clone(),
            port: *port,
            auth,
            identity: self.target.identity.clone(),
        };
        let reduced = Cell::new(false);
        let resume_monitor = if options.mode == "share" && options.auth == "account" {
            let mut choice = self.resume_monitor.lock().unwrap();
            if let Some((id, role)) = options.monitor_choice {
                *choice = Some(ard_core::MonitorChoice { id, role });
            }
            *choice
        } else {
            None
        };
        let session = ard_core::connect_advanced(
            details,
            &self.cancel,
            display,
            |_| {
                if reduced.get() {
                    FrameQuality::ReducedColor
                } else {
                    FrameQuality::FullColor
                }
            },
            |_, _, deadline, cancel| {
                let (socket, peer) = self
                    .target
                    .connect(deadline, || cancel.is_cancelled())
                    .map_err(Error::Address)?;
                reduced.set(peer.reduced_color());
                Ok(socket)
            },
            AdvancedOptions {
                view_only: options.read_only || options.auth == "observe",
                resume_as_viewer: options.observing,
                prefer_main: true,
                standard_quality: options.quality(),
                resume_monitor,
                virtual_size: options.virtual_size,
                on_login_submitted,
                video,
                ..Default::default()
            },
        )?;
        let reduced = options
            .quality()
            .map_or_else(|| reduced.get(), |q| q == FrameQuality::ReducedColor);
        Ok((session, reduced))
    }
}

// Returned directly to the caller, never a translated server message.
const CLOSED: jint = 0;
const NETWORK: jint = 1;
const AUTH: jint = 2;
const HOST: jint = 3;
const ENDED: jint = 4;
const REFUSED: jint = 5;
const LOST: jint = 6;
const UNSUPPORTED_VIDEO: jint = 7;
const NO_PICTURE: jint = 8;

fn failure(error: Error) -> jint {
    match error {
        Error::Cancelled => CLOSED,
        Error::RemoteEnded => ENDED,
        Error::Authentication(
            identity::CHANGED | identity::NO_IDENTITY | identity::INVALID | identity::UNAVAILABLE,
        ) => HOST,
        Error::Authentication(_) => AUTH,
        Error::Address(_) => NETWORK,
        _ => REFUSED,
    }
}

// Stateless. Only the current Activity callback may consume a retry.
// Keep both durations on Android's elapsedRealtime clock (including sleep).
#[unsafe(no_mangle)]
extern "system" fn Java_top_qyvega_hu_SessionNative_reconnectPlan(
    env: JNIEnv,
    _: JObject,
    virtual_display: jboolean,
    dial_failed: jboolean,
    first_picture: jboolean,
    attempts: jint,
    since_previous: jlong,
    displayed: jlong,
) -> jintArray {
    use ard_core::reconnect::{Decision, Reason, schedule};
    jni_result(env, "Invalid reconnect timing", |env| {
        let reason = if dial_failed != 0 {
            Reason::DialFailed
        } else if first_picture != 0 {
            Reason::FirstPicture
        } else {
            Reason::Interrupted
        };
        let elapsed = |ms| u64::try_from(ms).ok().map(std::time::Duration::from_millis);
        let Decision::Retry { attempt, delay } = schedule(
            reason,
            virtual_display != 0,
            attempts.try_into().map_err(|_| ())?,
            elapsed(since_previous),
            elapsed(displayed),
        ) else {
            return Ok(std::ptr::null_mut());
        };
        let result = env.new_int_array(2).map_err(|_| ())?;
        env.set_int_array_region(&result, 0, &[attempt as jint, delay.as_millis() as jint])
            .map_err(|_| ())?;
        Ok(result.into_raw())
    })
}

// Event 18 mirrors HpEnd in Kotlin. Route selection belongs to the core.
// Only this attempt's result crosses JNI, without grants or frame clocks.
fn hp_end(recovery: VideoRecovery, startup: bool) -> i64 {
    match recovery {
        VideoRecovery::Same if startup => 1,
        VideoRecovery::Same => 2,
        VideoRecovery::Standard => 3,
        VideoRecovery::TimedOut => 4,
        VideoRecovery::Unconfirmed => 5,
        VideoRecovery::RequireHevc => 6,
        VideoRecovery::RequireHp => 7,
        VideoRecovery::Decoder => 8,
    }
}

// Match NativeEvents in SessionNative.kt. Only low-rate control and clipboard
// events use Java strings. Frame-ready callbacks never own the framebuffer.
fn notify(
    env: &mut JNIEnv,
    listener: &JObject,
    kind: jint,
    value: jlong,
    text: Option<&str>,
    bytes: Option<&[u8]>,
) -> Result<(), ()> {
    env.with_local_frame(4, |env| -> jni::errors::Result<()> {
        let s: JObject = match text {
            Some(s) => env.new_string(s)?.into(),
            None => JObject::null(),
        };
        let b: JObject = match bytes {
            Some(b) => env.byte_array_from_slice(b)?.into(),
            None => JObject::null(),
        };
        env.call_method(
            listener,
            "event",
            "(IJLjava/lang/String;[B)V",
            &[
                JValue::Int(kind),
                JValue::Long(value),
                JValue::Object(&s),
                JValue::Object(&b),
            ],
        )?;
        Ok(())
    })
    .map_err(|_| ())
}

fn pump(
    env: &mut JNIEnv,
    listener: &JObject,
    route: &Route,
    epoch: jint,
    o: Options,
    password: String,
) -> Result<jint, ()> {
    struct Guard<'a>(&'a Route);
    impl Drop for Guard<'_> {
        fn drop(&mut self) {
            if let Some(conn) = self.0.live.lock().unwrap().take() {
                *self.0.resume_monitor.lock().unwrap() = conn.control.monitor_choice();
                conn.control.disconnect();
            }
            self.0.running.store(false, Ordering::Release);
        }
    }
    if route.running.swap(true, Ordering::AcqRel) {
        return Ok(REFUSED);
    }
    let _guard = Guard(route);
    let playback = (o.mode == "highperf")
        .then(|| media::Setup::new(env, listener))
        .transpose()?;
    let video = if let Some(setup) = &playback {
        let Some(mut options) = setup.options(&o.codec, o.video_formats) else {
            return Ok(UNSUPPORTED_VIDEO);
        };
        options.allow_standard_fallback = o.allow_standard_fallback;
        Some(options)
    } else {
        None
    };
    // Sign-in starts after writing the response. A silent RFB banner or a
    // rejected identity must not show a pending Mac consent dialog.
    let vm = env.get_java_vm().map_err(|_| ())?;
    let progress = env.new_global_ref(listener).map_err(|_| ())?;
    let failed = Arc::new(AtomicBool::new(false));
    let callback_failed = failed.clone();
    let submitted = Arc::new(move || {
        let result = vm
            .get_env()
            .map_err(|_| ())
            .and_then(|mut env| notify(&mut env, progress.as_obj(), 19, 0, None, None));
        if result.is_err() {
            callback_failed.store(true, Ordering::Release);
        }
    });
    let result = route.connect(&o, password, video, Some(submitted));
    if failed.load(Ordering::Acquire) {
        return Err(());
    }
    let (session, reduced) = match result {
        Ok(s) => s,
        Err(e) => return Ok(failure(e)),
    };
    let conn = Arc::new(Connection {
        epoch,
        control: session.control.clone(),
        read_only: o.read_only || o.auth == "observe",
        observing: AtomicBool::new(o.observing || o.read_only),
        exchange: exchange::Transfers::default(),
        confirmation: (o.auth == "account").then(Mutex::default),
        media: playback.as_ref().map(|p| p.sink.clone()),
    });
    {
        let mut slot = route.live.lock().unwrap();
        if route.cancel.is_cancelled() {
            return Ok(CLOSED);
        }
        *slot = Some(conn.clone());
    }
    let size = (i64::from(session.info.width) << 16) | i64::from(session.info.height);
    let flags = i64::from(reduced) | (i64::from(session.control.supports_magnify()) << 1);
    notify(env, listener, 1, (size << 8) | flags, None, None)?;
    if let Some(setup) = playback {
        setup.start(conn.control.clone())?;
    }
    let disconnected = |env: &mut JNIEnv<'_>| {
        if conn.media.is_some() {
            let (outcome, recovery) = conn.control.video_recovery(o.codec == "hevc", epoch > 1);
            let end = hp_end(recovery, outcome == Some(VideoOutcome::StartupTimeout));
            notify(env, listener, 18, end, None, None)?;
        }
        Ok(LOST)
    };
    while !route.cancel.is_cancelled() {
        let Ok(event) = session.events.recv() else {
            return disconnected(env);
        };
        match event {
            Event::Studio(StudioEvent::Displays { displays, selected }) => {
                // Preserve the Android menu limit. The shared display model
                // orders entries and selects the unique main display.
                let data: Vec<_> = ard_core::RemoteDisplay::menu(&displays)
                    .take(32)
                    .map(|(display, side)| {
                        use ard_core::MonitorSide::*;
                        let side = side.map(|side| match side {
                            Left => "left",
                            Right => "right",
                            Above => "above",
                            Below => "below",
                        });
                        serde_json::json!({
                            "id":display.id, "w":display.width, "h":display.height,
                            "main":display.main, "epoch":epoch, "side":side,
                        })
                    })
                    .collect();
                let json = serde_json::to_string(&data).map_err(|_| ())?;
                notify(
                    env,
                    listener,
                    8,
                    selected.map_or(-1, i64::from),
                    Some(&json),
                    None,
                )?;
            }
            // Non-terminal hint. Keep the original read at the front.
            Event::Studio(StudioEvent::ClipboardAmbiguous) => {
                notify(env, listener, 17, 0, None, None)?
            }
            Event::Studio(StudioEvent::ClipboardImage { mime, data }) => {
                conn.exchange.publish(env, listener, true, mime, data)?;
            }
            Event::Studio(StudioEvent::TransferProgress { done, total }) => {
                if let Some(ticket) = conn
                    .exchange
                    .progress(std::time::Instant::now(), done, total)
                {
                    notify(
                        env,
                        listener,
                        10,
                        ((done as i64) << 32) | (total as i64),
                        None,
                        Some(&ticket.to_be_bytes()),
                    )?;
                }
            }
            Event::Studio(StudioEvent::Uploaded(_)) => {
                if let Some(ticket) = conn.exchange.finish(true) {
                    notify(env, listener, 11, ticket, None, None)?;
                }
            }
            Event::Studio(StudioEvent::DownloadReady { name, token, size }) => {
                conn.exchange
                    .downloaded(env, listener, &name, token, size)?;
            }
            Event::Studio(StudioEvent::Downloaded { name, data }) => {
                conn.exchange.publish(env, listener, false, &name, data)?;
            }
            Event::Studio(StudioEvent::TransferError(_)) => {
                if let Some(ticket) = conn.exchange.finish(false) {
                    notify(env, listener, 13, ticket, None, None)?;
                }
            }
            Event::Studio(StudioEvent::Video(config)) => {
                if let Some(m) = &conn.media {
                    m.configure(config);
                }
            }
            Event::Studio(StudioEvent::VideoHeld) => {
                if let Some(m) = &conn.media {
                    m.hold();
                }
            }
            Event::Studio(StudioEvent::VideoReady(generation)) => {
                if let Some(m) = &conn.media {
                    m.retry(generation);
                }
            }
            Event::Studio(StudioEvent::VideoState(state)) => {
                use ard_core::hp_control::State;
                let stage = match state {
                    State::Idle => 0,
                    State::Offering => 1,
                    State::Waiting => 2,
                    State::Streaming => 3,
                    State::Failed(Failure::NoMessage1)
                        if conn.control.video_outcome() == Some(VideoOutcome::StartupTimeout) =>
                    {
                        6
                    }
                    State::Failed(_) => 4,
                    State::Closed => 5,
                };
                notify(env, listener, 16, stage, None, None)?;
            }
            Event::Studio(StudioEvent::Resizing(resizing)) => {
                // Bit zero is the geometry hold. The high byte is the level
                // actually accepted by the writer, not the enqueue result.
                let level = conn
                    .media
                    .as_ref()
                    .filter(|_| resizing)
                    .map_or(0, |sink| sink.resize_started(&conn.control));
                let state = i64::from(resizing) | (i64::from(level) << 8);
                notify(env, listener, 15, state, None, None)?
            }

            Event::FrameReady => {
                if !conn.control.rfb_active() {
                    continue;
                }
                env.call_method(listener, "frame", "()V", &[])
                    .map_err(|_| ())?;
            }
            Event::Clipboard(value) => notify(env, listener, 2, 0, Some(&value), None)?,
            Event::ClipboardChanged => notify(env, listener, 3, 0, None, None)?,
            // Android publishes eagerly and has no foreground Windows copy ticket.
            Event::ClipboardDataNeeded => continue,
            Event::ClipboardTooLarge => notify(env, listener, 14, 0, None, None)?,
            Event::ClipboardUnavailable => notify(env, listener, 4, 0, None, None)?,
            Event::Cursor(cursor) => {
                let fields = [
                    cursor.width,
                    cursor.height,
                    cursor.hotspot_x,
                    cursor.hotspot_y,
                ];
                let value = fields
                    .into_iter()
                    .fold(0i64, |bits, n| bits << 16 | i64::from(n));
                notify(env, listener, 5, value, None, Some(&cursor.bgra))?;
            }
            Event::SystemCursor(id) => notify(env, listener, 6, i64::from(id), None, None)?,
            Event::Bell => notify(env, listener, 7, 0, None, None)?,
            Event::FirstPictureTimeout => return Ok(NO_PICTURE),
            Event::RemoteEnded => return Ok(ENDED),
            Event::Disconnected(_) => return disconnected(env),
        }
    }
    Ok(CLOSED)
}

#[unsafe(no_mangle)]
extern "system" fn Java_top_qyvega_hu_SessionNative_run(
    env: JNIEnv,
    _: JObject,
    id: jlong,
    epoch: jint,
    options: JString,
    secret: JByteArray,
    listener: JObject,
) -> jint {
    jni_result(env, "Native session failed", |env| {
        let Some(route) = route(id) else {
            return Ok(CLOSED);
        };
        let o = serde_json::from_str(&read(env, &options)?).map_err(|_| ())?;
        let len = env.get_array_length(&secret).map_err(|_| ())?;
        if len > 63 || epoch < 1 {
            return Ok(REFUSED);
        }
        let mut bytes = Zeroizing::new(env.convert_byte_array(&secret).map_err(|_| ())?);
        env.set_byte_array_region(&secret, 0, &[0; 63][..len as usize])
            .map_err(|_| ())?;
        let password = std::str::from_utf8(&bytes).map_err(|_| ())?.to_owned();
        bytes.fill(0);
        pump(env, &listener, &route, epoch, o, password)
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::TcpListener;

    fn register_endpoint(port: u16, allow: bool) -> jlong {
        let config = serde_json::json!({
            "identityDir": std::env::temp_dir(), "host": "127.0.0.1",
            "port": port, "allowSshFallback": allow
        });
        register(serde_json::from_value(config).unwrap()).unwrap()
    }

    #[test]
    fn absent_standard_fallback_allows_the_old_policy_but_false_is_explicit() {
        let mut config = serde_json::json!({
            "user":"fixture", "mode":"highperf", "auth":"account", "codec":"auto",
            "readOnly":false, "observing":false, "reduced":false
        });
        let read = |value| serde_json::from_value::<Options>(value).unwrap();
        assert!(read(config.clone()).allow_standard_fallback);
        assert_eq!(read(config.clone()).quality(), None);
        config["standardQuality"] = "millions".into();
        assert_eq!(
            read(config.clone()).quality(),
            Some(FrameQuality::FullColor)
        );
        config["reduced"] = true.into();
        assert_eq!(
            read(config.clone()).quality(),
            Some(FrameQuality::ReducedColor)
        );
        config["allowStandardFallback"] = false.into();
        assert!(!read(config).allow_standard_fallback);
    }

    #[test]
    fn pinned_identity_failures_are_distinct_from_network_or_account_errors() {
        for cause in [
            identity::CHANGED,
            identity::NO_IDENTITY,
            identity::INVALID,
            identity::UNAVAILABLE,
        ] {
            assert_eq!(failure(Error::Authentication(cause)), HOST);
        }
        assert_eq!(failure(Error::Io(std::io::Error::other("other"))), REFUSED);
        assert_eq!(failure(Error::Authentication("account")), AUTH);
    }

    #[test]
    fn startup_and_playback_redials_have_distinct_budget_signals() {
        assert_eq!(hp_end(VideoRecovery::Same, true), 1);
        assert_eq!(hp_end(VideoRecovery::Same, false), 2);
        assert_eq!(hp_end(VideoRecovery::Standard, false), 3);
        assert_eq!(hp_end(VideoRecovery::TimedOut, true), 4);
    }

    #[test]
    fn handles_cannot_close_later_routes() {
        let first = register_endpoint(5900, false);
        let old = route(first).unwrap();
        close(first);
        let second = register_endpoint(5900, false);
        assert_ne!(first, second);
        close(first);
        assert!(old.cancel.is_cancelled());
        assert!(route(first).is_none());
        assert!(!route(second).unwrap().cancel.is_cancelled());
        close(second);
    }

    #[test]
    fn discovered_and_backup_routes_keep_their_quality_and_ssh_boundaries() {
        use std::time::{Duration, Instant};
        let tcp = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = tcp.local_addr().unwrap().port();
        let deadline = Instant::now() + Duration::from_secs(3);
        for discovered in [true, false] {
            let config = serde_json::json!({
                "identityDir": std::env::temp_dir(), "host": "0.0.0.0", "port": port,
                "resolvedHost": discovered.then_some("127.0.0.1"),
                "fallbackHost": "127.0.0.1", "fallbackPort": port, "allowSshFallback": true
            });
            let target =
                Target::try_from(serde_json::from_value::<Config>(config).unwrap()).unwrap();
            assert!(target.connect(deadline, || true).is_err());
            assert!(!target.ssh_fallback.claim());
            let (socket, peer) = target.connect(deadline, || false).unwrap();
            assert_eq!(tcp.accept().unwrap().1, socket.local_addr().unwrap());
            assert_eq!(peer.fallback, !discovered);
            assert_eq!(peer.reduced_color(), !discovered);
            assert!(!target.ssh_fallback.claim());
        }
    }

    #[test]
    fn close_interrupts_a_silent_rfb_banner_and_never_enables_fallback() {
        let tcp = TcpListener::bind("127.0.0.1:0").unwrap();
        let id = register_endpoint(tcp.local_addr().unwrap().port(), true);
        let active = route(id).unwrap();
        std::thread::scope(|scope| {
            let connect = scope.spawn(|| {
                active.connect(
                    &Options {
                        user: "fixture".into(),
                        auth: "account".into(),
                        mode: "share".into(),
                        codec: "h264".into(),
                        allow_standard_fallback: true,
                        video_formats: 0,
                        read_only: false,
                        observing: false,
                        reduced: false,
                        standard_quality: None,
                        virtual_size: None,
                        monitor_choice: None,
                    },
                    "fixture-pass".into(),
                    None,
                    Some(Arc::new(|| {
                        panic!("a silent banner never submitted credentials")
                    })),
                )
            });
            let _peer = tcp.accept().unwrap();
            close(id);
            assert!(matches!(connect.join().unwrap(), Err(Error::Cancelled)));
        });
        assert!(!active.target.ssh_fallback.claim());
    }
}
