// SPDX-License-Identifier: MPL-2.0
// Public field names follow vendor/viewer/ard/mirra-win-ui.js.
// See vendor/viewer/LICENSE.

//! Only allowlisted counters and fixed labels reach the preview and the file.
//! Keep profiles, credentials, desktop names, avatars, clipboard contents,
//! addresses, source identifiers and raw transport state out of both.

use super::{RemoteInfo, State, Studio, Viewer};
use crate::{
    native_audio::AudioDiagnostics,
    studio::{AwakeStatus, media::Snapshot},
};
use ard_core::{
    FrameQuality, SessionStats, hp_control::feedback::NetworkStats, hp_media::VideoCodec,
};
use serde_json::{Value, json};
use std::time::Instant;
use windows_sys::Win32::{Foundation::SYSTEMTIME, System::SystemInformation::GetSystemTime};

fn utc() -> String {
    let mut t = SYSTEMTIME::default();
    // SAFETY: kernel32 writes one SYSTEMTIME into the caller-provided buffer.
    unsafe { GetSystemTime(&mut t) };
    format!(
        "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}.{:03}Z",
        t.wYear, t.wMonth, t.wDay, t.wHour, t.wMinute, t.wSecond, t.wMilliseconds
    )
}

fn network(index: usize, stats: NetworkStats) -> Value {
    json!({
        "index": index, "received": stats.received, "lost": stats.lost,
        "missing": stats.missing, "reordered": stats.reordered,
        "duplicates": stats.duplicates, "expired": stats.expired, "jitterMs": stats.jitter_ms,
    })
}

fn base(info: &RemoteInfo, desktop: (u16, u16), stats: SessionStats, read_only: bool) -> Value {
    let fb = stats.framebuffer;
    json!({
        "product": "互", "version": crate::settings::VERSION, "time": utc(),
        "previewNumber": crate::settings::preview_number(),
        "connected": true, "encrypted": info.encrypted, "viewOnly": read_only,
        "desktop": desktop, "quality": info.quality.map(FrameQuality::code),
        "video": "inactive", "renderer": "egui-glow",
        "rfb": {
            "receivedBytes": stats.received_bytes, "decodedUpdates": stats.decoded_updates,
            "coalescedFrames": stats.coalesced_frames, "snapshotMicros": stats.snapshot_micros,
            "raw": fb.raw_rectangles, "zlib": fb.zlib_rectangles, "zrle": fb.zrle_rectangles,
            "reducedColor": fb.reduced_color_rectangles, "other": fb.other_rectangles,
            "pixels": fb.pixels, "compressedBytes": fb.compressed_bytes, "decodeMicros": fb.decode_micros
        }
    })
}

fn hp(data: &mut Value, state: State, s: &Snapshot, audio: Option<AudioDiagnostics>) {
    data["video"] = json!(match state {
        State::Idle => "idle",
        State::Offering => "offering",
        State::Waiting => "waiting",
        State::Streaming => "streaming",
        State::Failed(_) => "failed",
        State::Closed => "closed",
    });
    data["quality"] = json!("highperf");
    data["renderer"] = Value::Null;
    if let State::Failed(reason) = state {
        data["failure"] = json!(reason.code());
    }
    if let Some(p) = s.last {
        let cfg = p.stream;
        let queue = p.queue;
        let video = json!({
            "codec": match cfg.codec { VideoCodec::Hevc => "hevc", VideoCodec::H264 => "h264" },
            "media": [cfg.width, cfg.height], "stripes": cfg.stripes,
            "renderer": "D3D11", "decoder": p.backend,
            "decodedStripes": queue.decoded,
            "droppedStripes": null,
            "lateStripes": queue.late, "supersededStripes": queue.superseded,
            "referenceOnly": queue.retired, "stripeSets": queue.stripe_sets,
            "paintedRefreshes": null, "commits": queue.commits,
            "adaptiveWaits": queue.adaptive_waits, "inputWaits": queue.input_waits,
            "guardedWaits": queue.guarded_waits, "tailWaits": queue.tail_waits,
            "tailTimeouts": queue.tail_timeouts, "catchUps": queue.catch_ups,
            "queueMs": p.queue_ms, "queuedStripes": p.waiting,
            "commitIntervalP50Ms": s.intervals.map(|q|q[0]),
            "commitIntervalP95Ms": s.intervals.map(|q|q[1]),
            "commitIntervalP99Ms": s.intervals.map(|q|q[2]),
            "srMappedCommits": queue.correlated_commits,
        });
        if let (Some(map), Value::Object(fields)) = (data.as_object_mut(), video) {
            map.extend(fields);
        }
    }
    data["pipeline"] = json!(s.pipeline);
    if let Some(n) = s.network.as_ref() {
        let video = n
            .video_network
            .iter()
            .enumerate()
            .filter_map(|(index, stats)| stats.map(|v| network(index, v)))
            .collect::<Vec<_>>();
        data["network"] = json!({
            "audio": n.audio_network.map(|v| network(0,v)), "video": video,
        });
        data["assemblyStalls"] = json!(n.assembly_stalls);
        data["transport"] = json!({
            "udpPackets": n.packets, "udpBytes": n.bytes,
            "rtcp": n.rtcp, "rejected": n.rejected, "malformed": n.malformed,
            "feedback": n.feedback_sent, "retries": n.retries,
            "reports": n.sender_reports, "deliveredUnitsWithSr": n.correlated_units,
            "deliveredUnits": n.media_units, "audioLost": n.audio.lost,
            "skippedPictures": n.assembly.skipped, "discardedPictures": n.assembly.discarded,
        });
    }
    if let Some(a) = audio {
        data["audio"] = json!({
            "decodedFrames": a.decoded, "concealedFrames": a.concealed,
            "playbackRunning": a.active, "decodeErrors": a.decode_errors,
            "playbackErrors": a.errors, "issue": super::audio_issue(&a).map(|(code, _)| code),
            "playback": {
                "receivedFrames": a.received, "queueDrops": a.queue_drops, "muted": a.muted,
                "queuedSamples": a.queued_samples, "reserveSamples": a.reserve_samples,
                "devicePaddingSamples": a.device_padding_samples, "renderedSamples": a.rendered_samples,
                "underflows": a.underflows, "droppedSamples": a.dropped_samples,
                "skewMs": a.av_skew_us.map(|v|v as f64/1000.),
            }
        });
    }
}

