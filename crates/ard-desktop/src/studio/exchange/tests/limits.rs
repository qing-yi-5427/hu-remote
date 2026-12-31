// SPDX-License-Identifier: MPL-2.0
// Ported from vendor/viewer/ard. See vendor/viewer/LICENSE.

//! Upper bound and failure paths against the disposable ARD test peer.
//! The caller creates each fixture privately. Never open a shell dialog,
//! OS clipboard, remote path or user-configured host.
use super::*;
use ard_core::{Event, Session};
use serde::Deserialize;

#[derive(Deserialize)]
struct Case {
    kind: String,
    jobs: Vec<FileJob>,
}

#[derive(Deserialize)]
struct FileJob {
    name: String,
    size: usize,
    result: String,
    remote: Option<String>,
    #[serde(default)]
    invalid: Vec<String>,
}

fn next(s: &Session) -> Event {
    let deadline = Instant::now() + Duration::from_secs(45);
    loop {
        assert!(Instant::now() < deadline, "synthetic ARD timeout");
        match s.recv_event(Duration::from_secs(30)).unwrap() {
            Event::FrameReady => {
                if let Some(f) = s.control.take_frame() {
                    s.control.recycle_frame(f)
                }
            }
            Event::Disconnected(e) => panic!("unexpected disconnect {e}"),
            Event::RemoteEnded => panic!("peer ended"),
            // The initial display list is independent of the transfer
            // channel and may precede the synthetic pasteboard barrier.
            Event::Studio(StudioEvent::Displays { .. }) => (),
            x @ (Event::Studio(_) | Event::Clipboard(_)) => return x,
            _ => (),
        }
    }
}

fn barrier(s: &Session) {
    s.control.request_clipboard().unwrap();
    assert!(matches!(next(s), Event::Clipboard(_)));
}

fn pump(session: &Session, ctx: &egui::Context, exchange: &mut Exchange, cancel: bool) -> bool {
    let mut cancelled = false;
    let mut last = 0;
    let deadline = Instant::now() + Duration::from_secs(120);
    loop {
        assert!(Instant::now() < deadline, "transfer timed out");
        if let Some(work) = exchange.worker.as_ref() {
            if let Some(result) = work.poll() {
                let kind = work.kind;
                exchange.worker = None;
                exchange.finish_work(&session.control, kind, result);
            } else {
                std::thread::sleep(Duration::from_millis(1));
            }
        } else if exchange.progress.is_some() || exchange.cancelling {
            let Event::Studio(event) = next(session) else {
                panic!("unexpected reply")
            };
            match event {
                StudioEvent::TransferProgress { done, total } => {
                    assert!(done >= last && done <= total);
                    last = done;
                    if cancel && !cancelled {
                        exchange.close(&session.control);
                        cancelled = true;
                    }
                }
                StudioEvent::Uploaded(_) => last = 0,
                _ => {}
            }
            exchange.event(ctx, &session.control, event);
        } else {
            return cancelled;
        }
    }
}

#[test]
#[ignore = "run python -B qa/native/exchange_windows/limits.py with private fixtures"]
fn measured() {
    let trace = PathBuf::from(std::env::var_os("HU_INPUT_TRACE").unwrap());
    let root = trace.parent().unwrap();
    assert!(
        root.file_name()
            .unwrap()
            .to_str()
            .unwrap()
            .starts_with("hu-files-")
    );
    let document: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&trace).unwrap()).unwrap();
    let work: Case = serde_json::from_value(document["files"].clone()).unwrap();
    assert!(!work.jobs.is_empty() && work.jobs.len() <= 32);
    assert!(work.jobs.iter().all(|job| files::safe_name(&job.name)));
    let session = synthetic_session();
    let c = &session.control;
    let peer = c.peer_addr().unwrap();
    assert!(peer.ip().is_loopback());
    assert_eq!(
        peer.port().to_string(),
        std::env::var("HU_EXCHANGE_PEER_PORT").unwrap()
    );
    let ctx = egui::Context::default();
    let profile = Profile {
        username: "fixture".to_owned(),
        ..Profile::default()
    };
    let buffered = std::env::var_os("HU_TEST_BUFFERED").is_some_and(|v| v == "1");
    let mut exchange = Exchange::new(0);
    exchange.setup(&ctx, c, &profile);
    assert!(exchange.writable_for(c));
    barrier(&session);
    let started = Instant::now();
    let mut saving = Duration::ZERO;
    if work.kind == "short-up" {
        c.upload_reader(
            "short.bin".into(),
            "/Users/fixture/Downloads".into(),
            1,
            1733333333,
            std::io::empty(),
        )
        .unwrap();
        assert!(matches!(
            next(&session),
            Event::Studio(StudioEvent::TransferError(_))
        ));
    } else if matches!(work.kind.as_str(), "multi" | "upload" | "cancel-up") {
        exchange.open(Page::Upload, &profile);
        for (index, job) in work.jobs.iter().enumerate() {
            let source = root.join(index.to_string()).join(&job.name);
            assert_eq!(std::fs::metadata(&source).unwrap().len(), job.size as u64);
            exchange.selected.push_back(source);
        }
        exchange.next_upload(&ctx, c);
        let cancel = work.kind == "cancel-up";
        assert_eq!(pump(&session, &ctx, &mut exchange, cancel), cancel);
        if cancel {
            assert!(exchange.uploaded.is_empty());
        } else {
            assert_eq!(
                exchange.uploaded,
                work.jobs
                    .iter()
                    .map(|job| job.result.clone())
                    .collect::<Vec<_>>(),
                "{}",
                exchange.message
            );
        }
        exchange.close(c);
    } else {
        for (index, job) in work.jobs.iter().enumerate() {
            exchange.open(Page::Download, &profile);
            for path in &job.invalid {
                assert!(c.download_file(path.clone()).is_err());
            }
            exchange.path = job
                .remote
                .clone()
                .unwrap_or_else(|| format!("/Users/fixture/Downloads/{}", job.name));
            if buffered {
                exchange.begin_download(c, exchange.path.clone(), None);
            } else {
                exchange.download(&ctx, c);
            }
            let cancel = job.result == "cancel";
            assert_eq!(pump(&session, &ctx, &mut exchange, cancel), cancel);
            if matches!(job.result.as_str(), "error" | "cancel") {
                assert!(exchange.receipt.is_none());
            } else {
                let x = exchange
                    .receipt
                    .as_ref()
                    .unwrap_or_else(|| panic!("missing receipt: {}", exchange.message));
                assert_eq!(x.name, job.result);
                assert_eq!(x.bytes.len(), job.size);
                assert_eq!(matches!(x.bytes, files::Content::Memory(_)), buffered);
                let saving_at = Instant::now();
                let dest =
                    files::Destination::selected(root.join(format!("rust-{index}.bin"))).unwrap();
                exchange.start_work(&ctx, c, Op::Save(dest, x.bytes.clone()));
                pump(&session, &ctx, &mut exchange, false);
                assert!(exchange.receipt.is_none(), "{}", exchange.message);
                saving += saving_at.elapsed();
            }
            exchange.close(c);
        }
    }
    let elapsed = started.elapsed();
    c.set_view_only(true).unwrap();
    assert!(
        c.upload_file("blocked.bin".into(), "/Users/fixture".into(), vec![], 0)
            .is_err()
    );
    assert!(
        c.download_file("/Users/fixture/blocked.bin".into())
            .is_err()
    );
    c.set_view_only(false).unwrap();
    barrier(&session);
    c.disconnect();
    println!("\nSAVE_NS={}", saving.as_nanos());
    println!("FILE_NS={}", elapsed.as_nanos());
}
