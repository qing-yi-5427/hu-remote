use super::*;
use crate::{StudioEvent, display::select_message};

type Screen = (u32, i16, i16, bool);

fn detail(rfb: &mut MemoryRfb, screens: &[Screen]) {
    let mut data = vec![0, 5, 0, 2, 0, 1, 0, 2, 0, 1, 255, 255, 255, 255, 0, 0, 0, 4];
    data.extend_from_slice(&(screens.len() as u16).to_be_bytes());
    for &(id, x, fx, main) in screens {
        let mut row = [0; 56];
        row[0..8].copy_from_slice(&1.0f64.to_be_bytes());
        row[16..20].copy_from_slice(&id.to_be_bytes());
        row[22..24].copy_from_slice(&x.to_be_bytes());
        row[30..32].copy_from_slice(&fx.to_be_bytes());
        row[32..34].copy_from_slice(&1i16.to_be_bytes());
        row[34..36].copy_from_slice(&(fx + 1).to_be_bytes());
        row[39] = u8::from(main);
        data.extend(row);
    }
    let mut wire = (data.len() as u16).to_be_bytes().to_vec();
    wire.extend(data);
    rfb.receive(&[(1105, [0; 4], &wire)]).unwrap();
}

fn drain(rfb: &MemoryRfb, state: &mut PointerState) -> Vec<u8> {
    // Discard framebuffer refreshes, then run just the queued selections.
    rfb.outbound.lock().unwrap().inner.clear();
    loop {
        let Some(item) = rfb.shared.pending.lock().unwrap().queue.pop_front() else {
            break;
        };
        item.input.send(&rfb.outbound, &rfb.shared, state).unwrap();
    }
    std::mem::take(&mut rfb.outbound.lock().unwrap().inner)
}

fn next(rfb: &MemoryRfb) -> (Vec<u32>, Option<u32>) {
    let Ok(Event::Studio(StudioEvent::Displays { displays, selected })) = rfb.events.try_recv()
    else {
        panic!("missing display list");
    };
    (displays.iter().map(|s| s.id).collect(), selected)
}

fn setup() -> (MemoryRfb, SessionControl, PointerState) {
    let (rfb, control) = advanced_rfb(true);
    rfb.shared.advanced.selection.lock().unwrap().prefer_main = true;
    (rfb, control, PointerState::default())
}

#[test]
fn standard_quality_switch_keeps_the_selected_display_and_does_not_require_control() {
    use FrameQuality::*;
    let (mut rfb, c, mut state) = setup();
    assert_eq!(c.standard_quality(), None);
    assert!(c.set_standard_quality(Some(Adaptive)).is_err());
    rfb.shared.advanced.info.lock().unwrap().quality = Some(FullColor);
    detail(&mut rfb, &[(6, 0, 1, true), (9, -1, 0, false)]);
    c.select_display(Some(9)).unwrap();
    let _ = drain(&rfb, &mut state);
    for (quality, first) in [
        (Gray16, 1001_i32),
        (Halftone, 1000),
        (Adaptive, 1011),
        (ReducedColor, 1002),
        (FullColor, 16),
    ] {
        c.set_standard_quality(Some(quality)).unwrap();
        let bytes = drain(&rfb, &mut state);
        assert_eq!(bytes[0], 2);
        assert_eq!(bytes[4..8], first.to_be_bytes());
        let n = 4 + 4 * u16::from_be_bytes([bytes[2], bytes[3]]) as usize;
        assert_eq!(bytes[n..n + 8], select_message(Some(9)));
        assert_eq!(bytes[n + 8..n + 18], [3, 0, 0, 0, 0, 0, 0, 2, 0, 1]);
        assert_eq!(
            bytes[n + 18..],
            [9, 0, 0, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 2, 0, 1]
        );
        assert_eq!(c.standard_quality(), Some(quality));
        c.set_standard_quality(Some(quality)).unwrap();
        assert!(drain(&rfb, &mut state).is_empty());
    }
    c.set_standard_quality(Some(Adaptive)).unwrap();
    assert_eq!(c.set_standard_quality(None).unwrap(), FullColor);
    let _ = drain(&rfb, &mut state);
    assert_eq!(c.standard_quality(), Some(FullColor));
}

