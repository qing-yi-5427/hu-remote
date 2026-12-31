//! Reproduce v0.3.5 input behavior before and after a resize on an in-memory
//! transport. Reference bytes come from qa/native/wire-reference.mjs.
mod revocation;

use super::*;
use crate::{
    display::DisplayInfo,
    hp_control::{DisplayRequest, GateAction, StreamConfig, VideoCodec},
    video::{Route, VideoOptions},
};

const CURRENT: DisplayRequest = DisplayRequest::new(1920, 1080, 1);
const NEXT: DisplayRequest = DisplayRequest {
    native_pixels: true,
    ..DisplayRequest::new(1280, 720, 1)
};

fn display(flags: u32) -> DisplayInfo {
    DisplayInfo {
        flags,
        version: 5,
        current: 1,
        width: 1920,
        height: 1080,
        displays: vec![],
    }
}

fn opening(granted: bool) -> (MemoryRfb, SessionControl, StreamConfig) {
    let mut rfb = MemoryRfb::new();
    let video = VideoOptions::new(VideoCodec::H264, Arc::new(|_| {}));
    let access = &mut Arc::get_mut(&mut rfb.shared).unwrap().advanced;
    access.enabled = true;
    for tag in [14, 30, 32, 34] {
        access.bitmap[tag / 8] |= 0x80 >> (tag % 8);
    }
    access.route = Some(Route::new(granted, Some(video), Some(CURRENT)).unwrap());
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
    (rfb, control, stream)
}

fn activated(granted: bool) -> (MemoryRfb, SessionControl) {
    let (rfb, control, stream) = opening(granted);
    let route = rfb.shared.advanced.route.as_ref().unwrap();
    route.offered(stream.generation);
    assert!(route.activated(stream, Default::default()));
    (rfb, control)
}

fn presented() -> (MemoryRfb, SessionControl) {
    let (rfb, control) = activated(true);
    let shared = &rfb.shared;
    assert!(control.before_present(1) && control.presented(1));
    assert!(control.accepts_input());
    assert_eq!(control.hp_requested_display(), Some(CURRENT));
    shared.pending.lock().unwrap().queue.clear(); // presentation notification
    (rfb, control)
}

#[test]
fn frozen_capture_rejects_late_outputs_until_a_replacement_is_acknowledged() {
    let (rfb, control) = presented();
    let route = rfb.shared.advanced.route.as_ref().unwrap();
    let mut next = control.video_config().unwrap();
    assert!(!control.video_frozen(1));
    route.retire_picture();
    route.retire_picture(); // two reasons for the same recovery
    assert!(control.video_config().is_none());
    assert!(control.video_frozen(1));
    assert!(!control.before_present(1));
    assert!(!control.presented(1));
    for generation in [2, 3] {
        next.generation = generation;
        route.offered(next.generation);
        let stats = crate::hp_control::ControlStats {
            offers: generation,
            recoveries: generation - 1,
            last_recovery: Some(crate::hp_control::Failure::AssemblyGap),
            ..Default::default()
        };
        assert!(route.activated(next, stats));
        assert_eq!(control.video_control_stats(generation), Some(stats));
        assert_eq!(control.video_control_stats(generation - 1), None);
        assert!(control.before_present(generation));
        assert!(control.video_frozen(1));
        assert!(!control.video_frozen(generation));
        assert!(!control.before_present(1) && !control.presented(1));
        if generation == 2 {
            // The replacement itself fails before its first visible frame.
            route.retire_picture();
            assert!(!control.video_frozen(generation));
            assert!(!control.presented(generation));
        }
    }
    assert!(control.presented(3));
    assert!(!control.video_frozen(1));
    assert!(!control.video_frozen(2));
    route.retire_picture();
    assert!(control.video_frozen(3));
    route.close();
    assert!(!control.video_frozen(3));
}

#[test]
fn display_hold_can_release_the_same_generation_but_revokes_a_frozen_picture() {
    let (rfb, control) = activated(false);
    let route = rfb.shared.advanced.route.as_ref().unwrap();
    // No command 2 grant. A delayed DisplayInfo2 may release this picture
    // without resetting the decoder or requesting a new stream.
    assert!(!control.before_present(1));
    assert!(!control.video_frozen(1));
    assert_eq!(route.display_info(&display(5), (0, 0)), GateAction::Reveal);
    assert!(control.before_present(1) && control.presented(1));
    assert!(control.accepts_input());
    route.retire_picture();
    assert!(control.video_frozen(1));
    assert_eq!(route.display_info(&display(4), (0, 0)), GateAction::Hold);
    assert!(!control.video_frozen(1));
    assert!(!control.before_present(1));
    assert!(!control.accepts_keyboard_input());
    assert_eq!(route.display_info(&display(5), (0, 0)), GateAction::Restart);
    assert!(!control.video_frozen(1));
    assert!(!control.presented(1));
}

