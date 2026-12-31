//! Shared private endpoint validation and JNI failure handling. Compile either
//! the comparison WebSocket relay or a direct Rust session, never both.

#[cfg(feature = "legacy")]
mod media;
#[cfg(not(feature = "legacy"))]
mod native;
mod route;
#[cfg(feature = "legacy")]
mod server;

// Keep the authenticated media framing and test vectors identical to Windows.
#[cfg(feature = "legacy")]
use ard_core::hp_media::srtp;

use ard_core::identity::HostIdentity;
#[cfg(feature = "legacy")]
use jni::sys::{jboolean, jstring};
use jni::{
    JNIEnv,
    objects::{JObject, JString},
    sys::jint,
};
#[cfg(feature = "legacy")]
use route::{Config, SshFallback};
#[cfg(feature = "legacy")]
use std::{
    collections::HashMap,
    io,
    sync::{Arc, LazyLock, Mutex},
};
use std::{
    panic::{AssertUnwindSafe, catch_unwind},
    path::Path,
};
#[cfg(feature = "legacy")]
use tokio::runtime::{Builder, Runtime};

// Store handles rather than native pointers. A late or repeated Java close
// cannot access freed memory or stop a newly opened viewer.
#[cfg(feature = "legacy")]
struct RunningRelay {
    runtime: Runtime,
    ssh_fallback: Arc<SshFallback>,
}

#[cfg(feature = "legacy")]
static RELAYS: LazyLock<Mutex<HashMap<String, RunningRelay>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

#[cfg(feature = "legacy")]
fn start(config: Config) -> io::Result<String> {
    let runtime = Builder::new_multi_thread()
        .worker_threads(2)
        .max_blocking_threads(4)
        .thread_name("hu-relay")
        .enable_all()
        .build()?;
    let (url, ssh_fallback) = runtime.block_on(server::listen(config))?;
    RELAYS.lock().unwrap().insert(
        url.clone(),
        RunningRelay {
            runtime,
            ssh_fallback,
        },
    );
    Ok(url)
}

#[cfg(feature = "legacy")]
fn claim_ssh_fallback(url: &str) -> bool {
    RELAYS
        .lock()
        .unwrap()
        .get(url)
        .is_some_and(|entry| entry.ssh_fallback.claim())
}

#[cfg(feature = "legacy")]
fn close(url: &str) {
    let relay = RELAYS.lock().unwrap().remove(url);
    if let Some(relay) = relay {
        // This also stops upgraded sockets, pending dials and UDP receivers.
        // Never block the Android main thread waiting for a system DNS call.
        relay.runtime.shutdown_background();
    }
}

fn read(env: &mut JNIEnv, value: &JString) -> Result<String, ()> {
    env.get_string(value).map(Into::into).map_err(|_| ())
}

fn jni_result<T: Default>(
    mut env: JNIEnv,
    failure: &'static str,
    work: impl FnOnce(&mut JNIEnv) -> Result<T, ()>,
) -> T {
    if let Ok(Ok(value)) = catch_unwind(AssertUnwindSafe(|| work(&mut env))) {
        return value;
    }
    // Never use a native error's Display output here. It can contain the
    // caller's hostname, directory, URL capability, or other private details.
    if !env.exception_check().unwrap_or(true) {
        let _ = env.throw_new("java/io/IOException", failure);
    }
    T::default()
}

#[cfg(feature = "legacy")]
#[unsafe(no_mangle)]
extern "system" fn Java_top_qyvega_hu_RelayNative_start(
    env: JNIEnv,
    _object: JObject,
    json: JString,
) -> jstring {
    jni_result(env, "Unable to start local relay", |env| {
        let config = serde_json::from_str::<Config>(&read(env, &json)?).map_err(|_| ())?;
        let url = start(config).map_err(|_| ())?;
        env.new_string(&url)
            .map(JString::into_raw)
            .map_err(|_| close(&url))
    })
}

#[cfg(feature = "legacy")]
#[unsafe(no_mangle)]
extern "system" fn Java_top_qyvega_hu_RelayNative_claimSshFallback(
    env: JNIEnv,
    _object: JObject,
    url: JString,
) -> jboolean {
    jni_result(env, "Unable to check relay status", |env| {
        Ok(jboolean::from(claim_ssh_fallback(&read(env, &url)?)))
    })
}

#[cfg(feature = "legacy")]
#[unsafe(no_mangle)]
extern "system" fn Java_top_qyvega_hu_RelayNative_close(
    env: JNIEnv,
    _object: JObject,
    url: JString,
) {
    jni_result(env, "Unable to stop local relay", |env| {
        close(&read(env, &url)?);
        Ok(())
    })
}

#[unsafe(no_mangle)]
extern "system" fn Java_top_qyvega_hu_RelayNative_forget(
    env: JNIEnv,
    _object: JObject,
    directory: JString,
    host: JString,
    port: jint,
) {
    jni_result(env, "Unable to remove saved host identity", |env| {
        let dir = read(env, &directory)?;
        let host = read(env, &host)?;
        let port = u16::try_from(port).map_err(|_| ())?;
        if !Path::new(&dir).is_absolute() || port == 0 || !route::valid_host(&host) {
            return Err(());
        }
        HostIdentity::at(Path::new(&dir), &host, port)
            .forget()
            .map_err(|_| ())
    })
}

#[cfg(all(test, feature = "legacy"))]
mod tests;
