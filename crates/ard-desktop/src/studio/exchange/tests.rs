// SPDX-License-Identifier: MPL-2.0
// Ported from vendor/viewer/ard. See vendor/viewer/LICENSE.

//! All controls in these tests are isolated state objects. The optional
//! Win32 integration test lives in a separate process in isolated.rs.
use super::*;
use crate::clipboard::ClipboardReply;
use std::sync::atomic::Ordering;

fn text(body: &str) -> ClipboardReply {
    ClipboardReply::from_text(body.to_owned())
}

#[test]
fn delayed_text_and_expired_image_cannot_satisfy_the_next_panel_request() {
    let x = ImageSync::default();
    let now = Instant::now();
    x.request(Read::Automatic, 10, now);
    assert!(x.begin_manual(Read::Finder, 11, now));
    assert!(x.text(text("/older/file")).is_none());
    assert!(x.0.borrow().reply.is_none());
    assert!(x.text(text("/current/file")).is_none());
    {
        let mut flow = x.0.borrow_mut();
        let (ticket, reply) = flow.reply.take().unwrap();
        assert_eq!(ticket.kind, Read::Finder);
        assert!(matches!(reply,Reply::Text(ref t) if t.as_str()=="/current/file"));
        flow.retire(true);
    }
    assert!(x.begin_manual(Read::Image, 12, now));
    x.0.borrow_mut().retire(true);
    assert!(x.begin_manual(Read::Preview, 13, now));
    x.0.borrow_mut().image("image/png", vec![1], now);
    assert!(x.0.borrow().reply.is_none());
    x.text(text("safe"));
    let (ticket, reply) = x.0.borrow_mut().reply.take().unwrap();
    assert_eq!(ticket.kind, Read::Preview);
    assert!(matches!(reply,Reply::Text(t) if t.as_str()=="safe"));
}

#[test]
fn original_desktop_allows_panel_images_without_changing_text_sync() {
    let images = ImageSync::default();
    images.manual_images_only();
    let now = Instant::now();
    images.local_image(9);
    assert!(!images.syncs_images());
    assert!(images.0.borrow().publishing.is_none());
    images.request(Read::Automatic, 9, now);
    images.0.borrow_mut().image("image/png", vec![1], now);
    assert!(images.completed());
    assert!(images.0.borrow().reply.is_none());
    images.request(Read::Automatic, 9, now);
    assert!(images.text(text("hello")).is_some());
    assert!(images.begin_manual(Read::Image, 9, now));
    images.0.borrow_mut().image("image/png", vec![1], now);
    assert!(matches!(
        images.0.borrow_mut().reply.take(),
        Some((_, Reply::Image(..)))
    ));
}

#[test]
fn disable_or_newer_clipboard_revokes_workers_and_pending_paste() {
    for cancel in 0..4 {
        let x = ImageSync::default();
        x.start(Some(10));
        x.local_image(10);
        assert!(x.0.borrow().publishing.is_none());
        x.local_image(11);
        let version = x.0.borrow().revision.clone();
        let start = version.load(Ordering::Acquire);
        assert!(!x.paste(11));
        assert_eq!(version.load(Ordering::Acquire), start);
        assert_eq!(x.0.borrow().publishing.unwrap().kind, Purpose::Paste);
        assert!(!x.allows_automatic());
        match cancel {
            0 => x.pause(),
            1 => x.new_text(),
            2 => x.local_image(12),
            _ => x.cancel_paste(),
        }
        assert_ne!(version.load(Ordering::Acquire), start);
        x.0.borrow_mut().complete(11, [0; 32]);
        assert!(x.take_paste().is_none());
        if cancel == 2 {
            assert_eq!(x.0.borrow().publishing.unwrap().sequence, 12);
        }
    }
}

