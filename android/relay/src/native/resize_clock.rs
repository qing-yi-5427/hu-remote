//! Compiled only for the separate loopback instrumentation build.
//! No packet-path JNI. One array is read after the test has stopped the worker.

use ard_core::hp_media::feedback_clock;
use jni::{
    JNIEnv,
    objects::{JClass, JLongArray},
    sys::jboolean,
};

#[unsafe(no_mangle)]
extern "system" fn Java_top_qyvega_hu_ResizeClock_begin(env: JNIEnv, _class: JClass) -> jboolean {
    crate::jni_result(env, "Clock unavailable", |_| {
        Ok(feedback_clock::begin_probe().into())
    })
}

#[unsafe(no_mangle)]
extern "system" fn Java_top_qyvega_hu_ResizeClock_take(
    env: JNIEnv,
    _class: JClass,
    out: JLongArray,
) -> jboolean {
    crate::jni_result(env, "Clock unavailable", |env| {
        if env.get_array_length(&out).map_err(|_| ())? != 36 {
            return Err(());
        }
        let Some(values) = feedback_clock::take_probe() else {
            return Ok(0);
        };
        env.set_long_array_region(&out, 0, &values)
            .map_err(|_| ())?;
        Ok(1)
    })
}
