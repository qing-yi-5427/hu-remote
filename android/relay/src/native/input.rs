//! Typed, ordered input. No text command parser on the pointer or keyboard
//! path. The shared writer coalesces motion and retains every button edge.
use super::*;
use jni::{
    objects::JIntArray,
    sys::{jdouble, jfloat},
};
use std::panic::{AssertUnwindSafe, catch_unwind};

fn apply(id: jlong, epoch: jint, work: impl FnOnce(&Connection) -> bool) -> jboolean {
    catch_unwind(AssertUnwindSafe(|| {
        connection(id, epoch).is_some_and(|c| work(&c))
    }))
    .unwrap_or(false)
    .into()
}

/// At most one confirmation per authenticated account. A new dialog supersedes
/// the previous one. Neither the permit nor the text lives in the Java token.
#[derive(Default)]
pub(super) struct Confirmation {
    serial: jlong,
    permit: Option<ard_core::TypingPermit>,
}

impl Confirmation {
    fn issue(&mut self, connection: &Connection) -> jlong {
        self.permit = None;
        if !connection.writable() {
            return 0;
        }
        let Some(serial) = self.serial.checked_add(1) else {
            return 0;
        };
        self.serial = serial;
        self.permit = connection.control.typing_permit();
        if self.permit.is_some() { serial } else { 0 }
    }

    fn take(&mut self, serial: jlong) -> Option<ard_core::TypingPermit> {
        if serial != self.serial || serial <= 0 {
            return None;
        }
        self.permit.take()
    }
}

#[unsafe(no_mangle)]
extern "system" fn Java_top_qyvega_hu_SessionNative_confirmTyping(
    _: JNIEnv,
    _: JObject,
    id: jlong,
    epoch: jint,
) -> jlong {
    catch_unwind(|| {
        let c = connection(id, epoch)?;
        Some(c.confirmation.as_ref()?.lock().ok()?.issue(&c))
    })
    .ok()
    .flatten()
    .unwrap_or(0)
}

fn account_text(bytes: &[u8]) -> Option<&str> {
    if !(1..=63).contains(&bytes.len()) || bytes.contains(&0) {
        return None;
    }
    std::str::from_utf8(bytes).ok()
}

#[unsafe(no_mangle)]
extern "system" fn Java_top_qyvega_hu_SessionNative_confirmedText(
    env: JNIEnv,
    _: JObject,
    id: jlong,
    epoch: jint,
    serial: jlong,
    input: JByteArray,
) -> jboolean {
    apply(id, epoch, |c| {
        let Some(slot) = &c.confirmation else {
            return false;
        };
        let Some(permit) = slot.lock().ok().and_then(|mut slot| slot.take(serial)) else {
            return false;
        };
        if !c.writable() || !permit.valid_for(&c.control) {
            return false;
        }
        let Ok(len @ 1..=63) = env.get_array_length(&input) else {
            return false;
        };
        let Ok(bytes) = env.convert_byte_array(&input) else {
            return false;
        };
        let bytes = Zeroizing::new(bytes);
        if env
            .set_byte_array_region(&input, 0, &[0; 63][..len as usize])
            .is_err()
        {
            return false;
        }
        account_text(&bytes)
            .is_some_and(|text| c.control.type_text_with_permit(text, &permit).is_ok())
    })
}

fn point(x: jint, y: jint) -> Option<(u16, u16)> {
    Some((x.try_into().ok()?, y.try_into().ok()?))
}

#[unsafe(no_mangle)]
extern "system" fn Java_top_qyvega_hu_SessionNative_pointer(
    _: JNIEnv,
    _: JObject,
    id: jlong,
    epoch: jint,
    x: jint,
    y: jint,
    mask: jint,
) -> jboolean {
    apply(id, epoch, |c| {
        if let Some(media) = &c.media {
            media.note_input();
        }
        let Some((x, y)) = point(x, y) else {
            return false;
        };
        c.writable() && (0..=7).contains(&mask) && c.control.pointer(x, y, mask as u8).is_ok()
    })
}

