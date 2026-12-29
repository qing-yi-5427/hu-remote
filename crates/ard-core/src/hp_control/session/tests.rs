// SPDX-License-Identifier: MPL-2.0
// Ported from vendor/viewer/ard. See vendor/viewer/LICENSE.

use super::*;

fn hello() -> [u8; 18] {
    let mut bytes = [0; 18];
    bytes[1] = 16;
    bytes
}

#[test]
fn offer_waits_for_all_three_preconditions() {
    let mut s = HpSession::new(Config::default(), 0);
    assert!(s.handle(Input::Message1(&hello()), 0).is_empty());
    assert!(s.handle(Input::MediaReady, 1).is_empty());
    assert!(matches!(
        s.handle(Input::Encrypted, 2).as_slice(),
        [
            Action::State(State::Offering),
            Action::Offer { generation: 1, .. }
        ]
    ));
    assert!(s.handle(Input::Message1(&hello()), 3).is_empty());
}

use super::super::negotiation::test_answer;

fn open(config: Config) -> HpSession {
    let mut s = HpSession::new(config, 0);
    s.handle(Input::Encrypted, 0);
    s.handle(Input::Message1(&hello()), 0);
    let offer = s.handle(Input::MediaReady, 0);
    assert!(matches!(
        offer.as_slice(),
        [
            Action::State(State::Offering),
            Action::Offer { generation: 1, .. }
        ]
    ));
    s
}

fn accept(s: &mut HpSession, now: u64) -> StreamConfig {
    let answer = test_answer(Some(s.requested_stripes()));
    let actions = s.handle(Input::Answer(&answer), now);
    let Some(Action::Activate(stream)) = actions.last() else {
        panic!("expected activation")
    };
    *stream
}

fn streaming(config: Config) -> HpSession {
    let mut s = open(config);
    let stream = accept(&mut s, 1);
    s.handle(Input::Presented(stream.generation), 1);
    assert_eq!(s.state(), State::Streaming);
    s
}

fn fault(s: &mut HpSession, reason: Failure, now: u64) -> Vec<Action> {
    let generation = s.stream().unwrap().generation;
    s.handle(Input::Fault { generation, reason }, now)
}

fn auto() -> Config {
    Config {
        codec: VideoCodec::Hevc,
        auto_hevc_fallback: true,
        allow_alternate_presenter: true,
        ..Config::default()
    }
}

#[test]
fn startup_deadlines_do_not_release_keys_early() {
    let mut s = HpSession::new(Config::default(), 10);
    s.handle(Input::MediaReady, 10);
    s.handle(Input::Message1(&hello()), 1000);
    assert!(s.handle(Input::Tick, 5999).is_empty());
    assert!(matches!(
        s.handle(Input::Tick, 6000).as_slice(),
        [Action::State(State::Failed(Failure::NoEncryption))]
    ));
    assert!(s.handle(Input::Encrypted, 6001).is_empty());
    assert_eq!(s.stats().offers, 0);
    let mut s = HpSession::new(Config::default(), 10);
    s.handle(Input::MediaReady, 10);
    s.handle(Input::Encrypted, 10);
    s.handle(Input::CanWaitForVirtual(true), 1000);
    s.handle(Input::Tick, 10010);
    assert!(s.stats().message1_grace);
    assert_eq!(s.state(), State::Failed(Failure::NoMessage1));
    assert_eq!(s.stats().offers, 0);
}

#[test]
fn media_only_route_never_offers_to_the_console_while_waiting_for_a_virtual_display() {
    for confirmed in [false, true] {
        let mut s = HpSession::new(Config::default(), 0);
        s.handle(Input::InitialDisplayReady(false), 0);
        s.handle(Input::MediaReady, 1);
        s.handle(Input::Encrypted, 2);
        s.handle(Input::Message1(&hello()), 3);
        assert!(s.handle(Input::InitialDisplayReady(false), 250).is_empty());
        assert!(s.handle(Input::Tick, 7002).is_empty());
        assert_eq!(s.stats().offers, 0);
        if confirmed {
            assert!(matches!(
                s.handle(Input::InitialDisplayReady(true), 7002).as_slice(),
                [
                    Action::State(State::Offering),
                    Action::Offer { generation: 1, .. }
                ]
            ));
            assert!(s.handle(Input::InitialDisplayReady(true), 7003).is_empty());
            assert_eq!(s.stats().offers, 1);
        } else {
            assert!(matches!(
                s.handle(Input::Tick, 7003).as_slice(),
                [Action::State(State::Failed(Failure::NoVirtualDisplay))]
            ));
            assert!(s.handle(Input::InitialDisplayReady(true), 7004).is_empty());
            assert_eq!(s.stats().offers, 0);
        }
    }
}

