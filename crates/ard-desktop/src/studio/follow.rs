// SPDX-License-Identifier: MPL-2.0
// Window following ported from vendor/viewer/ard.html. See vendor/viewer/LICENSE.

//! Keep the current image during a drag and re-offer only the final mode.
//! For HP the writer owns the request, including the single retry allowed by
//! VirtualGate. A successful enqueue alone may still be ignored by the writer.

use super::VirtualResolution;
use ard_core::hp_control::DisplayRequest;
use std::time::{Duration, Instant};

pub(super) const DEBOUNCE: Duration = Duration::from_millis(250);
const MIN_CHANGE: u16 = 24;

#[derive(Debug, PartialEq, Eq)]
pub(super) enum Step {
    Idle,
    Wait(Duration),
    Send(DisplayRequest),
}

#[derive(Clone, Copy)]
pub(super) struct Window {
    pub client: [f32; 2],
    pub fullscreen: bool,
    pub hp: bool,
}

struct Restore {
    normal: [f32; 2],
    mini: Option<[f32; 2]>,
    restored: Option<DisplayRequest>,
}

impl Restore {
    fn local_only(&mut self, view: Window, target: DisplayRequest, minimum: u16) -> bool {
        // A native restore can span multiple frames. Never send a late mini
        // rectangle or treat the host's own restore as a manual resize.
        if view.fullscreen {
            return false;
        }
        if self.restored.is_none() {
            let close = |size: [f32; 2]| {
                size.into_iter()
                    .zip(view.client)
                    .all(|(a, b)| (a - b).abs() <= 1.)
            };
            if close(self.normal) {
                self.restored = Some(target);
            } else {
                return self.mini.is_some_and(close);
            }
        }
        !target.changed_from(self.restored, minimum).unwrap_or(false)
    }
}

#[derive(Default)]
pub(super) struct Follow {
    restore: Option<Restore>,
    last: Option<DisplayRequest>,
    fixed: Option<DisplayRequest>,
    timer: Option<(DisplayRequest, Instant)>,
}

impl Follow {
    pub fn start(&mut self, initial: Option<DisplayRequest>, setting: VirtualResolution) {
        self.last = initial;
        self.select(initial, setting);
    }

    pub fn select(&mut self, target: Option<DisplayRequest>, setting: VirtualResolution) {
        // FixedWindow is calculated with the original monitor's scale and
        // aspect ratio. Never recalculate it on DPI or monitor changes.
        self.restore = None;
        self.fixed = target.filter(|_| !setting.follows_window());
        self.suspend();
    }

    pub fn fixed_request(&self) -> Option<DisplayRequest> {
        self.fixed
    }

    /// Pin the accepted mode, never a window size still being debounced.
    /// The same request also survives an automatic redial.
    pub fn hold_current(&mut self, hold: bool) {
        self.restore = None;
        self.fixed = self.last.filter(|_| hold);
        self.suspend();
    }

    pub fn mini(&mut self, entering: bool, client: [f32; 2]) {
        self.suspend();
        if entering {
            self.restore = Some(Restore {
                normal: client,
                mini: None,
                restored: None,
            });
        } else if let Some(restore) = &mut self.restore {
            restore.mini = Some(client);
        }
    }

    pub fn suspend(&mut self) {
        self.timer = None;
    }

    pub fn accepted(&mut self, request: DisplayRequest) {
        self.last = Some(request);
        self.suspend();
    }