#[unsafe(no_mangle)]
extern "system" fn Java_top_qyvega_hu_SessionNative_scroll(
    _: JNIEnv,
    _: JObject,
    id: jlong,
    epoch: jint,
    x: jint,
    y: jint,
    dx: jfloat,
    dy: jfloat,
) -> jboolean {
    apply(id, epoch, |c| {
        if let Some(media) = &c.media {
            media.note_input();
        }
        let Some((x, y)) = point(x, y) else {
            return false;
        };
        c.writable() && c.control.scroll_pixels(x, y, dx, dy).is_ok()
    })
}

#[unsafe(no_mangle)]
extern "system" fn Java_top_qyvega_hu_SessionNative_magnify(
    _: JNIEnv,
    _: JObject,
    id: jlong,
    epoch: jint,
    x: jint,
    y: jint,
    phase: jint,
    ratio: jdouble,
) -> jboolean {
    apply(id, epoch, |c| {
        if let Some(media) = &c.media {
            media.note_input();
        }
        let Some((x, y)) = point(x, y) else {
            return false;
        };
        let Ok(phase) = phase.try_into() else {
            return false;
        };
        c.writable() && c.control.magnify(x, y, phase, ratio).is_ok()
    })
}

#[unsafe(no_mangle)]
extern "system" fn Java_top_qyvega_hu_SessionNative_keys(
    env: JNIEnv,
    _: JObject,
    id: jlong,
    epoch: jint,
    array: JIntArray,
) -> jboolean {
    apply(id, epoch, |c| {
        if let Some(media) = &c.media {
            media.note_input();
        }
        if !c.writable() {
            return false;
        }
        let Ok(len @ 1..=1024) = env.get_array_length(&array) else {
            return false;
        };
        let mut buf = Zeroizing::new([0i32; 1024]);
        let edges = &mut buf[..len as usize];
        // Admission is all-or-nothing. The core closes on queue overflow
        // or write failure and rejects invalid actions without a partial send.
        env.get_int_array_region(&array, 0, edges).is_ok() && c.control.key_batch(edges).is_ok()
    })
}

#[unsafe(no_mangle)]
extern "system" fn Java_top_qyvega_hu_SessionNative_clipboard(
    mut env: JNIEnv,
    _: JObject,
    id: jlong,
    epoch: jint,
    value: JString,
    automatic: jboolean,
) -> jboolean {
    apply(id, epoch, |c| {
        if !c.writable() {
            return false;
        }
        let Ok(value) = read(&mut env, &value) else {
            return false;
        };
        let text = Zeroizing::new(value);
        if text.encode_utf16().count() > 262_144 || text.contains('\0') {
            return false;
        }
        if automatic != 0 {
            c.control.sync_clipboard_text(&text).is_ok()
        } else {
            c.control.clipboard(&text).is_ok()
        }
    })
}

#[unsafe(no_mangle)]
extern "system" fn Java_top_qyvega_hu_SessionNative_observe(
    _: JNIEnv,
    _: JObject,
    id: jlong,
    epoch: jint,
    enabled: jboolean,
) -> jboolean {
    apply(id, epoch, |c| {
        let on = enabled != 0;
        if c.read_only || c.control.set_view_only(on).is_err() {
            return false;
        }
        c.observing.store(on, Ordering::Release);
        true
    })
}

// A null request reads the last standard preset. Only the core resolves
// automatic mode, using the actual route of this exact connection.
#[unsafe(no_mangle)]
extern "system" fn Java_top_qyvega_hu_SessionNative_standardQuality(
    env: JNIEnv,
    _: JObject,
    id: jlong,
    epoch: jint,
    request: JString,
) -> jni::sys::jstring {
    jni_result(env, "Standard quality unavailable", |env| {
        let Some(c) = connection(id, epoch) else {
            return Ok(std::ptr::null_mut());
        };
        let quality = if request.is_null() {
            c.control.standard_quality()
        } else {
            let code = read(env, &request)?;
            let choice = match code.as_str() {
                "auto" => None,
                value => match FrameQuality::from_code(value) {
                    Some(q) => Some(q),
                    None => return Ok(std::ptr::null_mut()),
                },
            };
            c.control.set_standard_quality(choice).ok()
        };
        match quality {
            Some(q) => env
                .new_string(q.code())
                .map(JString::into_raw)
                .map_err(|_| ()),
            None => Ok(std::ptr::null_mut()),
        }
    })
}