#[test]
fn avc_layout_uses_backing_pixels_and_respects_platform() {
    use AvcLayout::{BySize, FourStripes, Single};
    let layout = |w, h, scale, policy| {
        Config::for_display(
            VideoCodec::H264,
            Some(DisplayRequest::new(w, h, scale)),
            policy,
        )
        .requested_stripes
    };
    assert_eq!(layout(3840, 2160, 1, BySize), 4);
    assert_eq!(layout(1920, 1080, 2, BySize), 4);
    assert_eq!(layout(2560, 1440, 1, BySize), 1);
    assert_eq!(layout(1920, 1080, 2, Single), 1);
    assert_eq!(layout(1440, 2560, 1, FourStripes), 4);
    assert_eq!(
        Config::for_display(VideoCodec::Hevc, None, Single).requested_stripes,
        4
    );
}

#[test]
fn initial_fallback_aborts_staged_keys_and_uses_fresh_layout_once() {
    let mut s = open(auto());
    let a = s.handle(Input::Tick, 5000);
    assert!(matches!(
        a.as_slice(),
        [
            Action::Abandon { generation: 1 },
            Action::Offer { generation: 2, .. }
        ]
    ));
    assert_eq!(s.codec(), VideoCodec::H264);
    assert_eq!(s.requested_stripes(), 1);
    let b = s.handle(Input::Answer(&[0]), 6000);
    assert!(matches!(
        b.as_slice(),
        [
            Action::Abandon { generation: 2 },
            Action::Offer { generation: 3, .. }
        ]
    ));
    assert_eq!(s.requested_stripes(), 4);
    if let (Action::Offer { keys: k1, .. }, Action::Offer { keys: k2, .. }) = (&a[1], &b[1]) {
        assert!(k1.audio != k2.audio && k1.video != k2.video);
    }
    s.handle(Input::Tick, 11000);
    assert_eq!(s.state(), State::Failed(Failure::NoAnswer));
    assert_eq!(s.stats().offers, 3);
}

#[test]
fn retry_waits_while_hidden_and_close_drops_deferred_work() {
    let mut s = open(auto());
    s.handle(Input::Visible(false), 1);
    assert!(s.handle(Input::Tick, 5000).is_empty());
    assert!(matches!(
        s.handle(Input::Close, 5010).as_slice(),
        [
            Action::Abandon { generation: 1 },
            Action::State(State::Closed)
        ]
    ));
    assert!(s.handle(Input::Visible(true), 5020).is_empty());
    assert!(
        s.handle(Input::Answer(&test_answer(Some(4))), 5030)
            .is_empty()
    );
}

#[test]
fn four_stripe_refresh_has_one_grace_period_for_a_primed_decoder() {
    let mut s = open(Config {
        allow_stripe_fallback: true,
        ..Config::default()
    });
    let initial = accept(&mut s, 0);
    assert!(initial.initial && !s.reoffering());
    s.handle(Input::Primed(1), 1);
    assert!(matches!(
        s.handle(Input::RequestIntra(1), 5).as_slice(),
        [Action::RequestIntra { generation: 1 }]
    ));
    assert!(s.handle(Input::RequestIntra(1), 6).is_empty());
    assert!(s.handle(Input::Tick, 304).is_empty());
    s.handle(Input::Tick, 305);
    assert!(s.stats().avc_restart && s.reoffering());
    assert_eq!(s.requested_stripes(), 4);
    let replacement = accept(&mut s, 400);
    assert!(!replacement.initial && replacement.generation == 2);
    assert!(s.handle(Input::Presented(1), 401).is_empty());
    assert_eq!(s.state(), State::Waiting);
    assert!(matches!(
        s.handle(Input::Presented(2), 402).as_slice(),
        [
            Action::Resize {
                active: false,
                presented: true
            },
            Action::State(State::Streaming)
        ]
    ));
}

#[test]
fn idr_or_no_feedback_cancels_refresh_retry() {
    for enabled in [false, true] {
        let mut s = open(Config {
            feedback: Feedback {
                full_intra: enabled,
                ..Default::default()
            },
            ..Config::default()
        });
        accept(&mut s, 10);
        assert_eq!(!s.handle(Input::RequestIntra(1), 20).is_empty(), enabled);
        s.handle(Input::IdrReady(1), 200);
        assert!(s.handle(Input::Tick, 400).is_empty());
        assert_eq!(s.stats().offers, 1);
    }
}

