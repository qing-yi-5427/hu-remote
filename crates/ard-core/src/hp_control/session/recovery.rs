// SPDX-License-Identifier: MPL-2.0
// Ported from vendor/viewer/ard. See vendor/viewer/LICENSE.

//! Timeouts and bounded recovery. A resize keeps old media alive until a
//! complete replacement appears. A recovery retires old feedback at once.
use super::*;

impl HpSession {
    pub(super) fn note_picture(&mut self) {
        self.last_media = self.now;
        self.last_picture = self.now;
        self.refresh_requested = false;
    }

    pub(super) fn reset_watchdogs(&mut self) {
        self.note_picture();
        self.output = None;
        self.overload_at = None;
    }

    pub(super) fn resume(&mut self) {
        self.reset_watchdogs();
        if let Some((since, _)) = self.picture_wait.as_mut() {
            *since = self.now;
        }
        if let Some(since) = self.idr_at.as_mut() {
            *since = self.now;
        }
        if let Some(pending) = self.pending.as_mut()
            && !pending.stream.initial
        {
            pending.sent_at = self.now;
        }
        if let Some(reason) = self.deferred_answer.take() {
            self.reject(reason);
        } else if let Some(reason) = self.deferred_fault.take() {
            self.fault(reason);
        }
    }

    pub(super) fn tick(&mut self) {
        if self
            .media_connect_at
            .is_some_and(|at| self.now - at >= MEDIA_CONNECT_MS)
        {
            self.fail(Failure::MediaConnect);
            return;
        }
        if self.state == State::Idle {
            if let Some(at) = self.message_at {
                if !self.encrypted && self.now - at >= ENCRYPTION_MS {
                    self.fail(Failure::NoEncryption);
                } else if !self.display_ready
                    && self.now - at >= super::super::route::ROUTE_TIMEOUT_MS
                {
                    self.fail(Failure::NoVirtualDisplay);
                }
            } else if self.now - self.started >= MESSAGE1_MS {
                if !self.stats.message1_grace {
                    if !(self.media_ready && self.encrypted && self.can_wait) {
                        self.fail(Failure::NoMessage1);
                        return;
                    }
                    self.stats.message1_grace = true;
                }
                if self.now - self.started >= 2 * MESSAGE1_MS {
                    self.fail(Failure::NoMessage1);
                }
            }
            return;
        }
        if let Some(offer) = &self.pending {
            if self.now - offer.sent_at >= ANSWER_MS && (self.visible || offer.stream.initial) {
                let reason = if self.state == State::Streaming {
                    Failure::MediaStopped
                } else {
                    Failure::NoAnswer
                };
                self.reject(reason);
            }
            return;
        }
        if !self.visible || self.held {
            return;
        }
        if let Some((since, duration)) = self.picture_wait
            && self.now - since >= duration
        {
            self.fault(if self.state == State::Waiting {
                Failure::NoPicture
            } else {
                Failure::Stalled
            });
            return;
        }
        if self
            .idr_at
            .is_some_and(|at| self.now - at >= AVC_IDR_GRACE_MS)
        {
            self.idr_at = None;
            self.fault(if self.primed {
                Failure::Decoder
            } else {
                Failure::NoPicture
            });
            return;
        }
        if self.reoffering() || self.state != State::Streaming {
            return;
        }
        if self
            .output
            .is_some_and(|(since, _, _)| self.now - since >= STALL_MS)
        {
            self.actions.push(Action::HoldPicture);
            self.fault(Failure::Decoder);
        } else if self
            .overload_at
            .is_some_and(|since| self.now - since >= 2000)
        {
            self.fault(Failure::Overloaded);
        } else if self.now - self.last_media > STALL_MS {
            self.fault(Failure::MediaStopped);
        } else if self.now - self.last_picture > STALL_MS {
            self.fault(Failure::Stalled);
        } else if self.now - self.last_picture >= REFRESH_AFTER_MS
            && self.output.is_none()
            && self.overload_at.is_none()
            // A once-per-second packet sample can trail the last picture.
            && self.last_media.saturating_sub(self.last_picture) > 1000
            && let Some(stream) = self.active
        {
            self.refresh(stream.generation);
        }
    }

    pub(super) fn refresh(&mut self, generation: u64) {
        // A click and the idle watchdog can coincide. Ask once until a
        // picture arrives, without moving deadlines or arming AVC startup.
        if self.state == State::Streaming
            && self.visible
            && self.media_ready
            && !self.held
            && !self.reoffering()
            && !self.geometry_pending
            && !self.refresh_requested
            && self.config.feedback.full_intra
        {
            self.refresh_requested = true;
            self.actions.push(Action::RequestIntra { generation });
        }
    }

