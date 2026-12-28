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
    let mut previous = None;
    let mut counts = std::collections::BTreeMap::new();
    for line in vectors.lines() {
        let v = line.split('\t').collect::<Vec<_>>();
        *counts.entry(v[0]).or_insert(0usize) += 1;
        match v[0] {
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
    println!("JS vs Rust comparison passed {counts:?}");
}