#[test]
fn audio_alone_does_not_earn_a_second_startup_offer() {
    for valid in [false, true] {
        let mut s = open(Config {
            codec: VideoCodec::Hevc,
            ..Config::default()
        });
        accept(&mut s, 0);
        s.handle(
            if valid {
                Input::Video(1)
            } else {
                Input::Media(1)
            },
            100,
        );
        s.handle(Input::Tick, 5000);
        if valid {
            assert!(s.reoffering());
            accept(&mut s, 5100);
            s.handle(Input::Tick, 10100);
        }
        assert_eq!(s.state(), State::Failed(Failure::NoPicture));
        assert_eq!(s.stats().offers, if valid { 2 } else { 1 });
    }
}

#[test]
fn ordinary_resize_preserves_feedback_but_recovery_retires_it() {
    let mut s = streaming(auto());
    assert!(matches!(
        s.handle(Input::Reoffer, 2).as_slice(),
        [
            Action::Resize { active: true, .. },
            Action::Offer { generation: 2, .. }
        ]
    ));
    assert!(s.handle(Input::Reoffer, 3).is_empty());
    assert!(fault(&mut s, Failure::Decoder, 4).is_empty());
    assert_eq!(s.stats().last_recovery, None);
    s.handle(Input::GeometryPending(true), 5);
    assert!(matches!(
        s.handle(Input::Tick, 5002).as_slice(),
        [
            Action::Abandon { generation: 2 },
            Action::Resize {
                active: false,
                presented: false
            },
            Action::Resize { active: true, .. },
            Action::SilenceFeedback { generation: 1 },
            Action::Offer { generation: 3, .. }
        ]
    ));
    let next = accept(&mut s, 5003);
    assert_eq!(next.generation, 3);
    assert!(s.reoffering());
    assert!(s.handle(Input::Reoffer, 5004).is_empty());
    s.handle(Input::Presented(3), 5005);
    assert!(!s.reoffering());
    assert!(
        s.handle(
            Input::Fault {
                generation: 1,
                reason: Failure::Decoder
            },
            5006
        )
        .is_empty()
    );
}

#[test]
fn cursor_choice_is_an_offer_snapshot_until_new_activation() {
    let mut s = open(Config::default());
    s.handle(
        Input::Cursor {
            without: true,
            on_virtual: true,
        },
        2,
    );
    let old = accept(&mut s, 3);
    assert!(!old.capture_without_cursor && !old.capture_on_virtual_display);
    s.handle(Input::Presented(1), 4);
    s.handle(Input::Reoffer, 5);
    s.handle(
        Input::Cursor {
            without: false,
            on_virtual: false,
        },
        6,
    );
    let active = accept(&mut s, 7);
    assert!(active.capture_without_cursor && active.capture_on_virtual_display);
}

#[test]
fn retry_same_codec_for_gpu_pressure_and_first_two_assembly_gaps() {
    for reason in [Failure::AssemblyGap, Failure::GpuPressure] {
        let mut s = streaming(auto());
        for i in 0..3 {
            let actions = fault(&mut s, reason, 10 + i);
            assert_eq!(s.stats().last_recovery, Some(reason));
            assert!(matches!(actions.first(), Some(Action::HoldPicture)));
            let active = accept(&mut s, 10 + i);
            s.handle(Input::Presented(active.generation), 10 + i);
            assert_eq!(
                active.codec,
                if i == 2 && reason == Failure::AssemblyGap {
                    VideoCodec::H264
                } else {
                    VideoCodec::Hevc
                }
            );
        }
        assert_eq!(
            s.stats().codec_fallback,
            (reason == Failure::AssemblyGap).then_some(reason)
        );
        fault(&mut s, reason, 50);
        assert_eq!(s.state(), State::Failed(Failure::Stalled));
        assert_eq!(s.stats().recoveries, 3);
    }
}