/// Called once before a route is replaced. The worker may already have
/// transferred the last authenticated selection into the redial slot.
#[unsafe(no_mangle)]
extern "system" fn Java_top_qyvega_hu_SessionNative_monitorChoice(
    env: JNIEnv,
    _: JObject,
    id: jlong,
    epoch: jint,
) -> jni::sys::jstring {
    jni_result(env, "Display choice unavailable", |env| {
        let Some(route) = route(id) else {
            return Ok(std::ptr::null_mut());
        };
        let choice = match route.live.lock().unwrap().as_ref() {
            Some(c) if c.epoch == epoch => c.control.monitor_choice(),
            Some(_) => None,
            None => *route.resume_monitor.lock().unwrap(),
        };
        let Some(choice) = choice else {
            return Ok(std::ptr::null_mut());
        };
        let local: MonitorBookmark = (choice.id, choice.role);
        let json = serde_json::to_string(&local).map_err(|_| ())?;
        env.new_string(json).map(JString::into_raw).map_err(|_| ())
    })
}

#[unsafe(no_mangle)]
extern "system" fn Java_top_qyvega_hu_SessionNative_selectDisplay(
    _: JNIEnv,
    _: JObject,
    id: jlong,
    epoch: jint,
    display: jlong,
) -> jboolean {
    apply(id, epoch, |c| {
        if !(-1..=i64::from(u32::MAX)).contains(&display) {
            return false;
        }
        c.control
            .select_display(u32::try_from(display).ok())
            .is_ok()
    })
}

#[unsafe(no_mangle)]
extern "system" fn Java_top_qyvega_hu_SessionNative_refresh(
    _: JNIEnv,
    _: JObject,
    id: jlong,
    epoch: jint,
) -> jboolean {
    apply(id, epoch, |c| c.control.refresh().is_ok())
}

#[unsafe(no_mangle)]
extern "system" fn Java_top_qyvega_hu_SessionNative_requestText(
    _: JNIEnv,
    _: JObject,
    id: jlong,
    epoch: jint,
) -> jboolean {
    apply(id, epoch, |c| {
        c.writable() && c.control.request_clipboard().is_ok()
    })
}

#[unsafe(no_mangle)]
extern "system" fn Java_top_qyvega_hu_SessionNative_sync(
    _: JNIEnv,
    _: JObject,
    id: jlong,
    epoch: jint,
    enabled: jboolean,
) -> jboolean {
    apply(id, epoch, |c| {
        (enabled == 0 || c.writable())
            && c.control.set_clipboard_notifications(enabled != 0).is_ok()
    })
}

#[unsafe(no_mangle)]
extern "system" fn Java_top_qyvega_hu_SessionNative_updates(
    _: JNIEnv,
    _: JObject,
    id: jlong,
    epoch: jint,
) -> jlong {
    catch_unwind(|| {
        connection(id, epoch).map_or(-1, |c| c.control.stats().decoded_updates as jlong)
    })
    .unwrap_or(-1)
}

/// Preserve the viewport jitter threshold from ardFollowResize. For an
/// exact native-pixel fit any backing-size change still matters.
fn followed_size(
    request: ard_core::hp_control::DisplayRequest,
    previous: jlong,
) -> Result<jlong, ()> {
    if previous != 0 {
        let before = ard_core::hp_control::DisplayRequest::new(
            (previous >> 24).try_into().map_err(|_| ())?,
            (previous >> 8 & 65535) as u32,
            previous as u8,
        );
        // changed_from may decide from a scale change before converting
        // the previous mode. Never accept malformed packed JNI input.
        before.mode().map_err(|_| ())?;
        if !request.changed_from(Some(before), 24).map_err(|_| ())? {
            return Ok(previous);
        }
    }
    let mode = request.mode().map_err(|_| ())?;
    Ok((i64::from(mode.width) << 24) | (i64::from(mode.height) << 8) | i64::from(request.scale))
}