#[test]
fn stale_paste_guards_cannot_cancel_a_new_generation_or_publish_after_timeout() {
    let x = ImageSync::default();
    assert!(!x.paste(11));
    let stale = x.guard(11);
    assert!(stale.current());
    let req = x.0.borrow().publishing.unwrap();
    assert!(req.current(11, Instant::now()));
    assert!(!req.current(12, Instant::now()));
    assert!(!req.current(11, Instant::now() + PASTE_TIMEOUT));
    x.new_text();
    assert!(!x.paste(11));
    assert!(!stale.current());
    drop(stale);
    assert_eq!(x.pending_paste(), Some(11));
    let guard = x.guard(11);
    drop(guard);
    assert!(x.pending_paste().is_none());
    x.0.borrow_mut().complete(11, [7; 32]);
    assert!(x.take_paste().is_none());
    assert!(!x.paste(12));
    let guard = x.guard(12);
    x.0.borrow_mut().complete(12, [25; 32]);
    drop(guard);
    assert!(x.take_paste().is_none());
    assert!(x.paste(12)); // already submitted to the same session
}

#[test]
fn each_attempt_gets_one_busy_retry_even_if_the_clipboard_did_not_change() {
    let mut exchange = Exchange::new(0);
    for _ in 0..2 {
        assert!(!exchange.images.paste(32));
        exchange.failure(Kind::LocalImage(32), Failure::Busy);
        let generation = exchange.images.0.borrow().generation();
        assert_eq!(exchange.retry.map(|r| r.0), Some(generation));
        assert_eq!(exchange.images.pending_paste(), Some(32));
        exchange.images.cancel_paste();
    }
    assert!(!exchange.images.paste(32));
    for _ in 0..2 {
        exchange.failure(Kind::LocalImage(32), Failure::Busy);
    }
    assert!(exchange.retry.is_none());
    assert!(exchange.images.pending_paste().is_none());
}

#[test]
fn explicit_paste_of_baseline_waits_for_image_then_fires_once() {
    let x = ImageSync::default();
    x.start(Some(22));
    assert!(!x.paste(22));
    assert!(x.take_paste().is_none());
    x.0.borrow_mut().complete(22, [8; 32]);
    assert!(!x.allows_automatic());
    assert_eq!(x.take_paste(), Some(22));
    assert!(x.take_paste().is_none());
    assert!(x.paste(22));
    assert!(x.0.borrow().publishing.is_none());
    assert!(x.allows_automatic());
}

#[test]
fn revocation_rebaselines_images_without_forgetting_replies_in_flight() {
    let x = ImageSync::default();
    let now = Instant::now();
    x.start(Some(8));
    assert!(!x.paste(9));
    x.0.borrow_mut().complete(9, [7; 32]);
    assert_eq!(x.take_paste(), Some(9));
    x.pause();
    assert!(x.paste(9)); // Focus loss alone is not a different copy.
    x.request(Read::Copy, 9, now);
    x.0.borrow_mut().published = Some(10);
    x.revoke();
    assert_eq!(x.published(), None);
    assert_eq!(x.0.borrow().local_hash, None);
    assert_eq!(x.0.borrow().remote_hash, None);
    x.start(Some(9));
    x.local_image(9);
    assert!(x.0.borrow().publishing.is_none());
    assert!(!x.paste(9));
    assert_eq!(x.pending_paste(), Some(9));
    x.cancel_paste();
    assert!(x.begin_manual(Read::Finder, 9, now));
    assert!(x.text_at(text("stale"), now).is_none());
    assert!(x.0.borrow().reply.is_none());
    assert!(x.text_at(text("current"), now).is_none());
    assert!(matches!(x.0.borrow_mut().reply.take(), Some((_, Reply::Text(v))) if *v == "current"));
}

#[test]
fn a_discarded_image_consumes_one_slot_but_never_a_following_read() {
    let x = ImageSync::default();
    let now = Instant::now();
    for _ in 0..100 {
        assert!(x.begin_manual(Read::Image, 1, now));
        x.revoke();
        x.discard_image_reply();
    }
    x.request(Read::Copy, 1, now);
    x.request(Read::Automatic, 2, now);
    x.revoke();
    x.discard_image_reply();
    x.request(Read::Copy, 3, now);
    assert!(x.text_at(text("old second"), now).is_none());
    assert!(matches!(x.text_at(text("new"), now), Some(ClipboardReply::Text(v)) if *v == "new"));
    assert!(
        x.retry_text(now + COPY_DELAY, |_, _| panic!("unexpected retry"))
            .is_none()
    );
}