#[test]
fn presentation_keeps_an_explicit_codec_and_alternative_is_session_scoped() {
    for automatic in [false, true] {
        let mut s = streaming(Config {
            auto_hevc_fallback: automatic,
            ..auto()
        });
        fault(&mut s, Failure::Presentation, 100);
        let replacement = accept(&mut s, 200);
        assert_eq!(replacement.codec, VideoCodec::Hevc);
        assert!(replacement.alternate_presenter);
        s.handle(Input::Presented(2), 201);
        fault(&mut s, Failure::Presentation, 202);
        let next = accept(&mut s, 300);
        assert_eq!(
            next.codec,
            if automatic {
                VideoCodec::H264
            } else {
                VideoCodec::Hevc
            }
        );
    }
}

#[test]
fn transport_reopen_replays_server_ports_and_uses_new_keys_only_once() {
    let mut s = streaming(auto());
    let mut ports = [0; 38];
    ports[1] = 36;
    ports[3] = 1;
    ports[10..12].copy_from_slice(&5900u16.to_be_bytes());
    ports[16..18].copy_from_slice(&5901u16.to_be_bytes());
    s.handle(Input::Answer(&ports), 20);
    assert!(matches!(
        s.handle(Input::MediaClosed { recoverable: true }, 100)
            .as_slice(),
        [
            Action::HoldPicture,
            Action::Resize { active: true, .. },
            Action::ReopenMedia
        ]
    ));
    assert!(matches!(
        s.handle(Input::MediaReady, 110).as_slice(),
        [
            Action::Ports(Ports {
                audio: 5900,
                video: 5901
            }),
            Action::Offer { generation: 2, .. }
        ]
    ));
    accept(&mut s, 120);
    s.handle(Input::Presented(2), 125);
    s.handle(Input::MediaClosed { recoverable: true }, 150);
    assert_eq!(s.state(), State::Failed(Failure::MediaClosed));
    let mut s = streaming(auto());
    s.handle(Input::MediaClosed { recoverable: true }, 150);
    s.handle(Input::Tick, 3150);
    assert_eq!(s.state(), State::Failed(Failure::MediaConnect));
    assert!(s.handle(Input::MediaReady, 3151).is_empty());
}

#[test]
fn restart_consumes_the_old_answer_without_activating_its_media() {
    for initial in [true, false] {
        for valid in [true, false] {
            let mut s = if initial {
                open(auto())
            } else {
                streaming(auto())
            };
            let old = if initial {
                1
            } else {
                s.handle(Input::Reoffer, 2);
                2
            };
            s.handle(Input::Hold, 3);
            assert!(s.handle(Input::Restart, 4).is_empty());
            assert!(s.handle(Input::Restart, 5).is_empty());
            let mut ports = [0; 38];
            ports[1] = 36;
            ports[3] = 1;
            ports[10..12].copy_from_slice(&5900u16.to_be_bytes());
            ports[16..18].copy_from_slice(&5901u16.to_be_bytes());
            assert!(matches!(
                s.handle(Input::Answer(&ports), 6).as_slice(),
                [Action::Ports(_)]
            ));
            let answer = test_answer(Some(s.requested_stripes()));
            let actions = s.handle(Input::Answer(if valid { &answer } else { &[] }), 7);
            assert!(
                actions
                    .iter()
                    .any(|a| matches!(a, Action::Abandon { generation } if *generation == old))
            );
            assert!(!actions.iter().any(|a| matches!(a, Action::Activate(_))));
            assert!(
                matches!(actions.last(), Some(Action::Offer { generation, .. }) if *generation == old + 1)
            );
            assert_eq!(s.stats().offers, old + 1);
            assert_eq!(s.stream().map(|s| s.generation), (!initial).then_some(1));
            assert_eq!(accept(&mut s, 8).generation, old + 1);
            assert!(s.handle(Input::Presented(old), 9).is_empty());
            assert!(s.reoffering());
            s.handle(Input::Presented(old + 1), 10);
            assert!(!s.reoffering());
            assert_eq!(s.state(), State::Streaming);
        }
    }
}