#[test]
fn a_monitor_request_cancels_confirmation_before_any_reply() {
    let (mut rfb, c) = advanced_rfb(false);
    rfb.shared.advanced.selection.lock().unwrap().prefer_main = true;
    let mut state = PointerState::default();
    rfb.receive(&[(0, [0, 0, 2, 1], &[0; 8])]).unwrap();
    let _ = rfb.frame();
    detail(&mut rfb, &[(6, 0, 1, true), (9, -1, 0, false)]);
    assert_eq!(next(&rfb), (vec![9, 6], Some(6)));
    let permit = c.typing_permit().unwrap();
    assert_eq!(drain(&rfb, &mut state), select_message(Some(6)));
    assert!(!permit.valid_for(&c));
    let permit = c.typing_permit().unwrap();
    c.select_display(Some(9)).unwrap();
    c.type_text_with_permit("B", &permit).unwrap();
    assert_eq!(drain(&rfb, &mut state), select_message(Some(9)));
    assert!(!permit.valid_for(&c));
}

#[test]
fn legacy_list_cannot_replace_detailed_information_even_after_an_empty_report() {
    let (mut rfb, control, mut state) = setup();
    let mut old = vec![0, 2, 0, 1, 0, 2, 0, 0];
    for id in [52u32, 19] {
        old.extend_from_slice(&id.to_be_bytes());
        old.extend([0, 1, 0, 1]);
        old.extend([0; 20]);
    }
    rfb.receive(&[(1101, [0; 4], &old)]).unwrap();
    assert_eq!(next(&rfb), (vec![52, 19], None));
    assert!(drain(&rfb, &mut state).is_empty());
    detail(&mut rfb, &[(6, 0, 1, true), (9, -1, 0, false)]);
    assert_eq!(next(&rfb), (vec![9, 6], Some(6)));
    assert_eq!(drain(&rfb, &mut state), select_message(Some(6)));
    detail(&mut rfb, &[]);
    rfb.receive(&[(1101, [0; 4], &old)]).unwrap();
    assert!(rfb.events.try_recv().is_err());
    assert!(control.select_display(Some(19)).is_err());
    control.select_display(Some(9)).unwrap();
    assert_eq!(drain(&rfb, &mut state), select_message(Some(9)));
    assert_eq!(next(&rfb), (vec![9, 6], Some(9)));
}

#[test]
fn menu_uses_framebuffer_positions_but_lock_screen_recovery_uses_logical_roles() {
    let (mut rfb, control, mut state) = setup();
    detail(
        &mut rfb,
        &[(31, 0, 1, true), (42, 1, 0, false), (50, -1, 2, false)],
    );
    assert_eq!(next(&rfb), (vec![42, 31, 50], Some(31)));
    assert_eq!(drain(&rfb, &mut state), select_message(Some(31)));
    control.select_display(Some(42)).unwrap();
    assert_eq!(drain(&rfb, &mut state), select_message(Some(42)));
    assert_eq!(next(&rfb).1, Some(42));
    detail(
        &mut rfb,
        &[(150, -1, 0, false), (142, 1, 2, false), (131, 0, 1, true)],
    );
    assert_eq!(next(&rfb), (vec![150, 131, 142], Some(142)));
    assert_eq!(drain(&rfb, &mut state), select_message(Some(142)));
    // The old second secondary screen has no equivalent after unplug.
    // v0.3.5 chooses the only main display, not the first secondary.
    detail(&mut rfb, &[(242, 1, 1, false), (231, 0, 0, true)]);
    assert_eq!(next(&rfb), (vec![231, 242], Some(231)));
    assert_eq!(drain(&rfb, &mut state), select_message(Some(231)));
    control.select_display(None).unwrap();
    assert_eq!(drain(&rfb, &mut state), select_message(None));
    detail(&mut rfb, &[(442, 1, 1, false), (431, 0, 0, true)]);
    assert!(drain(&rfb, &mut state).is_empty());
}