#[test]
fn manual_read_is_serialized_and_rejected_enqueue_releases_its_slot() {
    let x = ImageSync::default();
    let now = Instant::now();
    assert!(x.begin_manual(Read::Image, 33, now));
    assert!(!x.begin_manual(Read::Finder, 33, now));
    x.0.borrow_mut().reject_last();
    assert!(x.allows_automatic());
    x.request(Read::Copy, 33, now);
    x.pause();
    assert!(x.text(text("late copy")).is_none());
    x.request(Read::Copy, 33, now);
    assert!(matches!(
        x.text(text("foreground copy")),
        Some(ClipboardReply::Text(_))
    ));
    x.request(Read::Automatic, 33, now);
    x.pause();
    assert!(x.text(text("late")).is_none());
    x.request(Read::Automatic, 33, now);
    x.0.borrow_mut().blocked = true;
    x.0.borrow_mut().image("image/jpeg", vec![1, 2, 3], now);
    assert!(x.completed());
    assert!(!x.completed());
    assert!(x.0.borrow().reply.is_none());
}

#[test]
fn active_windows_publication_suspends_polling_and_rejects_echo() {
    let x = ImageSync::default();
    x.0.borrow_mut().applying = true;
    assert!(x.blocked());
    assert!(!x.allows_automatic());
    x.0.borrow_mut().published = Some(93);
    x.local_image(93);
    assert!(x.0.borrow().publishing.is_none());
    x.0.borrow_mut().applying = false;
    assert_eq!(x.published(), Some(93));
    assert!(x.allows_automatic());
    let hash = [19u8; 32];
    assert!(!worker::should_write(hash, Some(hash), None, false, false));
    assert!(!worker::should_write(hash, None, Some(hash), false, false));
    assert!(!worker::should_write(hash, None, None, false, true));
    assert!(worker::should_write(hash, None, None, false, false));
    assert!(worker::should_write(hash, None, Some(hash), true, false));
}

#[test]
fn ambiguity_signal_neither_completes_nor_consumes_a_current_read() {
    let now = Instant::now();
    let x = ImageSync::default();
    x.request(Read::Copy, 5, now);
    for _ in 0..3 {
        x.0.borrow_mut().ambiguous(now);
    }
    let mut retries = 0;
    for step in 1..6 {
        x.retry_text(now + COPY_DELAY * step, |kind, seq| {
            assert_eq!((kind, seq), (Read::Copy, 5));
            retries += 1;
            true
        });
    }
    assert_eq!(retries, 1);
    assert!(matches!(x.text(text("verified")), Some(ClipboardReply::Text(t)) if *t == "verified"));
    assert!(x.text(text("duplicate")).is_none());
    x.0.borrow_mut().ambiguous(now);
    assert!(x.retry_text(now + COPY_DELAY, |_, _| panic!()).is_none());
}

#[test]
fn ambiguous_reply_only_rechecks_a_live_read_and_consumes_the_duplicate() {
    let now = Instant::now();
    for initial in [Read::Baseline, Read::Automatic, Read::Copy] {
        for payload in ["text", "image", "too-large"] {
            let x = ImageSync::default();
            x.request(initial, 41, now);
            x.reserve_copy();
            x.request(Read::Copy, 41, now);
            let retry = |at| {
                let mut sent = 0;
                let delay = x.retry_text(at, |kind, seq| {
                    assert_eq!((kind, seq), (Read::Copy, 41));
                    sent += 1;
                    true
                });
                (delay, sent)
            };
            assert_eq!(retry(now), (None, 0));
            match payload {
                "text" => assert!(x.text(text("ambiguous")).is_none()),
                "image" => x.0.borrow_mut().image("image/png", vec![7], Instant::now()),
                _ => assert!(x.text(ClipboardReply::TooLarge).is_none()),
            }
            assert!(x.0.borrow().reply.is_none());
            let after = Instant::now();
            let (Some(delay), 0) = retry(after) else {
                panic!("one recheck must be armed")
            };
            assert!(delay <= COPY_DELAY);
            assert_eq!(retry(after + COPY_DELAY), (None, 1));
            assert_eq!(retry(after + COPY_DELAY * 2), (None, 0));
            assert!(
                matches!(x.text(text("verified")), Some(ClipboardReply::Text(t)) if *t == "verified")
            );
            assert!(x.begin_manual(Read::Preview, 41, after));
            assert!(x.text(text("late duplicate")).is_none());
            assert!(x.0.borrow().reply.is_none());
            assert!(x.text(text("preview")).is_none());
            let (ticket, response) = x.0.borrow_mut().reply.take().unwrap();
            assert_eq!(ticket.kind, Read::Preview);
            assert!(matches!(response, Reply::Text(t) if *t == "preview"));
            assert!(
                x.0.borrow_mut()
                    .recheck(after + COPY_DELAY, true, |_| panic!())
                    .is_none()
            );
        }
    }
}