#[test]
fn manual_refresh_is_scoped_to_the_visible_stream_and_never_arms_startup_retry() {
    for config in [Config::default(), auto()] {
        let mut s = streaming(config);
        assert!(s.handle(Input::Refresh(99), 2).is_empty());
        assert!(matches!(
            s.handle(Input::Refresh(1), 3).as_slice(),
            [Action::RequestIntra { generation: 1 }]
        ));
        assert!(s.handle(Input::Refresh(1), 4).is_empty());
        assert!(s.handle(Input::Tick, 310).is_empty());
        assert!(!s.stats().avc_refresh && !s.reoffering());
        s.handle(Input::Picture(1), 320);
        assert!(matches!(
            s.handle(Input::Refresh(1), 330).as_slice(),
            [Action::RequestIntra { generation: 1 }]
        ));
        s.handle(Input::Media(1), 2900);
        assert!(s.handle(Input::Tick, 3000).is_empty());
        s.handle(Input::Tick, 3321);
        assert!(s.reoffering());
    }

    for input in [
        Input::Hold,
        Input::Visible(false),
        Input::Reoffer,
        Input::GeometryPending(true),
    ] {
        let mut s = streaming(auto());
        s.handle(input, 2);
        assert!(s.handle(Input::Refresh(1), 3).is_empty());
    }
    let mut config = auto();
    config.feedback.full_intra = false;
    assert!(streaming(config).handle(Input::Refresh(1), 2).is_empty());
}

#[test]
fn a_live_link_can_refresh_a_still_desktop_without_extending_the_watchdog() {
    let mut s = streaming(auto());
    s.handle(Input::Media(1), 1920);
    assert!(s.handle(Input::Tick, 2250).is_empty());
    assert!(matches!(
        s.handle(Input::Tick, 2251).as_slice(),
        [Action::RequestIntra { generation: 1 }]
    ));
    assert!(s.handle(Input::Tick, 2900).is_empty());
    s.handle(Input::Picture(1), 2950);
    assert!(s.handle(Input::Tick, 3100).is_empty());
    assert_eq!(s.stats().offers, 1);
    s.handle(Input::Media(1), 5000);
    assert!(matches!(
        s.handle(Input::Tick, 5200).as_slice(),
        [Action::RequestIntra { generation: 1 }]
    ));
    s.handle(Input::Media(1), 5900);
    s.handle(Input::Tick, 5951);
    assert!(s.reoffering());
    assert_eq!(s.stats().recoveries, 1);
}

#[test]
fn no_idle_refresh_on_silence_hidden_or_stale_media_or_disabled_feedback() {
    let mut s = streaming(auto());
    s.handle(Input::Video(1), 700);
    s.handle(Input::Media(99), 1720);
    assert!(s.handle(Input::Tick, 2400).is_empty());
    s.handle(Input::Visible(false), 2401);
    s.handle(Input::Media(1), 2500);
    assert!(s.handle(Input::Tick, 2600).is_empty());
    let mut config = auto();
    config.feedback.full_intra = false;
    let mut s = streaming(config);
    s.handle(Input::Media(1), 2000);
    assert!(s.handle(Input::Tick, 2400).is_empty());
}

#[test]
fn hidden_time_and_privacy_hold_do_not_consume_presentation_budget() {
    let mut s = open(auto());
    accept(&mut s, 0);
    s.handle(Input::Hold, 1);
    assert!(s.handle(Input::Tick, 5500).is_empty());
    s.handle(Input::Reveal, 5501);
    assert!(s.handle(Input::Tick, 5600).is_empty());
    s.handle(Input::Presented(1), 5601);
    s.handle(Input::Reoffer, 5602);
    accept(&mut s, 5603);
    s.handle(Input::Visible(false), 5604);
    assert!(s.handle(Input::Tick, 25604).is_empty());
    s.handle(Input::Visible(true), 25605);
    assert!(s.handle(Input::Tick, 28104).is_empty());
    s.handle(Input::Tick, 28105);
    assert_eq!(s.stats().recoveries, 1);
}

#[test]
fn backlog_must_persist_and_decoder_identity_resets_output_timeout() {
    let mut s = streaming(auto());
    let load = |pictures, decoder| Input::Load {
        generation: 1,
        pictures,
        packets: 0,
        commits: 5,
        decoder,
        switch_pending: false,
    };
    s.handle(load(121, 0), 100);
    s.handle(load(0, 0), 2099);
    assert!(s.handle(Input::Tick, 2100).is_empty());
    s.handle(load(121, 0), 2200);
    s.handle(Input::Picture(1), 3200);
    assert!(s.handle(Input::Tick, 4199).is_empty());
    s.handle(Input::Tick, 4200);
    assert_eq!(s.stats().codec_fallback, Some(Failure::Overloaded));
    let mut s = streaming(auto());
    s.handle(load(1, 0), 100);
    s.handle(load(1, 1), 3000);
    s.handle(Input::Picture(1), 3001);
    assert!(s.handle(Input::Tick, 5999).is_empty());
    s.handle(Input::Tick, 6000);
    assert_eq!(s.stats().codec_fallback, Some(Failure::Decoder));
}