#[test]
fn redial_restores_only_the_explicit_choice_without_a_main_screen_detour() {
    let (mut rfb, control, mut state) = setup();
    detail(
        &mut rfb,
        &[(31, 0, 0, true), (42, 1, 1, false), (50, -1, 2, false)],
    );
    assert_eq!(drain(&rfb, &mut state), select_message(Some(31)));
    assert!(control.monitor_choice().is_none());
    control.select_display(Some(50)).unwrap();
    assert_eq!(drain(&rfb, &mut state), select_message(Some(50)));
    let preference = control.monitor_choice().unwrap();
    for (screens, selected) in [
        (
            vec![(31, 0, 0, true), (50, 1, 1, false), (42, -1, 2, false)],
            50,
        ),
        (
            vec![(131, 0, 1, true), (142, 1, 0, false), (150, -1, 2, false)],
            150,
        ),
        (vec![(231, 0, 0, true), (242, 1, 1, false)], 242),
    ] {
        let (mut retry, c, mut state) = setup();
        retry.shared.advanced.selection.lock().unwrap().resume = Some(preference);
        detail(&mut retry, &[(3, 0, 0, true)]);
        assert!(drain(&retry, &mut state).is_empty());
        assert_eq!(c.monitor_choice(), Some(preference));
        detail(&mut retry, &screens);
        assert_eq!(drain(&retry, &mut state), select_message(Some(selected)));
    }

    control.select_display(None).unwrap();
    assert_eq!(drain(&rfb, &mut state), select_message(None));
    let (mut retry, c, mut state) = setup();
    retry.shared.advanced.selection.lock().unwrap().resume = control.monitor_choice();
    detail(&mut retry, &[(31, 0, 0, true), (42, 1, 1, false)]);
    assert_eq!(next(&retry).1, None);
    assert!(drain(&retry, &mut state).is_empty());
    assert_eq!(c.monitor_choice(), control.monitor_choice());
}

#[test]
fn a_removed_display_does_not_latch_an_automatic_combined_choice() {
    let (mut rfb, control, mut state) = setup();
    detail(&mut rfb, &[(1, 0, 0, true), (2, 1, 1, false)]);
    assert_eq!(drain(&rfb, &mut state), select_message(Some(1)));
    control.select_display(Some(2)).unwrap();
    assert_eq!(drain(&rfb, &mut state), select_message(Some(2)));
    detail(&mut rfb, &[(11, 0, 0, true)]);
    assert_eq!(drain(&rfb, &mut state), select_message(None));
    detail(&mut rfb, &[(11, 0, 0, true), (12, 1, 1, false)]);
    assert_eq!(drain(&rfb, &mut state), select_message(Some(11)));
}

#[test]
fn queued_switches_recheck_ids_and_never_roll_back_a_newer_layout() {
    let (mut rfb, control, mut state) = setup();
    detail(&mut rfb, &[(1, 0, 0, true), (2, 1, 1, false)]);
    control.select_display(Some(2)).unwrap();
    // Keep the old main ID on a secondary screen after an intermediate
    // replacement. Blindly applying the first queued 1 would change roles.
    detail(&mut rfb, &[(10, 0, 0, true), (12, 1, 1, false)]);
    detail(&mut rfb, &[(1, 1, 1, false), (10, 0, 0, true)]);
    assert_eq!(drain(&rfb, &mut state), select_message(Some(10)));
    assert_eq!(
        rfb.shared.advanced.selection.lock().unwrap().selected,
        Some(10)
    );
    control.select_display(Some(10)).unwrap();
    assert!(drain(&rfb, &mut state).is_empty());
}

#[test]
fn ambiguous_main_and_unencrypted_screen_lists_do_not_choose_a_monitor() {
    let (mut rfb, _control, mut state) = setup();
    let bytes = [
        0, 0, 0, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 4, 81, 0, 20, 0, 5, 0, 2, 0, 1, 0, 2, 0, 1, 0, 0,
        0, 15, 0, 0, 0, 4, 0, 0,
    ];
    let mut inbound = Inbound {
        inner: &bytes[..],
        tunnel: None,
    };
    rfb.protocol
        .read_message(&mut inbound, &rfb.outbound, &rfb.shared)
        .unwrap();
    assert_eq!(rfb.shared.advanced.current.id(), u32::MAX);
    detail(&mut rfb, &[(1, 0, 0, true), (2, 1, 1, true)]);
    assert_eq!(next(&rfb).1, None);
    assert!(drain(&rfb, &mut state).is_empty());
}
