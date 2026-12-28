// SPDX-License-Identifier: MPL-2.0
// Ported from vendor/viewer/ard. See vendor/viewer/LICENSE.

use super::*;

struct Sample<'a> {
    copy: Option<(u16, u16)>,
    map: Option<&'a str>,
}

impl Readback for Sample<'_> {
    fn sample(&mut self, x: u16, y: u16) {
        assert!(self.copy.replace((x, y)).is_none());
    }
    fn luma(&mut self, out: &mut Vec<u8>) -> bool {
        let map = self.map.take().expect("unexpected GPU readback");
        if map == "busy" {
            return false;
        }
        assert_eq!(map.len(), 8192);
        out.extend(
            (0..map.len())
                .step_by(2)
                .map(|i| u8::from_str_radix(&map[i..i + 2], 16).unwrap()),
        );
        true
    }
}

#[test]
#[ignore = "node qa/native/hp_cursor/compare.mjs provides simulated GPU events"]
fn js_v035() {
    let file = std::env::var_os("HU_CURSOR_VECTORS").unwrap();
    let text = std::fs::read_to_string(file).unwrap();
    let mut overlay = CursorOverlay::default();
    let (mut cases, mut decisions, mut events, mut samples, mut maps, mut changes) =
        (0, 0, 0, 0, 0, 0);
    let mut size = (0, 0);
    let mut name = "";
    for (i, row) in text.lines().enumerate() {
        let line = i + 1;
        let fields: Vec<_> = row.split('\t').collect();
        let flag = |n: usize| fields[n] == "1";
        let number = |n: usize| fields[n].parse::<u16>().unwrap();
        match fields[0] {
            "policy" => {
                let mut p = CursorPolicy::new(flag(1), !flag(4), flag(5));
                if fields[2] != "-1" {
                    p.reported(flag(2));
                }
                p.set_control(flag(6));
                let mut visible = Capture::default();
                if fields[3] != "-1" {
                    visible = Capture {
                        without_cursor: number(3) & 1 != 0,
                        on_virtual_display: number(3) & 2 != 0,
                    };
                    p.presented(&StreamConfig {
                        capture_without_cursor: visible.without_cursor,
                        capture_on_virtual_display: visible.on_virtual_display,
                        ..StreamConfig::default()
                    });
                }
                p.set_local(flag(4));
                let offer = p.offer();
                assert_eq!(offer.without_cursor, flag(7), "policy row {line}");
                assert_eq!(offer.on_virtual_display, flag(8), "policy row {line}");
                assert_eq!(p.take_reoffer(false, false), None);
                assert_eq!(p.take_reoffer(true, true), None);
                assert_eq!(
                    p.take_reoffer(true, false),
                    flag(9).then_some(offer),
                    "reoffer row {line}"
                );
                assert_eq!(p.take_reoffer(true, false), None);
                assert_eq!(visible.allow_remote_position(), flag(10), "move row {line}");
                assert_eq!(
                    visible.hide_local(true, false),
                    flag(11),
                    "hidden row {line}"
                );
                assert_eq!(
                    visible.hide_local(true, true),
                    flag(12),
                    "overlay row {line}"
                );
                assert!(visible.hide_local(false, false));
                decisions += 1;
            }
            "new" => {
                cases += 1;
                name = fields[1];
                size = (number(2), number(3));
                assert_eq!(overlay.deadline(), None);
            }
            "move" | "poll" => {
                let now = fields[1].parse::<u64>().unwrap();
                let old = overlay.hidden();
                if fields[0] == "move" {
                    overlay.moved(number(2), number(3), flag(4), now);
                } else {
                    let mut s = Sample {
                        copy: None,
                        map: (fields[4] != "-").then_some(fields[4]),
                    };
                    let expected = fields[3]
                        .split_once(',')
                        .map(|(x, y)| (x.parse().unwrap(), y.parse().unwrap()));
                    assert_eq!(overlay.deadline(), Some(now), "{name} timer at {line}");
                    let changed = overlay.poll(now, size, flag(2), &mut s);
                    assert_eq!(changed, old != flag(5), "{name} refresh at {line}");
                    assert_eq!(s.copy, expected, "{name} copy at {line}");
                    assert!(s.map.is_none(), "{name} missing map at {line}");
                    samples += usize::from(expected.is_some());
                    maps += usize::from(fields[4] != "-");
                    changes += usize::from(changed);
                }
                let deadline = (fields[6] != "-").then(|| fields[6].parse().unwrap());
                assert_eq!(overlay.hidden(), flag(5), "{name} hidden at {line}");
                assert_eq!(overlay.deadline(), deadline, "{name} next timer at {line}");
                events += 1;
            }
            "reset" => {
                overlay.reset();
                assert!(!overlay.hidden());
                assert_eq!(overlay.deadline(), None);
            }
            _ => panic!("unknown row {line}"),
        }
    }
    assert_eq!(decisions, 480);
    assert_eq!(cases, 10);
    assert!(events > 1500 && samples > 200 && maps > 200 && changes > 10);
    println!(
        "{decisions} cursor policies, {cases} scenes, {events} timed inputs, {samples} copies, {maps} maps and {changes} visibility changes matched"
    );
}