    pub fn poll(
        &mut self,
        now: Instant,
        view: Window,
        viewport: impl FnOnce() -> Option<DisplayRequest>,
    ) -> Step {
        let Some(target) = self.fixed.or_else(viewport) else {
            self.suspend();
            return Step::Idle;
        };
        // A deliberate fixed setting must take effect even for a tiny
        // adjustment. Keep the standard virtual RFB path's existing timing.
        let minimum = if view.hp && self.fixed.is_none() {
            MIN_CHANGE
        } else {
            2
        };
        if self.fixed.is_none()
            && self
                .restore
                .as_mut()
                .is_some_and(|r| r.local_only(view, target, minimum))
        {
            self.suspend();
            return Step::Idle;
        }
        if self.last == Some(target) || !target.changed_from(self.last, minimum).unwrap_or(false) {
            self.restore = None;
            self.suspend();
            return Step::Idle;
        }
        let delay = if view.hp {
            DEBOUNCE
        } else {
            Duration::from_millis(200)
        };
        if let Some((waiting, deadline)) = self.timer
            && waiting == target
        {
            if now < deadline {
                return Step::Wait(deadline - now);
            }
            // A busy writer may ignore the signal without producing an
            // event. Resizing(true/false) otherwise supersedes this timer.
            self.timer = Some((target, now + delay));
            self.restore = None;
            return Step::Send(target);
        }
        self.timer = Some((target, now + delay));
        Step::Wait(delay)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const HP: Window = Window {
        client: [1280., 758.],
        fullscreen: false,
        hp: true,
    };
    const RFB: Window = Window { hp: false, ..HP };

    fn mode(width: u32) -> DisplayRequest {
        DisplayRequest::new(width, 720, 1)
    }

    fn follow() -> (Follow, Instant) {
        let mut f = Follow::default();
        f.start(Some(mode(1280)), VirtualResolution::Logical);
        (f, Instant::now())
    }

    #[test]
    fn use_normalized_points_except_for_native_pixels_and_dpi_switches() {
        let (mut f, now) = follow();
        assert_eq!(f.poll(now, HP, || Some(mode(1302))), Step::Idle);
        assert_eq!(f.poll(now, HP, || Some(mode(1304))), Step::Wait(DEBOUNCE));
        let native = DisplayRequest {
            native_pixels: true,
            ..mode(1284)
        };
        assert_eq!(f.poll(now, HP, || Some(native)), Step::Wait(DEBOUNCE));
        let retina = DisplayRequest {
            scale: 2,
            ..mode(1280)
        };
        assert_eq!(f.poll(now, HP, || Some(retina)), Step::Wait(DEBOUNCE));
        let max = DisplayRequest::new(3840, 2160, 1);
        f.accepted(max);
        assert_eq!(
            f.poll(now, HP, || Some(DisplayRequest::new(7680, 4320, 1))),
            Step::Idle
        );
    }

    #[test]
    fn drag_restarts_debounce_and_only_the_final_stable_size_is_sent() {
        let (mut f, now) = follow();
        let ms = |t| now + Duration::from_millis(t);
        assert_eq!(f.poll(now, HP, || Some(mode(1400))), Step::Wait(DEBOUNCE));
        assert_eq!(
            f.poll(ms(249), HP, || Some(mode(1440))),
            Step::Wait(DEBOUNCE)
        );
        assert_eq!(
            f.poll(ms(498), HP, || Some(mode(1440))),
            Step::Wait(Duration::from_millis(1))
        );
        assert_eq!(
            f.poll(ms(499), HP, || Some(mode(1440))),
            Step::Send(mode(1440))
        );
        f.accepted(mode(1440));
        assert_eq!(f.poll(ms(1000), HP, || Some(mode(1440))), Step::Idle);
    }

    #[test]
    fn recheck_latest_size_after_busy_writer_or_gate_rollback() {
        let (mut f, now) = follow();
        let mut at = now;
        for (w, expected) in [
            (1600, Step::Wait(DEBOUNCE)),
            (1600, Step::Send(mode(1600))),
            (1600, Step::Send(mode(1600))), // no writer acceptance
            (1440, Step::Wait(DEBOUNCE)),
            (1440, Step::Send(mode(1440))),
        ] {
            assert_eq!(f.poll(at, HP, || Some(mode(w))), expected);
            at += DEBOUNCE;
        }
        f.accepted(mode(1280)); // unchanged first answer
        assert_eq!(f.poll(at, HP, || Some(mode(1440))), Step::Wait(DEBOUNCE));
        at += DEBOUNCE;
        assert_eq!(f.poll(at, HP, || Some(mode(1440))), Step::Send(mode(1440)));
        f.accepted(mode(1440)); // gate has consumed its retry
        assert_eq!(f.poll(at + DEBOUNCE, HP, || Some(mode(1440))), Step::Idle);
    }

    #[test]
    fn holding_current_size_cancels_pending_follow_until_resumed_or_reconfigured() {
        let (mut f, now) = follow();
        assert_eq!(f.poll(now, HP, || Some(mode(1536))), Step::Wait(DEBOUNCE));
        f.hold_current(true);
        assert_eq!(f.fixed_request(), Some(mode(1280)));
        assert_eq!(f.poll(now + DEBOUNCE, HP, || panic!()), Step::Idle);
        f.hold_current(false);
        assert_eq!(f.poll(now, HP, || Some(mode(1920))), Step::Wait(DEBOUNCE));
        assert_eq!(
            f.poll(now + DEBOUNCE, HP, || Some(mode(1920))),
            Step::Send(mode(1920))
        );
        f.accepted(mode(1920));
        f.hold_current(true);
        f.select(None, VirtualResolution::Retina);
        assert_eq!(f.fixed_request(), None);
    }

    #[test]
    fn suspension_discards_pending_sizes_and_fixed_modes_require_explicit_change() {
        let (mut f, now) = follow();
        assert_eq!(f.poll(now, HP, || Some(mode(1600))), Step::Wait(DEBOUNCE));
        f.suspend(); // mini preview, local drag, minimize or re-offer
        let at = now + DEBOUNCE;
        assert_eq!(f.poll(at, HP, || Some(mode(1600))), Step::Wait(DEBOUNCE));
        for kind in [VirtualResolution::FixedWindow, VirtualResolution::Fixed4k] {
            f.start(Some(mode(1280)), kind);
            assert_eq!(
                f.poll(at, HP, || panic!("fixed mode consulted viewport")),
                Step::Idle
            );
        }
        f.select(Some(mode(1288)), VirtualResolution::FixedWindow);
        assert_eq!(f.poll(at, HP, || None), Step::Wait(DEBOUNCE));
        assert_eq!(f.poll(at + DEBOUNCE, HP, || None), Step::Send(mode(1288)));
        f.accepted(mode(1288));
        f.select(None, VirtualResolution::Logical);
        assert_eq!(
            f.poll(at, RFB, || Some(mode(1300))),
            Step::Wait(Duration::from_millis(200))
        );
    }

    #[test]
    fn delayed_mini_restore_keeps_remote_size_until_a_real_resize() {
        let (mut f, now) = follow();
        let mini = Window {
            client: [480., 330.],
            ..HP
        };
        let normal = Window {
            client: [1280., 759.],
            ..HP
        };
        let manual = Window {
            client: [1400., 900.],
            ..HP
        };
        f.accepted(mode(1440)); // current Mac size differs from normal window
        f.mini(true, HP.client);
        f.mini(false, mini.client);
        let mut at = now;
        for w in [mini, mini, normal, normal] {
            assert_eq!(f.poll(at, w, || Some(mode(w.client[0] as u32))), Step::Idle);
            at += DEBOUNCE;
        }
        assert_eq!(
            f.poll(at, manual, || Some(mode(1400))),
            Step::Wait(DEBOUNCE)
        );
        assert_eq!(
            f.poll(at + DEBOUNCE, manual, || Some(mode(1400))),
            Step::Send(mode(1400))
        );
    }

    #[test]
    fn maximize_or_f11_can_replace_an_intermediate_restore() {
        for view in [HP, RFB] {
            for fullscreen in [false, true] {
                let (mut f, now) = follow();
                f.mini(true, view.client);
                f.mini(false, [480., 330.]);
                let transient = Window {
                    client: [1200., 750.],
                    ..view
                };
                let after = Window {
                    client: [1920., 1080.],
                    fullscreen,
                    ..view
                };
                let delay = if view.hp {
                    DEBOUNCE
                } else {
                    Duration::from_millis(200)
                };
                assert_eq!(
                    f.poll(now, transient, || Some(mode(1200))),
                    Step::Wait(delay)
                );
                let at = now + Duration::from_millis(100);
                assert_eq!(f.poll(at, after, || Some(mode(1920))), Step::Wait(delay));
                assert_eq!(
                    f.poll(at + delay, after, || Some(mode(1920))),
                    Step::Send(mode(1920))
                );
            }
        }
    }
}
