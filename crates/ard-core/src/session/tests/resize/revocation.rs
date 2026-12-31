//! Authorization can disappear and return before the writer gets a turn.
use super::*;
use crate::StudioEvent;

fn writable() -> (MemoryRfb, SessionControl) {
    let (rfb, control, stream) = opening(false);
    let route = rfb.shared.advanced.route.as_ref().unwrap();
    route.display_info(&display(5), (0, 0));
    route.offered(stream.generation);
    assert!(route.activated(stream, Default::default()));
    assert!(control.before_present(1) && control.presented(1));
    let mut pending = rfb.shared.pending.lock().unwrap();
    pending.queue.clear();
    pending.video_tick = Some(Instant::now() + Duration::from_secs(60));
    drop(pending);
    (rfb, control)
}

#[test]
fn classic_confirmation_survives_neither_resize_roundtrip_nor_display_change() {
    let mut rfb = MemoryRfb::new();
    let c = SessionControl {
        _lifetime: Arc::new(ControlLifetime(Arc::downgrade(&rfb.shared))),
        shared: rfb.shared.clone(),
    };
    assert!(c.exchange_permit().is_none());
    assert!(c.typing_permit().is_none());
    rfb.receive(&[(0, [0, 0, 2, 1], &[0; 8])]).unwrap();
    let _ = rfb.frame();
    rfb.outbound.lock().unwrap().inner.clear();
    let grant = c.typing_permit().unwrap();
    c.type_text_with_permit("A", &grant).unwrap();
    rfb.write_input(rfb.next_transfer());
    assert_eq!(rfb.outbound.lock().unwrap().inner.len(), 16);
    rfb.outbound.lock().unwrap().inner.clear();
    c.type_text_with_permit("B", &grant).unwrap();
    let queued = rfb.next_transfer();
    rfb.shared.set_dimensions(4, 1);
    rfb.shared.set_dimensions(2, 1);
    assert!(!grant.valid_for(&c));
    rfb.write_input(queued);
    assert!(rfb.outbound.lock().unwrap().inner.is_empty());
    assert!(c.typing_permit().is_none());
    rfb.receive(&[(0, [0, 0, 2, 1], &[1; 8])]).unwrap();
    let _ = rfb.frame();
    let grant = c.typing_permit().unwrap();
    let display = &rfb.shared.advanced.current;
    let original = display.id();
    display.report(original);
    assert!(grant.valid_for(&c));
    display.report(7);
    assert!(!grant.valid_for(&c));
    display.report(original);
    assert!(c.type_text_with_permit("C", &grant).is_err());
    assert!(c.typing_permit().is_some());
}

#[test]
fn audio_before_reveal_is_discarded_and_hints_only_the_authorized_generation() {
    use crate::hp_media::{AudioFrame, MediaEvent, MediaStamp};
    let (rfb, c) = activated(true);
    let route = rfb.shared.advanced.route.as_ref().unwrap();
    let deliver = route
        .progress
        .callback(Arc::new(|_| panic!("audio crossed the gate")));
    let now = Instant::now();
    let packet = |generation| {
        MediaEvent::Audio(AudioFrame {
            generation,
            seq: 0,
            timestamp: 0,
            data: vec![0],
            first_at: now,
            lost: 0,
            stamp: MediaStamp::arrival(now),
            arrivals: Default::default(),
        })
    };
    deliver(packet(1));
    assert!(!c.had_audio_before_reveal(1));
    assert!(c.before_present(1) && c.presented(1));
    assert!(c.had_audio_before_reveal(1));
    let mut next = c.video_config().unwrap();
    next.generation = 2;
    route.offered(2);
    assert!(route.activated(next, Default::default()));
    deliver(packet(1));
    assert!(c.before_present(2) && c.presented(2));
    assert!(!c.had_audio_before_reveal(1) && !c.had_audio_before_reveal(2));
}