#[test]
fn recheck_does_not_extend_expiry_or_survive_replacement_pause_or_early_success() {
    let now = Instant::now();
    for abort in ["expiry", "replacement", "pause", "success", "denied"] {
        let x = ImageSync::default();
        x.request(Read::Automatic, 11, now);
        x.request(Read::Automatic, 11, now);
        assert!(x.text(text("ambiguous")).is_none());
        let after = Instant::now() + COPY_DELAY;
        match abort {
            "expiry" => {
                x.retry_text(now + Read::Automatic.timeout(), |_, _| panic!());
            }
            "replacement" => x.request(Read::Copy, 11, now),
            "pause" => x.pause(),
            "success" => assert!(x.text(text("verified")).is_some()),
            "denied" => {
                x.retry_text(after, |_, _| false);
            }
            _ => unreachable!(),
        }
        assert!(x.retry_text(after, |_, _| panic!()).is_none());
    }
}

#[test]
fn panel_recheck_uses_the_matching_kind_and_does_not_consume_an_unrelated_text() {
    let now = Instant::now();
    for kind in [Read::Image, Read::Finder, Read::Receive, Read::Preview] {
        let x = ImageSync::default();
        x.request(Read::Automatic, 14, now);
        assert!(x.begin_manual(kind, 14, now));
        assert!(x.text(text("ambiguous")).is_none());
        let due = Instant::now() + COPY_DELAY;
        assert!(x.retry_text(due, |_, _| panic!()).is_none());
        let mut sent = Vec::new();
        x.0.borrow_mut().recheck(due, true, |ticket| {
            sent.push((ticket.kind, ticket.sequence, ticket.deadline));
            true
        });
        assert_eq!(sent, [(kind, 14, now + kind.timeout())]);
        x.0.borrow_mut().retire(true);
        x.request(Read::Copy, 15, now);
        assert!(x.text(text("panel")).is_none());
        assert!(x.text(text("late duplicate")).is_none());
        assert!(matches!(x.text(text("new")), Some(ClipboardReply::Text(t)) if *t == "new"));
    }
}

#[test]
fn reply_backpressure_caps_tombstones_and_reopens_after_a_reply() {
    let x = ImageSync::default();
    for _ in 0..48 {
        assert!(x.allows_automatic());
        x.request(Read::Automatic, 41, Instant::now());
    }
    assert!(!x.allows_automatic());
    assert!(!x.begin_manual(Read::Image, 41, Instant::now()));
    assert!(x.text(text("old")).is_none());
    assert!(x.allows_automatic());
}

#[test]
#[ignore = "run node qa/native/exchange_windows/compare.mjs"]
fn js_v035() {
    let fixture =
        std::fs::read_to_string(std::env::var_os("HU_EXCHANGE_VECTORS").expect("fixture path"))
            .unwrap();
    let mut count = 0;
    for line in fixture.lines() {
        let r: serde_json::Value = serde_json::from_str(line).unwrap();
        let x = ImageSync::default();
        let flag = |name: &str| r[name].as_bool().unwrap();
        x.start(Some(r["base"].as_u64().unwrap() as u32));
        x.0.borrow_mut().blocked = !flag("allowed");
        if flag("offered") {
            if flag("explicit") {
                x.paste(2);
            } else {
                x.local_image(2);
            }
        }
        let reads = u32::from(x.0.borrow().publishing.is_some());
        let mut uploads = 0_u32;
        if reads > 0 {
            match r["change"].as_str().unwrap() {
                "newer" => x.local_image(3),
                "text" => x.new_text(),
                "focus" => {
                    x.pause();
                    x.0.borrow_mut().blocked = true;
                }
                _ => {}
            }
            x.0.borrow_mut().complete(2, [0; 32]);
            if x.0.borrow().delivered == Some(2) {
                uploads += 1;
            }
            x.take_paste();
        }
        let mut writes = 0_u32;
        for _ in 0..2 {
            if x.allows_automatic() {
                let mut f = x.0.borrow_mut();
                let hash = [r["remote"].as_u64().unwrap() as u8; 32];
                if worker::should_write(hash, f.local_hash, f.remote_hash, false, false) {
                    writes += 1;
                }
                f.remote_hash = Some(hash);
                f.local_hash = None;
            }
        }
        assert_eq!(r["reads"], reads, "{line}");
        if reads > 0 && r["change"] == "focus" && !flag("explicit") {
            // v0.4.2 allows the selected viewer's automatic publication
            // to finish in the background. Explicit pastes still cancel.
            assert_eq!(r["uploads"], 0);
            assert!(!flag("sent"));
            assert_eq!(uploads, 1, "{line}");
        } else {
            assert_eq!(r["uploads"], uploads, "{line}");
            assert_eq!(flag("sent"), uploads != 0, "{line}");
        }
        assert_eq!(r["writes"], writes, "{line}");
        count += 1;
    }
    assert_eq!(count, 192);
    println!("v0.3.5 image clipboard differential: {count} scenarios");
    copy_vectors();
}

