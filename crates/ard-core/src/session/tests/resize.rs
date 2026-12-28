//! Reproduce v0.3.5 input behavior before and after a resize on an in-memory
//! transport. Reference bytes come from qa/native/wire-reference.mjs.
use super::*;
use crate::{
    hp_control::{DisplayRequest, StreamConfig, VideoCodec},
    video::{Route, VideoOptions},
};

const CURRENT: DisplayRequest = DisplayRequest::new(1920, 1080, 1);
const NEXT: DisplayRequest = DisplayRequest {
    native_pixels: true,
    ..DisplayRequest::new(1280, 720, 1)
};

fn presented() -> (MemoryRfb, SessionControl) {
    let mut rfb = MemoryRfb::new();
    let video = VideoOptions::new(VideoCodec::H264, Arc::new(|_| {}));
    Arc::get_mut(&mut rfb.shared).unwrap().advanced.route =
        Some(Route::new(true, Some(video), Some(CURRENT)).unwrap());
    let shared = &rfb.shared;
    let route = shared.advanced.route.as_ref().unwrap();
    let control = SessionControl {
        _lifetime: Arc::new(ControlLifetime(Arc::downgrade(shared))),
        shared: shared.clone(),
    };
    assert!(!control.accepts_keyboard_input());
    assert_eq!(control.hp_requested_display(), None);
    route.encrypted();
    let mut stream = StreamConfig {
        generation: 1,
        ..Default::default()
    };
    stream.answer.video.width = 1920;
    stream.answer.video.height = 1080;
    route.activated(stream);
    assert!(control.before_present(1) && control.presented(1));
    assert!(control.accepts_input());
    assert_eq!(control.hp_requested_display(), Some(CURRENT));
    shared.pending.lock().unwrap().queue.clear(); // presentation notification
    (rfb, control)
}

#[test]
fn hp_writer_acceptance_and_single_unchanged_retry_are_observable() {
    let (rfb, control) = presented();
    let route = rfb.shared.advanced.route.as_ref().unwrap();
    control.resize_display(NEXT).unwrap();
    assert_eq!(control.hp_requested_display(), Some(CURRENT)); // admission only
    let signal = rfb
        .shared
        .pending
        .lock()
        .unwrap()
        .queue
        .pop_front()
        .unwrap()
        .input;
    assert!(matches!(signal, Input::Video(crate::video::Signal::Resize(req)) if req == NEXT));
    assert!(!route.begin_resize(NEXT, true).unwrap()); // remote drag
    assert_eq!(control.hp_requested_display(), Some(CURRENT));
    for attempt in [1, 2] {
        assert!(route.begin_resize(NEXT, false).unwrap());
        assert_eq!(control.hp_requested_display(), Some(NEXT));
        assert!(control.accepts_keyboard_input());
        assert!(!control.accepts_input());
        route.resize_done(false);
        assert!(control.accepts_input());
        assert_eq!(
            control.hp_requested_display(),
            Some(if attempt == 1 { CURRENT } else { NEXT })
        );
    }
    assert!(!route.begin_resize(NEXT, false).unwrap());
    control.disconnect();
    assert_eq!(control.hp_requested_display(), None);
    assert!(!control.accepts_keyboard_input());
}

fn chord(first: u8, added: u8, fresh: u8, queued: bool) -> Vec<u8> {
    let (rfb, control) = presented();
    let shared = &rfb.shared;
    let route = shared.advanced.route.as_ref().unwrap();
    let mut state = PointerState::default();
    let mut flush = || {
        let inputs = std::mem::take(&mut shared.pending.lock().unwrap().queue);
        for item in inputs {
            item.input.send(&rfb.outbound, shared, &mut state).unwrap();
        }
    };
    // Cover both races. The writer can lock after admission, or the
    // replacement can become visible before it drains blocked events.
    if queued {
        assert!(route.begin_resize(NEXT, false).unwrap());
    }
    control.pointer(2, 3, first).unwrap();
    control.scroll(2, 3, 0, 1).unwrap();
    control.scroll_pixels(2, 3, 0., 1.).unwrap();
    shared
        .queue(Input::Magnify {
            x: 2,
            y: 3,
            phase: 1,
            ratio: 1.,
            geometry: shared.geometry().2,
        })
        .unwrap();
    control.key(0xffc5, true).unwrap();
    control.key(0xffc5, false).unwrap();
    if !queued {
        assert!(route.begin_resize(NEXT, false).unwrap());
        flush();
    }
    route.resize_done(false);
    for buttons in [first, first | added, added, 0, fresh, 0] {
        control.pointer(2, 3, buttons).unwrap();
    }
    flush();
    std::mem::take(&mut rfb.outbound.lock().unwrap().inner)
}

#[test]
fn queued_pointer_and_scroll_cannot_escape_a_same_size_hp_rejection() {
    let mut count = 0;
    for row in include_str!("resize-wire.txt").lines() {
        let (fresh, expected) = row.split_once(' ').unwrap();
        let fresh = fresh.parse().unwrap();
        let expected = (0..expected.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(&expected[i..i + 2], 16).unwrap())
            .collect::<Vec<_>>();
        for first in 1..=7 {
            for added in 1..=7 {
                for queued in [true, false] {
                    assert_eq!(
                        chord(first, added, fresh, queued),
                        expected,
                        "first={first}, added={added}, fresh={fresh}, queued={queued}"
                    );
                    count += 1;
                }
            }
        }
    }
    assert_eq!(count, 294);
}