#[test]
fn same_generation_repair_never_revives_confirmation_or_queued_confirmed_text() {
    let (rfb, c) = writable();
    let permit = c.typing_permit().unwrap();
    let exchange = c.exchange_permit().unwrap();
    c.video_interrupted(2);
    assert!(c.presented(1) && permit.valid_for(&c));
    c.type_text_with_permit("A", &permit).unwrap();
    let queued = rfb.next_transfer();
    c.video_interrupted(1);
    assert!(c.typing_permit().is_none());
    assert!(c.before_present(1) && c.typing_permit().is_none());
    assert!(c.presented(1) && c.typing_permit().is_some());
    assert!(!permit.valid_for(&c) && exchange.valid());
    rfb.outbound.lock().unwrap().inner.clear();
    rfb.write_input(queued);
    assert!(rfb.outbound.lock().unwrap().inner.is_empty());
}

#[test]
fn retained_picture_and_unacknowledged_replacement_cannot_authorize_text() {
    let (rfb, c) = writable();
    let route = rfb.shared.advanced.route.as_ref().unwrap();
    let mut next = c.video_config().unwrap();
    let first = c.typing_permit().unwrap();
    route.retire_picture();
    assert!(!first.valid_for(&c));
    assert!(c.typing_permit().is_none());
    next.generation = 2;
    route.offered(2);
    assert!(route.activated(next, Default::default()));
    assert!(c.typing_permit().is_none());
    assert!(c.before_present(2));
    assert!(c.typing_permit().is_none());
    assert!(c.presented(2));
    assert!(c.typing_permit().is_some());
    assert!(!first.valid_for(&c));
}

fn replace_display(rfb: &MemoryRfb, c: &SessionControl) {
    let route = rfb.shared.advanced.route.as_ref().unwrap();
    let mut stream = c.video_config().unwrap();
    assert_eq!(route.display_info(&display(4), (0, 0)), GateAction::Hold);
    assert_eq!(route.display_info(&display(5), (0, 0)), GateAction::Restart);
    stream.generation += 1;
    route.offered(stream.generation);
    assert!(route.activated(stream, Default::default()));
    assert!(c.before_present(stream.generation) && c.presented(stream.generation));
    // Don't let the writer observe the temporary denial. Leave all
    // user-originated inputs in the queue in their original order.
    rfb.shared
        .pending
        .lock()
        .unwrap()
        .queue
        .retain(|q| !matches!(q.input, Input::Video(_)));
    assert!(c.accepts_keyboard_input());
}

#[test]
fn queued_publications_do_not_cross_a_restored_grant() {
    for display_lost in [true, false] {
        let (rfb, c) = writable();
        let grant = c.typing_permit().unwrap();
        c.sync_clipboard_text("background").unwrap();
        c.clipboard("manual").unwrap();
        c.clipboard_image(b"\x89PNG\r\n\x1a\nfixture".to_vec())
            .unwrap();
        c.type_text("typed").unwrap();
        c.type_text_with_permit("confirmed", &grant).unwrap();
        c.request_clipboard().unwrap();
        c.request_image().unwrap();
        let first = rfb.next_transfer();
        if display_lost {
            replace_display(&rfb, &c);
        } else {
            c.set_view_only(true).unwrap();
            c.set_view_only(false).unwrap();
        }
        assert!(
            c.type_text_with_permit("stale confirmation", &grant)
                .is_err()
        );
        rfb.write_input(first);
        for _ in 1..7 {
            rfb.write_input(rfb.next_transfer());
        }
        assert!(rfb.outbound.lock().unwrap().inner.is_empty());
        for _ in 0..2 {
            assert!(matches!(
                rfb.events.try_recv(),
                Ok(Event::ClipboardUnavailable)
            ));
        }
        rfb.no_frame();
        assert!(!rfb.shared.advanced.reads.lock().unwrap().front().0);
        if !display_lost {
            rfb.write_input(rfb.next_transfer());
            rfb.write_input(rfb.next_transfer());
            rfb.outbound.lock().unwrap().inner.clear();
        }
        c.type_text_with_permit("A", &c.typing_permit().unwrap())
            .unwrap();
        rfb.write_input(rfb.next_transfer());
        assert_eq!(rfb.outbound.lock().unwrap().inner.len(), 16);
    }
}