#[unsafe(no_mangle)]
extern "system" fn Java_top_qyvega_hu_SessionNative_hpRequestedDisplay(
    _: JNIEnv,
    _: JObject,
    id: jlong,
    epoch: jint,
) -> jlong {
    catch_unwind(|| {
        connection(id, epoch)
            .and_then(|c| c.control.hp_requested_display())
            .and_then(|request| followed_size(request, 0).ok())
            .unwrap_or(0)
    })
    .unwrap_or(0)
}

#[unsafe(no_mangle)]
extern "system" fn Java_top_qyvega_hu_SessionNative_displaySize(
    env: JNIEnv,
    _: JObject,
    preset: JString,
    width: jint,
    height: jint,
    density: jdouble,
    screen_width: jint,
    screen_height: jint,
    level: jint,
    previous: jlong,
) -> jlong {
    use ard_core::hp_control::{Viewport, parse_display_request};
    jni_result(env, "Invalid display size", |env| {
        if width < 1 || height < 1 || !density.is_finite() || density <= 0.0 {
            return Err(());
        }
        let resolution = read(env, &preset)?;
        let view = Viewport {
            width: f64::from(width) / density,
            height: f64::from(height) / density,
            dpr: density,
            screen_width: f64::from(screen_width) / density,
            screen_height: f64::from(screen_height) / density,
            physical: resolution == "window",
        };
        let request = parse_display_request(&resolution, Some(view)).ok_or(())?;
        let request =
            super::media::quality::adjusted(request, level.try_into().map_err(|_| ())?).ok_or(())?;
        followed_size(request, previous)
    })
}

#[unsafe(no_mangle)]
extern "system" fn Java_top_qyvega_hu_SessionNative_writable(
    _: JNIEnv,
    _: JObject,
    id: jlong,
    epoch: jint,
) -> jboolean {
    apply(id, epoch, Connection::writable)
}

#[unsafe(no_mangle)]
extern "system" fn Java_top_qyvega_hu_SessionNative_isDesktop(
    _: JNIEnv,
    _: JObject,
    id: jlong,
    epoch: jint,
) -> jboolean {
    connection(id, epoch)
        .is_some_and(|c| c.control.rfb_active())
        .into()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn virtual_modes_follow_significant_changes_and_exact_pixel_fits() {
        use ard_core::hp_control::DisplayRequest;
        let mode = |width| DisplayRequest::new(width, 800, 1);
        let old = followed_size(mode(1280), 0).unwrap();
        assert_eq!(followed_size(mode(1302), old), Ok(old));
        assert_eq!(followed_size(mode(1304), old), followed_size(mode(1304), 0));
        assert_ne!(
            followed_size(DisplayRequest::new(1280, 800, 2), old),
            Ok(old)
        );
        let mut exact = mode(1282);
        exact.native_pixels = true;
        assert_ne!(followed_size(exact, old), Ok(old));
        assert_eq!(followed_size(exact, 3), Err(()));
        assert_eq!(followed_size(exact, old | 3), Err(()));
        assert_eq!(followed_size(exact, -1), Err(()));
    }

    #[test]
    fn account_text_matches_the_login_byte_limit_and_rejects_malformed_input() {
        let sample = format!("A\u{e9}\u{754c}\u{1f600}\r\n\t{}", ".".repeat(50));
        assert_eq!(sample.len(), 63);
        assert_eq!(account_text(sample.as_bytes()), Some(sample.as_str()));
        for invalid in [&[][..], &[0], b"x\0z", &[0xc0, 0x80], &[b'X'; 64]] {
            assert!(account_text(invalid).is_none());
        }
    }

    #[test]
    fn input_ranges_before_any_writes() {
        assert_eq!(point(-1, 0), None);
        assert_eq!(point(0, 65536), None);
        assert_eq!(point(65535, 0), Some((65535, 0)));
    }
}
