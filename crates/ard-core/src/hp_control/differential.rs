// SPDX-License-Identifier: MPL-2.0
// Ported from vendor/viewer/ard. See vendor/viewer/LICENSE.

//! Consume the output of the JS reference without adding a JS or JSON
//! runtime dependency to either client.
use super::feedback::*;
use super::*;

fn bytes(hex: &str) -> Vec<u8> {
    assert_eq!(hex.len() % 2, 0);
    (0..hex.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&hex[i..i + 2], 16).unwrap())
        .collect()
}

fn parse<T: std::str::FromStr>(s: &str) -> T {
    s.parse().unwrap_or_else(|_| panic!("bad value {s}"))
}

fn codec(s: &str) -> Option<VideoCodec> {
    match s {
        "h264" => Some(VideoCodec::H264),
        "hevc" => Some(VideoCodec::Hevc),
        "auto" | "-" | "" => None,
        _ => panic!("unexpected codec {s}"),
    }
}

#[test]
#[ignore = "run node qa/native/hp_control/compare.mjs"]
fn js_v035() {
    let file = std::env::var_os("HU_CONTROL_VECTORS").expect("run compare.mjs");
    let vectors = std::fs::read_to_string(file).unwrap();
    let mut streams: [_; 4] = std::array::from_fn(|_| Reception::new(24.0));
    let mut rate = VideoRateFeedback::default();
    let mut offers = Vec::new();
    let mut previous = None;
    let mut replay = None;
    let mut counts = std::collections::BTreeMap::new();
    for line in vectors.lines() {
        let v = line.split('\t').collect::<Vec<_>>();
        *counts.entry(v[0]).or_insert(0usize) += 1;
        match v[0] {
            "session" => replay = Some(session::replay::Replay::new(&v)),
            "event" => replay.as_mut().unwrap().step(&v),
            "hello" => {
                let actual =
                    parse_message1(&bytes(v[1])).map_or_else(|_| "-".to_string(), |s| s.join("|"));
                assert_eq!(actual, v[2], "{line}");
            }
            "ports" => {
                let actual = parse_stream_ports(&bytes(v[1]));
                let expected = (v[2] != "-").then(|| Ports {
                    audio: parse(v[2]),
                    video: parse(v[3]),
                });
                assert_eq!(actual, expected, "{line}");
            }
            "offer" => {
                let secrets = negotiation::Secrets {
                    session_id: std::array::from_fn(|i| 0xa0 + i as u8),
                    keys: Box::new(StreamKeys {
                        audio: std::array::from_fn(|i| i as u8),
                        video: std::array::from_fn(|i| 255 - i as u8),
                    }),
                    audio_ssrc: 0x11223344,
                    video_ssrc: 0xf1e2d3c4,
                    call_ids: [
                        "6c2abaf6-be13-413a-9c3e-2094daf1c85b".into(),
                        "AAAAAAAA-BBBB-4CCC-8DDD-EEEEEEEEEEEE".into(),
                    ],
                };
                let ntp = ntp_from_unix_ms(parse(v[1]));
                assert_eq!(ntp, parse::<u64>(v[2]));
                let codecs = v[3].split(',').filter_map(codec).collect::<Vec<_>>();
                let out = negotiation::build_offer(
                    &secrets,
                    ntp,
                    &Endpoint::default(),
                    &codecs,
                    parse(v[4]),
                    parse(v[5]),
                )
                .unwrap();
                // zlib-rs and CompressionStream are free to choose different
                // legal DEFLATE tokens. JS verifies every raw field and both
                // inflated protobuf payloads in a second, independent pass.
                offers.push(
                    out.iter()
                        .map(|byte| format!("{byte:02x}"))
                        .collect::<String>(),
                );
            }
            "answer" => {
                let actual = parse_answer(&bytes(v[2]), parse(v[1])).map_or_else(
                    |_| "-".to_string(),
                    |ans| {
                        format!(
                            "{},{},{},{},{},{}",
                            ans.version,
                            ans.audio_ssrc,
                            ans.video.ssrc,
                            ans.video.width,
                            ans.video.height,
                            ans.video.stripes
                        )
                    },
                );
                assert_eq!(
                    actual, v[3],
                    "answer #{} expected {} requested {}",
                    counts["answer"], v[3], v[1]
                );
            }
            "displayDefault" => {
                let default = virtual_display_message(None).unwrap();
                assert_eq!(default, bytes(v[1]));
                let modes = [
                    (1920, 1080),
                    (1440, 900),
                    (1920, 1080),
                    (1440, 810),
                    (1312, 848),
                ]
                .map(|(width, height)| DisplayMode {
                    width,
                    height,
                    pixel_width: width * 2,
                    pixel_height: height * 2,
                });
                let display = || VirtualDisplay {
                    name: "Screen Sharing Virtual Display",
                    largest: (0, 0),
                    modes: &modes,
                };
                let double = virtual_displays_message(&[display(), display()]).unwrap();
                assert_eq!(double, bytes(v[2]));
            }
            "display" => {
                let request = DisplayRequest::new(parse(v[1]), parse(v[2]), parse(v[3]));
                assert_eq!(
                    virtual_display_message(Some(request)).unwrap(),
                    bytes(v[4]),
                    "{line}"
                );
            }
            "size" => {
                let size = (parse::<u32>(v[1]), parse::<u32>(v[2]));
                let dpr = parse::<f64>(v[3]);
                let screen = (3840. / dpr, 2160. / dpr);
                let request = if v[4] == "fixed" {
                    fixed_window_display(size, dpr, screen)
                } else {
                    parse_display_request(
                        v[4],
                        Some(Viewport {
                            width: f64::from(size.0) / dpr,
                            height: f64::from(size.1) / dpr,
                            dpr,
                            screen_width: screen.0,
                            screen_height: screen.1,
                            physical: true,
                        }),
                    )
                };
                let expected = if v[7] == "0" {
                    None
                } else {
                    Some(DisplayRequest {
                        width: parse(v[5]),
                        height: parse(v[6]),
                        scale: parse(v[7]),
                        high_dpi: if v[8] == "-" { None } else { Some(parse(v[8])) },
                        native_pixels: parse(v[9]),
                    })
                };
                assert_eq!(request, expected, "{line}");
                let changed = request.is_some_and(|r| r.changed_from(previous, 24).unwrap());
                assert_eq!(changed, parse::<bool>(v[10]), "{line}");
                previous = request;
            }
            "hp" => assert_eq!(
                offers_high_performance(&[1, 2, 3, parse(v[1])]),
                parse::<bool>(v[2]),
                "{line}"
            ),
            "codec" => {
                let available = v[1].split(',').filter_map(codec).collect::<Vec<_>>();
                assert_eq!(
                    VideoCodec::choose(&available, codec(v[2]), parse(v[3])),
                    codec(v[4]),
                    "{line}"
                );
            }
            "ack" => {
                assert_eq!(
                    picture_ack(parse(v[1]), parse(v[2])).as_slice(),
                    bytes(v[3]),
                    "{line}"
                );
                assert_eq!(
                    full_intra_request(parse(v[1])).as_slice(),
                    bytes(v[4]),
                    "{line}"
                );
            }
            "rtp" => {
                let timestamp = parse(v[3]);
                let now = parse(v[4]);
                rate.receive(timestamp, now);
                assert_eq!(
                    streams[parse::<usize>(v[1])].update(parse(v[2]), timestamp, now),
                    parse::<bool>(v[5]),
                    "{line}"
                );
            }
            "sr" => streams[parse::<usize>(v[1])].sender_report(parse(v[2]), parse(v[3])),
            "rate" => assert_eq!(
                rate.report(parse(v[1]), parse(v[2])).unwrap().as_slice(),
                bytes(v[3]),
                "{line}"
            ),
            "rr" => {
                let blocks = streams
                    .iter_mut()
                    .enumerate()
                    .filter_map(|(i, s)| {
                        s.report(0xffff_fffeu32.wrapping_add(i as u32), parse(v[2]))
                    })
                    .collect::<Vec<_>>();
                assert_eq!(
                    reception_report(parse(v[1]), &blocks).unwrap(),
                    bytes(v[3]),
                    "{line}"
                );
            }
            _ => panic!("unexpected record {line}"),
        }
    }
    assert_eq!(counts["rtp"], 16600);
    assert_eq!(offers.len(), 24);
    std::fs::write(
        std::env::var_os("HU_NATIVE_OFFERS").unwrap(),
        offers.join("\n"),
    )
    .unwrap();
    println!("JS vs Rust comparison passed {counts:?}");
}
