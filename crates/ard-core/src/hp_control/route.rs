// SPDX-License-Identifier: MPL-2.0
// Ported from vendor/viewer/ard. See vendor/viewer/LICENSE.

//! Virtual screen ownership. A 0x1d request alone grants no authority to
//! expose the console. The owner feeds authenticated DisplayInfo2 and the
//! presenter's *visibility* acknowledgment through this gate.

use super::{DisplayMode, DisplayRequest, Video};
use crate::Error;

type Size = (u16, u16);
pub(super) const ROUTE_TIMEOUT_MS: u64 = 7000;
const SLEEP_DEBOUNCE_MS: u64 = 500;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GateAction {
    None,
    /// May submit this candidate for display. Await actual visibility before
    /// calling presented() or enabling remote control.
    Reveal,
    /// Release delivered input at its previous wire position and send mode
    /// 0. Retain a staged candidate only while waiting for delayed metadata.
    Hold,
    /// Discard the untrusted raster and negotiate fresh media keys once.
    Restart,
    Reject,
    RemoteEnded,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Route {
    Ready,
    /// A completed picture arrived before authenticated virtual metadata.
    Waiting(Size),
    /// The Mac contradicted the existing layout. Wait for a virtual route.
    Invalid,
    /// An offer on the confirmed route is pending. Ignore stale pictures.
    Restarting,
}

#[derive(Clone, Copy, Debug)]
struct PendingResize {
    previous: Option<DisplayRequest>,
    previous_picture: Option<Size>,
    mode: DisplayMode,
    reported: Option<Size>,
    answered: Option<Size>,
    prepared: bool,
    unchanged: bool,
    retry: bool,
}

#[derive(Debug)]
pub struct VirtualGate {
    required: bool,
    login_granted: bool,
    high_performance: bool,
    encrypted: bool,
    reported: Option<bool>,
    presented: bool,
    presented_hp: bool,
    awaiting_virtual: bool,
    route: Route,
    route_deadline: Option<u64>,
    sleep_deadline: Option<u64>,
    closed: bool,
    requested: Option<DisplayRequest>,
    logical: Option<Size>,
    picture: Option<Size>,
    staged: Option<Size>,
    reported_logical: Option<Size>,
    pending: Option<PendingResize>,
    retry: Option<DisplayMode>,
}

impl VirtualGate {
    /// login_granted is true exclusively for a successful ARD command 2
    /// selection. A shared login must never fall back to a standard virtual
    /// display unless such a grant exists.
    pub fn new(
        required: bool,
        login_granted: bool,
        high_performance: bool,
        requested: Option<DisplayRequest>,
    ) -> Result<Self, Error> {
        if required && !login_granted && !high_performance {
            return Err(Error::Protocol("Mac 未批准虚拟屏幕。"));
        }
        if let Some(request) = requested {
            request.mode()?;
        }
        Ok(Self {
            required,
            login_granted,
            high_performance,
            encrypted: false,
            reported: None,
            presented: false,
            presented_hp: false,
            awaiting_virtual: required && !login_granted,
            route: Route::Ready,
            route_deadline: None,
            sleep_deadline: None,
            closed: false,
            requested,
            logical: None,
            picture: None,
            staged: None,
            reported_logical: None,
            pending: None,
            retry: None,
        })
    }

    pub fn encrypted(&mut self) {
        self.encrypted = true;
    }

    /// Initial SetMode. This is independent of the user's intended
    /// control/observe mode, which must also be checked by the caller.
    pub fn needs_observe(&self) -> bool {
        self.closed || self.awaiting_virtual
    }

    /// Only a genuine virtual login may expose standard framebuffer data
    /// for a requested virtual screen, even if HP metadata has arrived.
    pub fn allow_rfb_pixels(&self) -> bool {
        !self.closed
            && (!self.required || (self.encrypted && self.login_granted && !self.awaiting_virtual))
    }

    /// Keyboard, clipboard and file access. Pointer routes additionally
    /// require stable geometry (allow_input).
    pub fn allow_exchange(&self) -> bool {
        !self.closed && !self.awaiting_virtual && (!self.required || self.encrypted)
    }

    pub fn allow_input(&self) -> bool {
        self.allow_exchange() && self.pending.is_none()
    }

    /// The remote-end policy is based on a confirmed virtual login or a
    /// presented virtual frame, even after the sleep timer closes the gate.
    /// This historical fact never authorizes live input or exchange.
    pub(crate) fn confirmed_virtual(&self) -> bool {
        self.required && self.encrypted && (self.login_granted || self.presented)
    }

    pub fn may_keep_awake(&self) -> bool {
        self.required
            && self.encrypted
            && self.presented
            && self.allow_exchange()
            && self.reported != Some(false)
            && (self.login_granted || self.reported == Some(true))
    }

    /// The single 5 s Message 1 grace interval applies only to a live,
    /// encrypted, still-provisioning high-performance virtual route.
    pub fn can_wait_for_virtual(&self) -> bool {
        !self.closed
            && self.required
            && self.high_performance
            && self.encrypted
            && self.reported != Some(false)
            && (self.login_granted || self.awaiting_virtual)
    }

    pub(crate) fn virtual_login_granted(&self) -> bool {
        self.required && self.login_granted
    }

    pub fn can_fallback_to_standard(&self) -> bool {
        !self.closed && self.route_deadline.is_none() && (!self.required || self.login_granted)
    }

    pub fn remote_virtual_end(&self) -> bool {
        self.required && self.encrypted && (self.login_granted || self.presented)
    }

    pub fn reported_virtual(&self) -> Option<bool> {
        self.reported
    }
    /// A missing first report can still be matched to a held candidate.
    /// A contradiction invalidates even an offer that has not answered yet.
    pub(crate) fn accepts_offer(&self) -> bool {
        !self.closed
            && self.route != Route::Invalid
            && (self.login_granted || self.reported != Some(false))
    }

    pub fn requested(&self) -> Option<DisplayRequest> {
        self.requested
    }
    pub fn picture_size(&self) -> Option<Size> {
        self.picture
    }
    pub fn logical_size(&self) -> Option<Size> {
        self.logical
    }
    pub fn resizing(&self) -> bool {
        self.pending.is_some()
    }

    fn hold(&mut self, route: Route, now_ms: u64) -> GateAction {
        self.route_deadline
            .get_or_insert(now_ms.saturating_add(ROUTE_TIMEOUT_MS));
        self.awaiting_virtual = true;
        self.staged = None;
        self.route = route;
        GateAction::Hold
    }

    /// Feed a validated v5 DisplayInfo2 record. The payload size proves
    /// ownership for a delayed first raster. Rectangle dimensions, when
    /// provided, have priority for logical framebuffer layout.
    #[allow(clippy::too_many_arguments)]
    pub fn display_info(
        &mut self,
        version: u16,
        flags: u32,
        width: u16,
        height: u16,
        rect_width: u16,
        rect_height: u16,
        now_ms: u64,
    ) -> GateAction {
        if self.closed {
            return GateAction::None;
        }
        let authenticated =
            self.encrypted && version == 5 && flags & 5 != 0 && width > 0 && height > 0;
        let logical = if rect_width > 0 && rect_height > 0 {
            (rect_width, rect_height)
        } else {
            (width, height)
        };
        if authenticated {
            let was_virtual = self.reported == Some(true);
            self.reported = Some(flags & 1 != 0);
            if self.reported == Some(false)
                && self.required
                && !self.login_granted
                && self.high_performance
                && (was_virtual
                    || self.presented
                    || self.staged.is_some()
                    || !matches!(self.route, Route::Ready))
            {
                if self.route == Route::Invalid {
                    return GateAction::None;
                }
                self.reported_logical = None;
                return self.hold(Route::Invalid, now_ms);
            }
        }
        if logical.0 > 0 && logical.1 > 0 {
            if self.route_deadline.is_some() && self.presented {
                if self.reported == Some(true) {
                    self.reported_logical = Some(logical);
                }
            } else if let Some(pending) = self.pending.as_mut() {
                pending.reported = Some(logical);
            } else {
                self.logical = Some(logical);
            }
        }
        if authenticated && self.reported == Some(true) {
            match self.route {
                Route::Waiting(size) if !self.login_granted && size != (width, height) => {
                    // Two distinct actions: silence the old route first,
                    // then tick() initiates a fresh offer on the next pass.
                    return self.hold(Route::Invalid, now_ms);
                }
                Route::Waiting(size) => return self.prepare(size),
                Route::Invalid => return self.resume(),
                _ => (),
            }
        }
        GateAction::None
    }

    fn resume(&mut self) -> GateAction {
        if self.encrypted && self.reported == Some(true) && self.route == Route::Invalid {
            self.route = Route::Restarting;
            return GateAction::Restart;
        }
        GateAction::None
    }

    /// Call on Activate *before* handing early datagrams to the assembler.
    /// An answer can change geometry before any picture or DisplayInfo2.
    pub fn activated(&mut self, video: Video) {
        if self.closed {
            return;
        }
        self.staged = None;
        if self.route == Route::Restarting {
            self.route = Route::Ready;
        }
        if let Some(pending) = self.pending.as_mut() {
            pending.answered = Some((video.width, video.height));
        }
    }

    /// Use only for the active generation. If metadata arrived late,
    /// display_info itself returns Reveal or Hold for that stored candidate.
    pub fn before_reveal(&mut self, video: Video, now_ms: u64) -> GateAction {
        if self.closed || video.width == 0 || video.height == 0 {
            return GateAction::Reject;
        }
        if matches!(self.route, Route::Invalid | Route::Restarting) {
            return GateAction::None;
        }
        let size = (video.width, video.height);
        if self.required {
            if self.reported == Some(false) && (!self.login_granted || self.presented_hp) {
                return self.hold(Route::Invalid, now_ms);
            }
            if !self.encrypted || (self.awaiting_virtual && self.reported != Some(true)) {
                if matches!(self.route, Route::Waiting(_)) {
                    return GateAction::None;
                }
                return self.hold(Route::Waiting(size), now_ms);
            }
        }
        self.prepare(size)
    }

    fn prepare(&mut self, size: Size) -> GateAction {
        self.route = Route::Ready;
        let mode = self
            .requested
            .and_then(|r| r.mode().ok())
            .filter(|m| m.pixels() == size);
        let logical = mode
            .map(DisplayMode::points)
            .or(self.reported_logical)
            .or_else(|| self.pending.and_then(|p| p.reported));
        if let Some(pending) = self.pending.as_mut() {
            pending.prepared = true;
            pending.unchanged = mode.is_none() && pending.previous_picture == Some(size);
        }
        self.staged = Some(size);
        self.picture = Some(size);
        self.logical = logical.or(self.logical).or(Some(size));
        GateAction::Reveal
    }

    /// A surface/placement acknowledgment is mandatory; a decoder callback
    /// or an offer response is insufficient to unlock input.
    pub fn presented(&mut self) {
        if self.closed
            || self.staged.take().is_none()
            || self.route != Route::Ready
            || self.required
                && (!self.encrypted || self.awaiting_virtual && self.reported != Some(true))
        {
            return;
        }
        self.awaiting_virtual = false;
        self.route_deadline = None;
        self.reported_logical = None;
        self.presented = true;
        self.presented_hp = true;
    }

    /// Standard virtual sessions receive only RFB frames and never reach
    /// the HP visibility callback.
    pub fn rfb_presented(&mut self) {
        if self.required && self.allow_rfb_pixels() {
            self.presented = true;
        }
    }

    /// Caller also checks fixed-window policy and the HP streaming state.
    pub fn begin_resize(
        &mut self,
        request: DisplayRequest,
        buttons_down: bool,
    ) -> Result<bool, Error> {
        if !self.required
            || !self.high_performance
            || !self.presented_hp
            || !self.allow_input()
            || self.route_deadline.is_some()
            || buttons_down
        {
            return Ok(false);
        }
        let mode = request.mode()?;
        self.pending = Some(PendingResize {
            previous: self.requested,
            previous_picture: self.picture,
            mode,
            reported: None,
            answered: None,
            prepared: false,
            unchanged: false,
            retry: self.retry == Some(mode),
        });
        self.retry = None;
        self.requested = Some(request);
        Ok(true)
    }

    pub fn geometry_awaiting_picture(&self) -> bool {
        self.pending.is_some_and(|p| {
            p.prepared
                || p.reported.is_some() && p.reported != self.logical
                || p.answered.is_some()
                    && p.previous_picture.is_some()
                    && p.answered != p.previous_picture
        })
    }

    /// A rejected request with unchanged geometry may be retried once. If
    /// the Mac did move, keep the lock until a replacement becomes visible.
    pub fn resize_done(&mut self, presented: bool) {
        if !presented && self.geometry_awaiting_picture() {
            return;
        }
        let Some(pending) = self.pending.take() else {
            return;
        };
        if (!presented || pending.unchanged) && !pending.retry {
            self.retry = Some(pending.mode);
            self.requested = pending.previous;
        }
    }

    pub fn sleep(&mut self, now_ms: u64) {
        if !self.closed && self.required && self.encrypted && self.presented {
            self.sleep_deadline
                .get_or_insert(now_ms.saturating_add(SLEEP_DEBOUNCE_MS));
        }
    }

    pub fn wake(&mut self) {
        self.sleep_deadline = None;
    }

    pub fn tick(&mut self, now_ms: u64) -> GateAction {
        if self.closed {
            return GateAction::None;
        }
        if self.sleep_deadline.is_some_and(|at| now_ms >= at) {
            self.closed = true;
            return GateAction::RemoteEnded;
        }
        if self.route_deadline.is_some_and(|at| now_ms >= at) {
            self.closed = true;
            return GateAction::Reject;
        }
        self.resume()
    }

    pub fn close(&mut self) {
        self.closed = true;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use GateAction::{Hold, Reject, RemoteEnded, Restart, Reveal};

    const HD: Video = Video {
        ssrc: 1,
        width: 1920,
        height: 1080,
        stripes: 1,
    };
    const UHD: Video = Video {
        width: 3840,
        height: 2160,
        stripes: 4,
        ..HD
    };
    const INITIAL: DisplayRequest = DisplayRequest::new(960, 540, 2);
    const LARGER: DisplayRequest = DisplayRequest::new(1920, 1080, 2);

    fn new_gate() -> VirtualGate {
        let mut gate = VirtualGate::new(true, false, true, Some(INITIAL)).unwrap();
        assert!(gate.needs_observe());
        assert!(!gate.can_wait_for_virtual());
        gate.encrypted();
        assert!(gate.can_wait_for_virtual());
        assert!(!gate.confirmed_virtual());
        gate
    }

    fn ready() -> VirtualGate {
        let mut gate = new_gate();
        gate.display_info(5, 21, 1920, 1080, 0, 0, 0);
        assert!(!gate.allow_exchange());
        assert_eq!(gate.before_reveal(HD, 1), Reveal);
        assert!(!gate.allow_input());
        gate.presented();
        assert!(gate.allow_input());
        assert!(gate.may_keep_awake());
        gate
    }

    #[test]
    fn only_command_two_grants_access_to_standard_virtual_pixels() {
        assert!(VirtualGate::new(true, false, false, None).is_err());
        let shared = VirtualGate::new(false, false, false, None).unwrap();
        assert!(shared.allow_rfb_pixels() && shared.allow_input());
        assert!(!shared.confirmed_virtual());
        let mut granted = VirtualGate::new(true, true, false, None).unwrap();
        assert!(!granted.needs_observe() && !granted.allow_rfb_pixels());
        assert!(!granted.confirmed_virtual());
        granted.encrypted();
        assert!(granted.confirmed_virtual());
        assert!(granted.allow_rfb_pixels() && granted.allow_exchange());
        granted.rfb_presented();
        assert!(granted.may_keep_awake());
        granted.display_info(5, 4, 1920, 1080, 0, 0, 5);
        assert!(granted.allow_input() && !granted.may_keep_awake());
        let hp = ready();
        assert!(!hp.allow_rfb_pixels() && !hp.can_fallback_to_standard());
        assert!(granted.can_fallback_to_standard());
    }

    #[test]
    fn wrong_metadata_cannot_authorize_or_extend_the_deadline() {
        let mut gate = VirtualGate::new(true, false, true, None).unwrap();
        gate.display_info(5, 21, 1920, 1080, 0, 0, 0);
        gate.encrypted();
        assert_eq!(gate.before_reveal(HD, 100), Hold);
        for (version, flags, w, h) in [(4, 21, 1920, 1080), (5, 0, 1920, 1080), (5, 21, 0, 0)] {
            gate.display_info(version, flags, w, h, 0, 0, 4500);
            assert!(!gate.allow_input() && !gate.allow_exchange());
            gate.presented();
            assert!(!gate.remote_virtual_end());
        }
        assert_eq!(gate.tick(7099), GateAction::None);
        assert_eq!(gate.tick(7100), Reject);
        assert_eq!(
            gate.display_info(5, 21, 1920, 1080, 0, 0, 7101),
            GateAction::None
        );
        assert!(!gate.allow_input());
    }

    #[test]
    fn delayed_virtual_proof_needs_compatible_candidate_and_visibility() {
        let mut gate = new_gate();
        assert_eq!(gate.before_reveal(HD, 0), Hold);
        assert_eq!(gate.display_info(5, 21, 1920, 1080, 960, 540, 499), Reveal);
        assert_eq!(gate.logical_size(), Some((960, 540)));
        assert!(!gate.allow_exchange());
        gate.presented();
        assert!(gate.allow_input());
        assert_eq!(gate.tick(7999), GateAction::None);
        let mut gate = new_gate();
        assert_eq!(gate.before_reveal(HD, 0), Hold);
        assert_eq!(gate.display_info(5, 21, 3840, 2160, 0, 0, 5), Hold);
        assert_eq!(gate.tick(6), Restart);
        assert_eq!(gate.tick(7), GateAction::None);
        assert_eq!(gate.before_reveal(HD, 9), GateAction::None);
        gate.presented();
        assert!(!gate.allow_input());
        gate.activated(UHD);
        assert_eq!(gate.before_reveal(UHD, 15), Reveal);
        gate.presented();
        assert!(gate.allow_input());
    }

    #[test]
    fn replace_only_once_after_a_physical_layout_and_keep_input_locked() {
        let mut gate = ready();
        assert_eq!(gate.display_info(5, 4, 2560, 1440, 0, 0, 6), Hold);
        assert!(!gate.allow_exchange() && !gate.may_keep_awake());
        assert!(gate.remote_virtual_end());
        assert_eq!(
            gate.display_info(5, 4, 2560, 1440, 0, 0, 7),
            GateAction::None
        );
        assert_eq!(gate.display_info(5, 21, 1920, 1080, 0, 0, 8), Restart);
        assert_eq!(
            gate.display_info(5, 21, 1920, 1080, 0, 0, 9),
            GateAction::None
        );
        gate.presented();
        assert!(!gate.allow_input());
        gate.activated(HD);
        assert_eq!(gate.before_reveal(HD, 101), Reveal);
        gate.presented();
        assert!(gate.allow_input());
    }

    #[test]
    fn contradictory_metadata_between_commit_and_visible_invalidates_staged_input() {
        let mut gate = new_gate();
        gate.display_info(5, 21, 1920, 1080, 0, 0, 0);
        assert_eq!(gate.before_reveal(HD, 1), Reveal);
        assert_eq!(gate.display_info(5, 4, 1920, 1080, 0, 0, 2), Hold);
        gate.presented();
        assert!(!gate.allow_input());
        assert_eq!(gate.tick(7002), Reject);
    }

    #[test]
    fn debounce_sleep_requires_established_owned_picture() {
        let mut gate = new_gate();
        gate.sleep(1);
        assert_eq!(gate.tick(999), GateAction::None);
        let mut gate = ready();
        gate.sleep(1);
        gate.sleep(400);
        assert_eq!(gate.tick(500), GateAction::None);
        gate.wake();
        assert_eq!(gate.tick(501), GateAction::None);
        gate.sleep(1000);
        gate.sleep(1100);
        assert_eq!(gate.tick(1500), RemoteEnded);
        assert!(gate.confirmed_virtual());
        assert!(!gate.may_keep_awake());
        assert!(!gate.allow_exchange());
        assert_eq!(gate.tick(1501), GateAction::None);
    }

    #[test]
    fn outstanding_resize_preserves_previous_geometry_until_new_raster() {
        for transition in 0..3 {
            let mut gate = ready();
            assert!(!gate.begin_resize(LARGER, true).unwrap());
            assert!(gate.begin_resize(LARGER, false).unwrap());
            assert!(!gate.begin_resize(INITIAL, false).unwrap());
            assert!(!gate.allow_input() && gate.allow_exchange());
            match transition {
                0 => {
                    gate.display_info(5, 21, 3840, 2160, 0, 0, 5);
                    assert_eq!(gate.logical_size(), Some((960, 540)));
                }
                1 => gate.activated(UHD),
                _ => assert_eq!(gate.before_reveal(UHD, 6), Reveal),
            }
            assert!(gate.geometry_awaiting_picture());
            gate.resize_done(false);
            assert!(!gate.allow_input());
            gate.activated(UHD);
            assert_eq!(gate.before_reveal(UHD, 7), Reveal);
            assert_eq!(gate.logical_size(), Some((1920, 1080)));
            assert_eq!(gate.picture_size(), Some((3840, 2160)));
            assert!(!gate.allow_input());
            gate.presented();
            gate.resize_done(true);
            assert!(gate.allow_input());
        }
    }

    #[test]
    fn rejected_or_unchanged_resize_allows_one_retry_per_mode() {
        for visible in [false, true] {
            let mut gate = ready();
            for attempt in [0, 1] {
                assert!(gate.begin_resize(LARGER, false).unwrap());
                if visible {
                    gate.activated(HD);
                    assert_eq!(gate.before_reveal(HD, 7), Reveal);
                    gate.presented();
                }
                gate.resize_done(visible);
                assert_eq!(
                    gate.requested(),
                    Some(if attempt == 0 { INITIAL } else { LARGER })
                );
                assert!(gate.allow_input());
            }
        }
    }
}
