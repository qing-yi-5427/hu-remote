// SPDX-License-Identifier: MPL-2.0
// Wire compatibility with android/viewer/input.js and vendor/viewer/ard/ard-patch.js.

/// Both RFB gesture records must be in a single write. JS rounds a negative
/// half towards positive infinity, unlike f64::round.
pub(crate) fn wheel(x: u16, y: u16, dx: f32, dy: f32) -> [u8; 94] {
    let mut bytes = [0; 94];
    bytes[..8].copy_from_slice(&[23, 0, 0, 32, 0, 2, 0, 8]);
    bytes[23] = 1;
    bytes[36..44].copy_from_slice(&[23, 0, 0, 54, 0, 1, 0, 11]);
    for (axis, value) in [dx, dy].into_iter().enumerate() {
        let f = axis * 4;
        let s = axis * 2;
        let lines = f64::from(value) / 45.0;
        let round = |n: f64| (n + 0.5).floor() as i32;
        let step = if value == 0.0 {
            0
        } else if value > 0.0 {
            round(lines).max(1)
        } else {
            round(lines).min(-1)
        };
        bytes[8 + f..12 + f].copy_from_slice(&(lines as f32).to_be_bytes());
        bytes[44 + s..46 + s].copy_from_slice(&(step as i16).to_be_bytes());
        bytes[50 + f..54 + f].copy_from_slice(&round(lines * 65536.0).to_be_bytes());
        bytes[62 + f..66 + f].copy_from_slice(&round(value.into()).to_be_bytes());
    }
    for offset in [32, 90] {
        bytes[offset..offset + 2].copy_from_slice(&x.to_be_bytes());
        bytes[offset + 2..offset + 4].copy_from_slice(&y.to_be_bytes());
    }
    bytes
}

pub(crate) fn magnify(x: u16, y: u16, phase: u8, ratio: f64) -> Vec<u8> {
    let mut bytes = Vec::with_capacity(88);
    let series = |bytes: &mut Vec<u8>, kind: u8| {
        bytes.extend_from_slice(&[23, 0, 0, 12, 0, 1, 0, kind, 0, 0, 0, 6]);
        bytes.extend_from_slice(&x.to_be_bytes());
        bytes.extend_from_slice(&y.to_be_bytes());
    };
    let change = |bytes: &mut Vec<u8>, phase: u8, delta: f64| {
        bytes.extend_from_slice(&[23, 0, 0, 32, 0, 2, 0, 3]);
        bytes.extend_from_slice(&delta.to_be_bytes());
        bytes.extend_from_slice(&x.to_be_bytes());
        bytes.extend_from_slice(&y.to_be_bytes());
        bytes.extend_from_slice(&u64::from(phase).to_be_bytes());
        bytes.extend_from_slice(&4_u64.to_be_bytes());
    };
    if phase == 1 {
        series(&mut bytes, 1);
        change(&mut bytes, 1, 0.0);
    }
    if matches!(phase, 4 | 8) {
        change(&mut bytes, phase, 0.0);
        series(&mut bytes, 2);
    } else if ratio != 1.0 {
        change(&mut bytes, 2, ratio - 1.0);
    }
    bytes
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::display::{DisplayInfo, Selection, select_message};
    fn hex(s: &str) -> Vec<u8> {
        if s == "-" {
            return Vec::new();
        }
        (0..s.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap())
            .collect()
    }
    fn opt(s: &str) -> Option<u32> {
        (s != "-").then(|| s.parse().unwrap())
    }

    #[test]
    fn matches_reference_wire_and_display_roles() {
        let mut selection = Selection::default();
        let mut list = vec![];
        let mut count = 0;
        for line in include_str!("wire-reference.txt").lines() {
            let fields: Vec<_> = line.split_whitespace().collect();
            let n = |i: usize| fields[i].parse::<u16>().unwrap();
            match fields[0] {
                "quality" => {
                    use crate::FrameQuality::*;
                    let preset = match fields[1] {
                        "millions" => FullColor,
                        "thousands" => ReducedColor,
                        "gray" => Gray16,
                        "halftone" => Halftone,
                        "adaptive" => Adaptive,
                        "highperf" => FullColor,
                        _ => panic!("unknown preset"),
                    };
                    assert_eq!(
                        crate::protocol::apple_encodings(preset, true, fields[1] == "highperf"),
                        hex(fields[2])
                    );
                }
                "pinch" => assert_eq!(
                    magnify(
                        n(1),
                        n(2),
                        fields[3].parse().unwrap(),
                        fields[4].parse().unwrap()
                    ),
                    hex(fields[5])
                ),
                "wheel" => assert_eq!(
                    wheel(
                        n(1),
                        n(2),
                        fields[3].parse().unwrap(),
                        fields[4].parse().unwrap()
                    )
                    .as_slice(),
                    hex(fields[5])
                ),
                "select" => assert_eq!(select_message(opt(fields[1])).as_slice(), hex(fields[2])),
                "info" => {
                    let decoded = DisplayInfo::parse(&hex(fields[1]));
                    if fields[2] == "-" {
                        assert!(decoded.is_err());
                    } else {
                        let info = decoded.unwrap();
                        let mut rendered = format!(
                            "{}/{}/{}/{}/{}",
                            info.version, info.width, info.height, info.current, info.flags
                        );
                        for d in &info.displays {
                            rendered.push_str(&format!(
                                "/{},{},{},{},{},{},{},{},{}",
                                d.id,
                                u8::from(d.main),
                                d.scale,
                                d.x,
                                d.y,
                                d.fb_x,
                                d.fb_y,
                                d.width,
                                d.height
                            ));
                        }
                        assert_eq!(rendered, fields[2]);
                        list = info.displays;
                    }
                }
                "role" => {
                    if n(1) % 4 == 0 {
                        selection = Selection::default();
                        selection.prefer_main = n(2) != 0;
                        selection.displays = list.clone();
                        if let Some(id) = opt(fields[3]) {
                            assert!(selection.select(Some(id)));
                        }
                    }
                    let screens = fields[4]
                        .split(',')
                        .zip(list.iter())
                        .map(|(id, d)| {
                            let mut d = d.clone();
                            d.id = id.parse().unwrap();
                            d
                        })
                        .collect();
                    selection.update(screens);
                    assert_eq!(selection.selected, opt(fields[5]), "{line}");
                }
                _ => panic!("unknown case"),
            }
            count += 1;
        }
        assert_eq!(count, 78);
    }
}