#[test]
fn a_clipboard_body_cannot_reacquire_its_grant_before_or_during_decode() {
    for during_decode in [true, false] {
        let (mut rfb, c) = writable();
        c.request_clipboard().unwrap();
        rfb.write_input(rfb.next_transfer());
        let prior = rfb.shared.advanced.reads.lock().unwrap().grant().unwrap();
        replace_display(&rfb, &c);
        if during_decode {
            rfb.shared
                .complete_read(true, Some((41, Event::Clipboard("old".into()), prior)));
        } else {
            rfb.receive_encrypted(&crate::exchange::text_message(41, "old").unwrap())
                .unwrap();
        }
        assert!(matches!(
            rfb.events.try_recv(),
            Ok(Event::ClipboardUnavailable)
        ));
        assert_eq!(rfb.shared.clipboard_id.load(Ordering::Acquire), 0);
        c.request_clipboard().unwrap();
        rfb.write_input(rfb.next_transfer());
        rfb.receive_encrypted(&crate::exchange::text_message(42, "new").unwrap())
            .unwrap();
        assert!(matches!(rfb.events.try_recv(), Ok(Event::Clipboard(t)) if t == "new"));
        assert_eq!(rfb.shared.clipboard_id.load(Ordering::Acquire), 42);
        rfb.no_frame();
    }
}

fn download_begin(rfb: &mut MemoryRfb, size: u64) {
    rfb.write_input(rfb.next_transfer());
    let mut body = vec![0; 106];
    body[0] = 1;
    body[42..50].copy_from_slice(&size.to_be_bytes());
    body[101] = 1;
    body[104] = b'x';
    rfb.file_packet(101, &body);
}

fn assert_cancelled(rfb: &MemoryRfb) {
    assert!(matches!(
        rfb.events.try_recv(),
        Ok(Event::Studio(StudioEvent::TransferError(_)))
    ));
    assert!(rfb.shared.advanced.transfer.lock().unwrap().is_none());
    rfb.no_frame();
}

#[test]
fn resumed_display_cannot_append_or_finish_an_old_download() {
    for staged in [false, true] {
        for before_end in [false, true] {
            let (mut rfb, c) = writable();
            let receipt = if staged {
                Some(c.download_writer("/x".into(), Vec::new()).unwrap())
            } else {
                c.download_file("/x".into()).unwrap();
                None
            };
            download_begin(&mut rfb, if before_end { 0 } else { 1 });
            let cancel = rfb
                .shared
                .advanced
                .transfer
                .lock()
                .unwrap()
                .as_ref()
                .unwrap()
                .cancel();
            rfb.outbound.lock().unwrap().inner.clear();
            replace_display(&rfb, &c);
            if before_end {
                rfb.file_packet(104, &[]);
            } else {
                rfb.file_packet(102, &[0, 0, 0, 1, 42]);
            }
            assert_cancelled(&rfb);
            assert_eq!(rfb.outbound.lock().unwrap().inner, cancel);
            if let Some(receipt) = receipt {
                let token = receipt.token();
                assert!(receipt.take(token).is_none());
            }
            c.download_file("/x".into()).unwrap();
            rfb.feed_download(b"next", b"");
            assert!(
                matches!(rfb.events.try_recv(), Ok(Event::Studio(StudioEvent::Downloaded{data,..})) if data == b"next")
            );
        }
    }
}

#[test]
fn dequeued_file_chunk_and_completed_private_stage_keep_their_original_grant() {
    let (mut rfb, c) = writable();
    c.upload_file("x".into(), "/".into(), vec![1; 256], 0)
        .unwrap();
    rfb.write_input(rfb.next_transfer());
    let cancel = rfb
        .shared
        .advanced
        .transfer
        .lock()
        .unwrap()
        .as_ref()
        .unwrap()
        .cancel();
    rfb.outbound.lock().unwrap().inner.clear();
    let queued = rfb.next_transfer();
    assert!(matches!(queued, Input::FileChunk(..)));
    replace_display(&rfb, &c);
    rfb.write_input(queued);
    assert_cancelled(&rfb);
    assert_eq!(rfb.outbound.lock().unwrap().inner, cancel);
    let receipt = c.download_writer("/x".into(), Vec::new()).unwrap();
    rfb.feed_download(b"private", b"");
    let finish = rfb.next_transfer();
    assert!(matches!(finish, Input::FinishDownload(_)));
    replace_display(&rfb, &c);
    rfb.write_input(finish);
    assert_cancelled(&rfb);
    let token = receipt.token();
    assert!(receipt.take(token).is_none());
}