/// Both Copy and Cut have already been translated to the same action by
/// the keyboard handler. Count requests and the accepted text at each phase.
fn copy_vectors() {
    let fixture = std::fs::read_to_string(std::env::var_os("HU_COPY_VECTORS").unwrap()).unwrap();
    let cases: Vec<serde_json::Value> = serde_json::from_str(&fixture).unwrap();
    assert_eq!(cases.len(), 224);
    let mut legacy_background = (0, 0);
    for r in &cases {
        let now = Instant::now();
        let x = ImageSync::default();
        let mut pulls = 0;
        let mut writes = Vec::new();
        if r["previous"] != "none" {
            let prior = if r["previous"] == "copy" {
                Read::Copy
            } else {
                Read::Automatic
            };
            x.request(prior, 41, now);
            pulls += 1;
        }
        x.reserve_copy();
        x.request(Read::Copy, 41, now);
        pulls += 1;
        let before_blur = pulls;
        let blur = r["blur"].as_bool().unwrap();
        if blur {
            x.pause();
        }
        match r["payload"].as_str().unwrap() {
            "text" => assert!(x.text_at(text("ambiguous"), now).is_none()),
            "image" => x.0.borrow_mut().image("image/png", vec![1], now),
            "large" => assert!(x.text_at(ClipboardReply::TooLarge, now).is_none()),
            "none" => (),
            _ => unreachable!(),
        }
        let deadline = now + Duration::from_millis(r["delay"].as_u64().unwrap());
        let recheck = |time: Instant, pulls: &mut i32| {
            x.retry_text(time, |kind, seq| {
                assert_eq!((kind, seq), (Read::Copy, 41));
                *pulls += 1;
                true
            });
        };
        recheck(deadline.min(now + COPY_DELAY), &mut pulls);
        if let Some(ClipboardReply::Text(s)) = x.text_at(text("verified"), deadline) {
            writes.push(s.to_string());
        }
        if pulls > 2 {
            assert!(x.text_at(text("late duplicate"), deadline).is_none());
        }
        recheck(deadline + COPY_DELAY + Duration::from_millis(1), &mut pulls);
        if blur {
            // A late Mac reply used to be allowed to replace local text.
            // Require zero further requests and writes after losing focus.
            legacy_background.0 += i32::from(r["pulls"].as_i64().unwrap() > 2);
            legacy_background.1 += r["writes"].as_array().unwrap().len();
            assert_eq!(pulls, before_blur, "{r}");
            assert!(writes.is_empty(), "{r}");
        } else {
            assert_eq!(r["pulls"], pulls, "{r}");
            assert_eq!(r["writes"], serde_json::json!(writes), "{r}");
        }
    }
    assert_eq!(legacy_background, (72, 98));
    println!(
        "v0.3.5 copy recheck differential: {} scenarios",
        cases.len()
    );
}

mod limits;