    pub(super) fn load(
        &mut self,
        pictures: usize,
        packets: usize,
        commits: u64,
        decoder: u64,
        switch_pending: bool,
    ) {
        if self.reoffering() || !self.visible || self.held {
            return;
        }
        if self.state == State::Streaming && (pictures > 0 || switch_pending) {
            if !self
                .output
                .is_some_and(|(_, count, id)| count == commits && id == decoder)
            {
                self.output = Some((self.now, commits, decoder));
            }
        } else {
            self.output = None;
        }
        if pictures > 120 || packets > 2000 {
            self.overload_at.get_or_insert(self.now);
        } else {
            self.overload_at = None;
        }
    }

    pub(super) fn intra(&mut self, generation: u64) {
        if self.state != State::Waiting
            || self.reoffering()
            || self.stats.startup_retry
            || self.stats.avc_refresh
            || !self.config.feedback.full_intra
            || !self.visible
            || !self.media_ready
            || self.held
            || self.config.codec != VideoCodec::H264
        {
            return;
        }
        self.idr_at = Some(self.now);
        self.stats.avc_refresh = true;
        self.actions.push(Action::RequestIntra { generation });
    }

    fn can_retry_stripes(&self) -> bool {
        self.config.allow_stripe_fallback
            && self.config.codec == VideoCodec::H264
            && !self.stats.startup_retry
    }

    fn switch_codec(&mut self, reason: Failure) -> bool {
        if !self.config.auto_hevc_fallback {
            return false;
        }
        self.config.auto_hevc_fallback = false;
        self.config.codec = VideoCodec::H264;
        self.config.requested_stripes = 1;
        self.config.allow_stripe_fallback = true;
        self.alternate_presenter = false;
        self.stats.codec_fallback = Some(reason);
        true
    }

    fn retry_stripes(&mut self) {
        self.config.requested_stripes = if self.config.requested_stripes == 1 {
            4
        } else {
            1
        };
        self.stats.startup_retry = true;
    }

    fn retry_presentation(&mut self, reason: Failure) -> bool {
        if reason != Failure::Presentation
            || self.stats.presentation_fallback
            || !self.config.allow_alternate_presenter
        {
            return false;
        }
        self.stats.presentation_fallback = true;
        self.alternate_presenter = true;
        self.presenter_pending = true;
        true
    }

    pub(super) fn reject(&mut self, reason: Failure) {
        if !self.visible
            && (self.reoffering()
                || self.config.allow_stripe_fallback
                || self.config.auto_hevc_fallback)
        {
            self.deferred_answer.get_or_insert(reason);
            return;
        }
        self.abandon();
        if self.state == State::Offering && self.restart_pending {
            self.maybe_restart();
            return;
        }
        if self.state == State::Offering {
            if !self.switch_codec(reason) {
                if !self.can_retry_stripes() {
                    self.fail(reason);
                    return;
                }
                self.retry_stripes();
            }
            self.offer();
            return;
        }
        let kind = self.change;
        let presenter = std::mem::take(&mut self.presenter_pending);
        self.end_change(false);
        if self.restart_pending {
            self.maybe_restart();
            return;
        }
        if self.held {
            return;
        }
        if kind == Some(Change::Resize) {
            if self.geometry_pending {
                self.fault(Failure::Stalled);
            } else {
                self.reset_watchdogs();
            }
        } else if self.state == State::Waiting
            && (presenter && (self.config.auto_hevc_fallback || self.can_retry_stripes())
                || self.stats.avc_restart && self.can_retry_stripes())
        {
            self.fault(Failure::NoPicture);
        } else if self.state == State::Streaming && presenter && self.config.auto_hevc_fallback {
            self.fault(Failure::Decoder);
        } else {
            self.fail(reason);
        }
    }