pub(super) struct Report {
    pub at: Instant,
    pub video: Option<Snapshot>,
    pub audio: Option<AudioDiagnostics>,
    pub control: Option<super::ControlStats>,
    pub json: String,
}

impl Report {
    pub fn capture(app: &Studio, v: &Viewer, info: &RemoteInfo) -> Self {
        let mut value = base(
            info,
            v.control.display_size(),
            v.control.stats(),
            v.profile.read_only,
        );
        value["awake"] = json!(match app.keep_status {
            Some(AwakeStatus::Active) => "active",
            Some(AwakeStatus::Failed(_)) => "failed",
            None if app.awake.is_some() => "pending",
            None => "off",
        });
        if app.standard_retry {
            value["fallback"] = json!("standard");
        }
        let video = v.player.as_ref().map(|p| p.snapshot());
        if video.is_none() {
            // v0.3.5 exports an inactive media surface and zero HP counters
            // for an ordinary RFB session. A pending HP sample stays unknown.
            value["media"] = json!([0, 0]);
            for name in [
                "decodedStripes",
                "droppedStripes",
                "stripeSets",
                "paintedRefreshes",
                "assemblyStalls",
                "adaptiveWaits",
                "inputWaits",
                "guardedWaits",
                "catchUps",
            ] {
                value[name] = json!(0);
            }
        }
        let mut audio = None;
        let mut control = None;
        if let (Some(p), Some(s)) = (v.player.as_ref(), video.as_ref()) {
            let stats = p.audio.stats();
            let generation = s
                .last
                .map(|p| p.stream.generation)
                .or_else(|| s.network.as_ref().map(|n| n.generation));
            if stats.generation.is_some() && stats.generation == generation {
                audio = Some(stats);
            }
            control = generation.and_then(|id| v.control.video_control_stats(id));
            if let Some(info) = control.and_then(super::recovery_info) {
                value["mediaRecovery"] = info;
            }
            hp(&mut value, app.state, s, audio);
        }
        let json = serde_json::to_string_pretty(&value).expect("diagnostic JSON value");
        Self {
            at: Instant::now(),
            video,
            audio,
            control,
            json,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ard_core::{
        InputSource,
        hp_media::{CaptureStats, MediaStamp, MediaStats},
    };
    use macdesk_studio::playback::{Presented, PresentedStream};

    fn basic() -> Value {
        let info = RemoteInfo {
            username: "private account".into(),
            avatar_png: Some(b"private image".to_vec().into()),
            quality: Some(FrameQuality::Gray16),
            input: Some(InputSource {
                sources: 1,
                flags: 1,
                name: "private keyboard".into(),
            }),
            cursor: Some((631, 402)),
            encrypted: true,
            ..Default::default()
        };
        let stats = SessionStats {
            decoded_updates: 124,
            ..Default::default()
        };
        base(&info, (960, 600), stats, true)
    }

    #[test]
    fn export_allowlist_never_serializes_remote_metadata_or_decoder_unknowns() {
        let data = basic();
        assert_eq!(data["quality"], "gray");
        assert_eq!(data["renderer"], "egui-glow");
        assert_eq!(data["desktop"], json!([960, 600]));
        assert_eq!(data["viewOnly"], true);
        assert_eq!(data["encrypted"], true);
        assert_eq!(data["rfb"]["decodedUpdates"], 124);
        assert_eq!(data["time"].as_str().unwrap().len(), 24);
        assert!(data["time"].as_str().unwrap().ends_with('Z'));
        let encoded = data.to_string();
        for forbidden in [
            "private",
            "avatar",
            "name",
            "host",
            "cursor",
            "address",
            "codec",
            "network",
            "clipboard",
        ] {
            assert!(!encoded.contains(forbidden), "{forbidden}");
        }
    }

    #[test]
    fn partial_reports_and_unknown_av_are_not_zero_and_source_ids_are_private() {
        let mut data = basic();
        let now = Instant::now();
        let video = PresentedStream {
            generation: 170114,
            codec: VideoCodec::Hevc,
            width: 3840,
            height: 2160,
            stripes: 4,
        };
        let mut stamp = MediaStamp::arrival(now);
        stamp.sender_ntp = Some(8977665544);
        let p = Presented {
            stream: video,
            backend: "nvdec-d3d11",
            source: 55577733,
            first_at: now,
            stamp,
            shown_at: now,
            queue: CaptureStats {
                commits: 100,
                late: 2,
                superseded: 3,
                retired: 4,
                adaptive_waits: 12,
                input_waits: 8,
                guarded_waits: 7,
                ..Default::default()
            },
            waiting: 1,
            backlog: 3,
            queue_ms: 5,
        };
        let mut network = Box::new(MediaStats::default());
        network.generation = video.generation;
        network.video_network[2] = Some(NetworkStats {
            received: 100,
            lost: 1,
            jitter_ms: 4.5,
            ..Default::default()
        });
        let s = Snapshot {
            last: Some(p),
            network: Some(network),
            pipeline: None,
            failed: None,
            intervals: None,
        };
        let mut audio = AudioDiagnostics {
            decoded: 123,
            errors: 1,
            last_error: Some(crate::native_audio::AudioError::Device(55577733)),
            #[cfg(feature = "qa")]
            estimated_video_skew_us: Some(888_444),
            ..Default::default()
        };
        hp(&mut data, State::Streaming, &s, Some(audio));
        assert_eq!(data["commits"], 100);
        assert!(data["paintedRefreshes"].is_null());
        assert_eq!(data["referenceOnly"], 4);
        assert!(data["droppedStripes"].is_null());
        assert_eq!(data["lateStripes"], 2);
        assert_eq!(data["supersededStripes"], 3);
        assert_eq!(data["inputWaits"], 8);
        assert_eq!(data["guardedWaits"], 7);
        assert_eq!(data["network"]["video"].as_array().unwrap().len(), 1);
        assert_eq!(data["network"]["video"][0]["index"], 2);
        assert_eq!(data["network"]["video"][0]["jitterMs"], 4.5);
        assert_eq!(data["audio"]["decodedFrames"], 123);
        assert_eq!(data["audio"]["issue"], "output");
        assert!(!data.to_string().contains("55577733"));
        audio.muted = true;
        assert!(super::super::audio_issue(&audio).is_none());
        audio.muted = false;
        audio.last_error = None;
        audio.active = true;
        hp(&mut data, State::Streaming, &s, Some(audio));
        assert!(data["audio"]["issue"].is_null());
        assert_eq!(data["audio"]["playbackErrors"], 1);
        assert!(data["audio"]["playback"]["skewMs"].is_null());
        assert!(data["commitIntervalP95Ms"].is_null());
        assert!(data["pipeline"].is_null());
        for forbidden in [
            "private",
            "ssrc",
            "170114",
            "55577733",
            "8977665544",
            "888444",
        ] {
            assert!(!data.to_string().contains(forbidden), "{forbidden}");
        }
    }

    #[test]
    fn written_report_equals_the_preview_and_does_not_replace_new_content() {
        use crate::studio::exchange::Destination;
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("互-session.json");
        let preview = serde_json::to_string_pretty(&basic()).unwrap();
        let first = Destination::selected(path.clone()).unwrap();
        first.save(preview.as_bytes(), || true).unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), preview);
        let next = Destination::selected(path.clone()).unwrap();
        std::fs::write(&path, b"replacement").unwrap();
        assert!(next.save(preview.as_bytes(), || true).is_err());
        assert_eq!(std::fs::read_to_string(path).unwrap(), "replacement");
        assert_eq!(std::fs::read_dir(folder.path()).unwrap().count(), 1);
    }
}