fn synthetic_session() -> ard_core::Session {
    use ard_core::{
        AdvancedOptions, Authentication, ConnectCancellation, ConnectionOptions, DisplayMode,
        FrameQuality, connect_advanced_direct,
    };
    let port = std::env::var("HU_EXCHANGE_PEER_PORT")
        .expect("synthetic peer port")
        .parse()
        .unwrap();
    connect_advanced_direct(
        ConnectionOptions {
            host: "127.0.0.1".to_owned(),
            port,
            identity: None,
            auth: Authentication::MacAccount {
                username: "fixture".to_owned(),
                password: "fixture-pass".to_owned(),
            },
        },
        &ConnectCancellation::default(),
        DisplayMode::Shared,
        |_| FrameQuality::FullColor,
        AdvancedOptions::default(),
    )
    .unwrap()
}

#[test]
#[ignore = "run python -B qa/native/exchange_windows/loopback.py for the isolated local peer"]
fn encrypted_loopback() {
    use ard_core::{Event, PreparedClipboardImage};
    let session = synthetic_session();
    let c = &session.control;
    let ctx = egui::Context::default();
    let mut exchange = Exchange::new(0);
    // No clipboard backend or display. All file paths are private temp files.
    let tmp = tempfile::tempdir().unwrap();
    let profile = Profile {
        username: "fixture".to_owned(),
        ..Profile::default()
    };
    for (enabled, send, receive) in [
        (false, true, true),
        (true, true, false),
        (true, false, true),
    ] {
        let mut options = profile.clone();
        options.clipboard = enabled;
        options.clipboard_to_mac = send;
        options.clipboard_to_windows = receive;
        exchange.setup(&ctx, c, &options);
        assert!(exchange.writable_for(c)); // files still available
        assert_eq!(exchange.to_mac, enabled && send);
        assert_eq!(exchange.to_windows, enabled && receive);
    }
    exchange.setup(&ctx, c, &profile);
    assert!(exchange.writable_for(c));
    let deadline = Instant::now() + Duration::from_secs(30);
    let keep_frame = std::cell::Cell::new(false);
    let next = || loop {
        assert!(
            Instant::now() < deadline,
            "timed out waiting for the synthetic peer"
        );
        match session.recv_event(Duration::from_secs(3)).unwrap() {
            Event::FrameReady if !keep_frame.get() => {
                if let Some(frame) = c.take_frame() {
                    c.recycle_frame(frame);
                }
            }
            Event::Disconnected(error) => panic!("unexpected disconnect: {error}"),
            Event::RemoteEnded => panic!("fixture closed early"),
            e @ (Event::Studio(
                StudioEvent::ClipboardImage { .. }
                | StudioEvent::TransferProgress { .. }
                | StudioEvent::Uploaded(_)
                | StudioEvent::Downloaded { .. }
                | StudioEvent::DownloadReady { .. }
                | StudioEvent::TransferError(_),
            )
            | Event::Clipboard(_)
            | Event::ClipboardTooLarge
            | Event::ClipboardUnavailable) => break e,
            _ => {}
        }
    };
    c.clipboard("Hu→Mac").unwrap();
    c.request_clipboard().unwrap();
    assert!(matches!(next(),Event::Clipboard(text) if text=="Hu→Mac"));
    let png = super::isolated::PNG;
    crate::input::queued_image_fixture(c, PreparedClipboardImage::prepare(png).unwrap());
    assert!(exchange.images.begin_manual(Read::Image, 0, Instant::now()));
    c.request_image().unwrap();
    let Event::Studio(image) = next() else {
        panic!("image reply");
    };
    exchange.event(&ctx, c, image);
    let (ticket, reply) = exchange.images.0.borrow_mut().reply.take().unwrap();
    assert_eq!(ticket.kind, Read::Image);
    assert!(matches!(reply,Reply::Image("image/png",bytes) if bytes.as_slice()==png));
    exchange.images.0.borrow_mut().retire(true);

    c.scroll_pixels(25, 40, -13.5, 8.25).unwrap();
    c.magnify(100, 200, 1, 1.2).unwrap();
    c.magnify(100, 200, 2, 1.25).unwrap();
    c.magnify(100, 200, 4, 1.0).unwrap();
    assert!(Exchange::finder_chord(c));
    c.request_clipboard().unwrap();
    let Event::Clipboard(selection) = next() else {
        panic!("finder paths");
    };
    let names = files::finder_paths(&selection).unwrap();
    assert_eq!(names, ["/Users/fixture/Downloads/hu-loopback.txt"]);
    exchange.open(Page::Download, &profile);
    exchange.path = names[0].clone();
    exchange.download(&ctx, c);
    let pump = |x: &mut Exchange| {
        loop {
            assert!(
                Instant::now() < deadline,
                "native exchange worker or peer timed out"
            );
            if let Some(work) = x.worker.as_ref() {
                if let Some(result) = work.poll() {
                    let kind = work.kind;
                    x.worker = None;
                    x.finish_work(c, kind, result);
                } else {
                    std::thread::sleep(Duration::from_millis(2));
                }
            } else if x.progress.is_some() || x.cancelling {
                let Event::Studio(event) = next() else {
                    panic!("transfer event");
                };
                x.event(&ctx, c, event);
            } else {
                break;
            }
        }
    };
    pump(&mut exchange);
    let first = exchange.receipt.as_ref().unwrap();
    assert!(matches!(first.bytes, files::Content::Staged(..)));
    let saved = tmp.path().join("first.txt");
    files::Destination::selected(saved.clone())
        .unwrap()
        .save_content(&first.bytes, || true)
        .unwrap();
    assert_eq!(
        std::fs::read(saved).unwrap(),
        b"Hu Android file round-trip\n"
    );
    exchange.close(c);

    exchange.open(Page::Download, &profile);
    exchange.path = "/Users/fixture/cancel.bin".to_owned();
    exchange.begin_download(
        c,
        exchange.path.clone(),
        Some(files::Stage::create().unwrap()),
    );
    // Wait for the peer to process the start, then cancel. A clipboard
    // request acts as a round-trip barrier on the same encrypted stream.
    c.request_clipboard().unwrap();
    assert!(matches!(next(), Event::Clipboard(_)));
    exchange.close(c);
    pump(&mut exchange);
    assert!(exchange.receipt.is_none());

    let final_name = "三次 🧪.bin";
    let bytes: Vec<u8> = (0..2_097_153u32)
        .map(|n| (n.wrapping_mul(73) ^ (n >> 9)) as u8)
        .collect();
    let mut drop = egui::RawInput {
        focused: false, // Explorer can still own foreground at drop time.
        ..Default::default()
    };
    for (name, n) in [("0.txt", 0), ("界限.dat", 32769), (final_name, bytes.len())] {
        let path = tmp.path().join(name);
        std::fs::write(&path, &bytes[..n]).unwrap();
        drop.dropped_files.push(egui::DroppedFile {
            path: Some(path),
            ..Default::default()
        });
    }
    // A newly granted session must not inherit another window's proposal.
    exchange.revoke(c);
    let _ = ctx.run(drop.clone(), |ctx| exchange.tick(ctx, c, &profile, false));
    assert!(exchange.writable_for(c) && exchange.selected.is_empty());
    let _ = ctx.run(drop.clone(), |ctx| exchange.tick(ctx, c, &profile, true));
    assert!(!exchange.blocking() && exchange.selected.is_empty());
    let _ = ctx.run(drop, |ctx| exchange.tick(ctx, c, &profile, false));
    assert_eq!(exchange.page, Some(Page::Upload));
    assert_eq!(exchange.selected.len(), 3);
    assert!(!exchange.focused && !exchange.busy() && exchange.uploaded.is_empty());
    exchange.next_upload(&ctx, c);
    pump(&mut exchange);
    assert_eq!(
        exchange.uploaded,
        ["0.txt", "界限.dat", final_name],
        "{}",
        exchange.message
    );
    exchange.close(c);
    exchange.open(Page::Download, &profile);
    exchange.path = format!("/Users/fixture/Downloads/{final_name}");
    let other = format!("/Users/fixture/Desktop/{final_name}");
    exchange.finder = vec![exchange.path.clone(), other.clone()];
    exchange.download(&ctx, c);
    pump(&mut exchange);
    let window_close_blocked = |exchange: &mut Exchange| {
        let mut input = egui::RawInput::default();
        input
            .viewports
            .get_mut(&egui::ViewportId::ROOT)
            .unwrap()
            .events
            .push(egui::ViewportEvent::Close);
        let output = ctx.run(input, |ctx| exchange.panel(ctx, c));
        output.viewport_output[&egui::ViewportId::ROOT]
            .commands
            .contains(&egui::ViewportCommand::CancelClose)
    };
    // Escape and a system close both ask. Escape in either prompt keeps the file.
    let escape = |exchange: &mut Exchange| {
        for pressed in [false, true] {
            let mut input = egui::RawInput::default();
            input.events.push(egui::Event::Key {
                key: egui::Key::Escape,
                physical_key: None,
                pressed,
                repeat: false,
                modifiers: egui::Modifiers::NONE,
            });
            let _ = ctx.run(input, |ctx| exchange.panel(ctx, c));
        }
    };
    escape(&mut exchange);
    assert!(matches!(exchange.discard, Some(Discard::Close)));
    escape(&mut exchange);
    assert!(exchange.discard.is_none());
    assert!(window_close_blocked(&mut exchange));
    assert!(matches!(exchange.discard, Some(Discard::Window)));
    escape(&mut exchange);
    assert!(exchange.discard.is_none());

    exchange.finish_work(c, Kind::Save, Err(Failure::Cancelled));
    let conflict = tmp.path().join("replaced.dat");
    let dest = files::Destination::selected(conflict.clone()).unwrap();
    std::fs::write(&conflict, b"newer").unwrap();
    let data = exchange.receipt.as_ref().unwrap().bytes.clone();
    exchange.start_work(&ctx, c, Op::Save(dest, data));
    pump(&mut exchange);
    assert_eq!(std::fs::read(conflict).unwrap(), b"newer");
    assert_eq!(exchange.finder.len(), 2);
    let r = exchange.receipt.as_ref().expect("downloaded file");
    assert_eq!(r.name, final_name);
    assert_eq!(r.bytes.len(), bytes.len());
    assert!(matches!(r.bytes, files::Content::Staged(..)));
    let saved = tmp.path().join("saved.dat");
    exchange.start_work(
        &ctx,
        c,
        Op::Save(
            files::Destination::selected(saved.clone()).unwrap(),
            r.bytes.clone(),
        ),
    );
    assert!(window_close_blocked(&mut exchange));
    assert!(exchange.discard.is_none());
    pump(&mut exchange);
    assert!(!window_close_blocked(&mut exchange));
    assert!(std::fs::read(&saved).unwrap() == bytes);
    assert!(exchange.receipt.is_none());
    assert_eq!(exchange.finder, [other]);
    assert!(exchange.path.is_empty());
    assert!(
        exchange
            .images
            .begin_manual(Read::Image, 11, Instant::now())
    );
    let complete_hello = crate::studio::controls::delayed_verification_fixture(c);
    assert!(c.set_view_only(true).is_ok());
    assert!(
        c.clipboard_image_prepared(PreparedClipboardImage::prepare(png).unwrap())
            .is_err()
    );
    assert!(
        c.download_file("/Users/fixture/forbidden.txt".to_owned())
            .is_err()
    );
    c.set_view_only(false).unwrap();
    complete_hello(c);
    // A final event from the old grant can arrive before the next setup.
    exchange.open(Page::Upload, &profile);
    exchange.progress = Some(Progress::new(true, "old.bin".into(), 0));
    exchange
        .selected
        .extend([tmp.path().join("old.bin"), saved]);
    exchange.event(&ctx, c, StudioEvent::Uploaded("old.bin".into()));
    assert!(!exchange.busy() && !exchange.blocking());
    assert!(exchange.selected.is_empty() && exchange.uploaded.is_empty());
    assert!(!exchange.writable_for(c));
    exchange.event(
        &ctx,
        c,
        StudioEvent::ClipboardImage {
            mime: "image/png",
            data: png.to_vec(),
        },
    );
    assert!(exchange.images.0.borrow().reply.is_none());
    exchange.setup(&ctx, c, &profile);
    assert!(
        exchange
            .images
            .begin_manual(Read::Finder, 11, Instant::now())
    );
    assert!(exchange.images.text(text("/current")).is_none());
    assert!(
        matches!(exchange.images.0.borrow_mut().reply.take(), Some((_, Reply::Text(v))) if *v == "/current")
    );
    assert!(exchange.writable_for(c));
    keep_frame.set(true);
    crate::input::interrupted_image_fixture(c, || {
        c.request_clipboard().unwrap();
        assert!(matches!(next(), Event::Clipboard(_)));
    });
}
