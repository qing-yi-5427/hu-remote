//! Off-screen egui interaction checks. No remote session, native dialog,
//! credential store or clipboard is touched.
use super::{egui, vec2};
use crate::i18n::{Language, with_test_language};
use egui::{Context, Event, PointerButton, Pos2, RawInput, Rect, Response, ViewportId};

fn frame<const N: usize>(
    ctx: &Context,
    screen: Rect,
    scale: f32,
    click: Option<(Pos2, bool)>,
    draw: &mut impl FnMut(&Context) -> (Rect, [Response; N]),
) -> (Rect, [Response; N]) {
    let mut input = RawInput {
        screen_rect: Some(screen),
        ..Default::default()
    };
    input
        .viewports
        .get_mut(&ViewportId::ROOT)
        .unwrap()
        .native_pixels_per_point = Some(scale);
    if let Some((pos, pressed)) = click {
        input.events = vec![
            Event::PointerMoved(pos),
            Event::PointerButton {
                pos,
                button: PointerButton::Primary,
                pressed,
                modifiers: egui::Modifiers::NONE,
            },
        ];
    }
    let mut output = None;
    let _ = ctx.run(input, |ctx| output = Some(draw(ctx)));
    output.unwrap()
}

pub(crate) fn check<const N: usize>(
    enabled: [bool; N],
    mut draw: impl FnMut(&Context) -> (Rect, [Response; N]),
) {
    let ctx = Context::default();
    super::install(&ctx);
    for lang in Language::ALL {
        with_test_language(lang, || {
            // The same modal stays open across a DPI change. A fresh context at
            // each size misses the stale frame height that used to hide actions.
            for step in 4..=16 {
                let scale = step as f32 / 4.;
                let size = vec2(640. / scale, 480. / scale + 38.);
                let screen = Rect::from_min_size(Pos2::ZERO, size);
                for _ in 0..4 {
                    frame(&ctx, screen, scale, None, &mut draw);
                }
                let (outer, buttons) = frame(&ctx, screen, scale, None, &mut draw);
                let case = format!("{lang:?} {scale}× {outer:?} in {screen:?}");
                assert!(screen.expand(1.).contains_rect(outer), "{case}");
                for (i, button) in buttons.iter().enumerate() {
                    assert_eq!(button.enabled(), enabled[i], "{case} enabled {i}");
                    let rect = button.rect;
                    let center = rect.center();
                    assert!(outer.expand(1.).contains_rect(rect), "{case} {rect:?}");
                    assert!(button.interact_rect.contains(center), "{case} {rect:?}");
                    assert!(
                        buttons[..i].iter().all(|b| !b.rect.intersects(rect)),
                        "{case}"
                    );
                    for pressed in [true, false] {
                        let (_, after) =
                            frame(&ctx, screen, scale, Some((center, pressed)), &mut draw);
                        assert!(after[i].rect.contains(center), "{case} moved {i}");
                        for (j, other) in after.iter().enumerate() {
                            assert_eq!(
                                other.clicked(),
                                i == j && !pressed && button.enabled(),
                                "{case} action {i} at {center:?}, observed {j}"
                            );
                        }
                    }
                }
            }
        });
    }
}