#[test]
fn lost_display_disowns_queued_answers_even_before_the_first_picture() {
    for presented_first in [false, true] {
        for answered_early in [false, true] {
            let (rfb, control, mut stream) = opening(false);
            let route = rfb.shared.advanced.route.as_ref().unwrap();
            // A physical report preceding all virtual evidence is normal.
            assert_eq!(route.display_info(&display(4), (0, 0)), GateAction::None);
            assert_eq!(route.display_info(&display(5), (0, 0)), GateAction::None);
            if presented_first {
                route.offered(1);
                assert!(route.activated(stream, Default::default()));
                assert!(control.before_present(1) && control.presented(1));
                assert!(route.begin_resize(NEXT, false).unwrap());
                stream.generation += 1;
            }
            let old = stream.generation;
            route.offered(old);
            if answered_early {
                assert!(route.activated(stream, Default::default()));
                assert!(control.before_present(old));
            }
            // The TCP reader updates ownership synchronously. No writer
            // signals are drained between these reports and the answer.
            assert_eq!(route.display_info(&display(4), (0, 0)), GateAction::Hold);
            assert_eq!(route.display_info(&display(5), (0, 0)), GateAction::Restart);
            assert_eq!(
                route
                    .progress
                    .generation
                    .load(std::sync::atomic::Ordering::Acquire),
                0
            );
            assert!(!route.activated(stream, Default::default()));
            assert!(control.video_config().is_none());
            assert!(!control.before_present(old) && !control.presented(old));
            assert!(!control.video_frozen(1));
            assert!(!control.accepts_keyboard_input() && control.exchange_permit().is_none());
            route.offered(old + 1);
            assert!(!route.activated(stream, Default::default())); // cannot consume the new slot
            stream.generation += 1;
            assert!(route.activated(stream, Default::default()));
            assert!(!route.activated(stream, Default::default())); // once only
            assert!(control.before_present(old + 1));
            assert!(control.exchange_permit().is_none());
            assert!(control.presented(old + 1));
            assert!(control.exchange_permit().is_some());
        }
    }
}

#[test]
fn an_offer_during_loss_or_before_a_second_loss_cannot_revive_the_display() {
    let (rfb, control) = activated(false);
    let route = rfb.shared.advanced.route.as_ref().unwrap();
    let mut stream = control.video_config().unwrap();
    route.display_info(&display(5), (0, 0));
    assert!(control.before_present(1) && control.presented(1));
    for generation in 2..=3 {
        if generation == 3 {
            route.offered(generation);
        }
        assert_eq!(route.display_info(&display(4), (0, 0)), GateAction::Hold);
        if generation == 2 {
            route.offered(generation);
        }
        assert_eq!(route.display_info(&display(5), (0, 0)), GateAction::Restart);
        stream.generation = generation;
        assert!(!route.activated(stream, Default::default()));
        assert!(!control.before_present(generation));
        assert!(!control.accepts_keyboard_input());
    }
    stream.generation = 4;
    route.offered(4);
    assert!(route.activated(stream, Default::default()));
    assert!(control.before_present(4) && control.presented(4));
    assert!(control.accepts_input());
}

#[test]
fn frozen_never_promotes_an_unacknowledged_first_picture() {
    let (rfb, control) = activated(true);
    let route = rfb.shared.advanced.route.as_ref().unwrap();
    assert!(control.before_present(1));
    route.retire_picture();
    assert!(!control.video_frozen(1));
    assert!(!control.presented(1));
}

#[test]
fn exchange_permit_survives_geometry_but_not_even_a_brief_read_only_transition() {
    let (rfb, control) = presented();
    let route = rfb.shared.advanced.route.as_ref().unwrap();
    let before = control.exchange_permit().unwrap();
    let (_other, another) = presented();
    assert!(before.valid_for(&control.clone()));
    assert!(!before.valid_for(&another));
    assert!(route.begin_resize(NEXT, false).unwrap());
    assert!(!control.accepts_input());
    assert!(before.valid());
    let during = control.exchange_permit().unwrap();
    route.resize_done(false);
    assert!(before.valid() && during.valid());
    control.set_view_only(true).unwrap();
    assert!(control.exchange_permit().is_none());
    control.set_view_only(false).unwrap();
    let current = control.exchange_permit().unwrap();
    assert!(!before.valid() && !during.valid() && current.valid());
    control.disconnect();
    assert!(!current.valid());
    assert!(control.exchange_permit().is_none());
}

#[test]
fn exchange_permit_cannot_cross_virtual_ownership_loss_or_keep_a_session_alive() {
    let (rfb, control) = activated(false);
    assert!(control.exchange_permit().is_none());
    let route = rfb.shared.advanced.route.as_ref().unwrap();
    route.display_info(&display(5), (0, 0));
    assert!(control.before_present(1) && control.presented(1));
    let original = control.exchange_permit().unwrap();
    let mut next = control.video_config().unwrap();
    route.retire_picture();
    assert!(original.valid()); // Decoder recovery alone preserves authority.
    assert_eq!(route.display_info(&display(4), (0, 0)), GateAction::Hold);
    assert!(!original.valid());
    assert!(control.exchange_permit().is_none());
    assert_eq!(route.display_info(&display(5), (0, 0)), GateAction::Restart);
    next.generation = 2;
    route.offered(next.generation);
    assert!(route.activated(next, Default::default()));
    assert!(control.before_present(2));
    assert!(control.exchange_permit().is_none());
    assert!(control.presented(2));
    let restored = control.exchange_permit().unwrap();
    assert!(restored.valid() && !original.valid());
    let weak = Arc::downgrade(&rfb.shared);
    drop(control);
    drop(rfb);
    assert!(weak.upgrade().is_none());
    assert!(!restored.valid());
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