    /// A confirmed startup gap may justify restarting the same stream even
    /// if the requested codec and layout are fixed. Unrelated, malformed
    /// and audio packets cannot earn that retry.
    fn retry_startup(&mut self, reason: Failure) -> bool {
        if !self.retry_presentation(reason) {
            if self.stats.startup_retry {
                return false;
            }
            if self.config.auto_hevc_fallback {
                self.switch_codec(Failure::NoPicture);
            } else if self.can_retry_stripes() {
                if !self.stats.avc_restart
                    && self.primed
                    && reason == Failure::Decoder
                    && self.config.requested_stripes == 4
                    && self.video().is_some_and(|v| v.stripes == 4)
                {
                    self.stats.avc_restart = true;
                } else {
                    self.retry_stripes();
                }
            } else if self.valid_video
                && matches!(
                    reason,
                    Failure::NoPicture | Failure::Stalled | Failure::AssemblyGap
                )
            {
                self.stats.startup_retry = true;
            } else {
                return false;
            }
        }
        self.actions.push(Action::HoldPicture);
        self.change_stream(Change::Startup);
        true
    }

    fn recovery_count(&mut self) -> usize {
        while self
            .recoveries
            .front()
            .is_some_and(|t| self.now - t >= RECOVERY_WINDOW_MS)
        {
            self.recoveries.pop_front();
        }
        self.recoveries.len()
    }

    fn count_recovery(&mut self, trigger: Failure) {
        self.stats.last_recovery = Some(trigger);
        self.recoveries.push_back(self.now);
        self.stats.recoveries += 1;
    }

    pub(super) fn fault(&mut self, mut reason: Failure) {
        if self.pending.is_some() || !self.media_ready || self.held {
            return;
        }
        if !self.visible {
            self.deferred_fault.get_or_insert(reason);
            return;
        }
        let trigger = reason;
        let replacement = self.reoffering();
        if replacement {
            // The new answer is committed but the first surface is still
            // pending. Keep the old image and re-enter bounded recovery.
            self.picture_wait = None;
            self.end_change(false);
            if self.state == State::Waiting && reason != Failure::Presentation {
                reason = Failure::NoPicture;
            } else if matches!(reason, Failure::AssemblyGap | Failure::GpuPressure) {
                reason = Failure::Stalled;
            }
        }
        if self.state == State::Waiting {
            if !self.retry_startup(reason) {
                self.fail(reason);
            }
            return;
        }
        if self.state != State::Streaming {
            return;
        }
        let gpu_pressure = reason == Failure::GpuPressure;
        let assembly_gap = reason == Failure::AssemblyGap;
        if gpu_pressure || assembly_gap {
            reason = Failure::Stalled;
        }
        if reason == Failure::UnsupportedVideo && self.config.auto_hevc_fallback {
            reason = Failure::Decoder;
        }
        let attempts = self.recovery_count();
        if attempts >= RECOVERY_MAX
            || !matches!(
                reason,
                Failure::Stalled
                    | Failure::MediaStopped
                    | Failure::Overloaded
                    | Failure::Decoder
                    | Failure::Presentation
            )
        {
            self.fail(reason);
            return;
        }
        let preserve = gpu_pressure || (assembly_gap && attempts < RECOVERY_MAX - 1);
        let repeated_stall = reason == Failure::Stalled && attempts > 0 && !preserve;
        let alternate = self.retry_presentation(reason);
        let switch = !alternate
            && (repeated_stall
                || matches!(
                    reason,
                    Failure::Decoder | Failure::Presentation | Failure::Overloaded
                ))
            && self.switch_codec(trigger);
        // A full input queue also breaks the prediction chain. Keep the
        // acknowledged still, but revoke its typing target before reoffering.
        if switch || assembly_gap || gpu_pressure {
            self.actions.push(Action::HoldPicture);
        }
        self.count_recovery(trigger);
        self.change_stream(Change::Recovery);
    }

    pub(super) fn media_closed(&mut self, recoverable: bool) {
        // Only the native owner of the authenticated RFB peer can request a
        // socket restart. Never fall back to a different transport or keys.
        if !recoverable
            || self.state != State::Streaming
            || self.reoffering()
            || self.held
            || !self.visible
            || self.recovery_count() >= RECOVERY_MAX
            || self
                .last_reopen
                .is_some_and(|at| self.now - at < RECOVERY_WINDOW_MS)
        {
            self.fail(if self.state == State::Idle && self.message_at.is_none() {
                Failure::MediaConnect
            } else {
                Failure::MediaClosed
            });
            return;
        }
        self.count_recovery(Failure::MediaClosed);
        self.stats.media_restarts += 1;
        self.last_reopen = Some(self.now);
        self.media_ready = false;
        self.media_connect_at = Some(self.now);
        self.change = Some(Change::Transport);
        self.actions.push(Action::HoldPicture);
        self.actions.push(Action::Resize {
            active: true,
            presented: false,
        });
        self.actions.push(Action::ReopenMedia);
    }
}
