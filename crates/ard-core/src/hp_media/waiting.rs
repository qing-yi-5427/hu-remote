// SPDX-License-Identifier: MPL-2.0
// Desktop pressure policy ported from vendor/viewer/ard/hp/video-sink.js.
// See vendor/viewer/LICENSE.

//! The Windows driver retains compressed pictures outside CaptureQueue until
//! the decoder actually accepts them. Inspect that FIFO without cloning an
//! access unit, enqueueing speculative metadata, or altering the decode count.

use super::*;

impl<T> CaptureQueue<T> {
    /// Under pressure, allow a complete, contiguous future capture to replace
    /// older display work. `accept` receives only the contiguous, not-yet-sent
    /// DONs to omit. It must synchronously mark the whole range or decline.
    /// Always submit every AU, then call retire only after its actual decode.
    #[must_use]
    pub fn catch_up_waiting<'a>(
        &mut self,
        waiting: impl ExactSizeIterator<Item = &'a VideoPicture>,
        queued_at: Instant,
        now: Instant,
        accept: impl FnOnce(std::ops::Range<u64>) -> bool,
    ) -> bool {
        let count = waiting.len();
        if count < DESKTOP_PRESSURE
            || count > MAX_DECODE - self.pending.len()
            || self.held
            || self.catching_up()
            || !self.timing.visible
            || self.established != self.full
            || !self.acks.is_empty()
            || queued_at > now
            || (count < FORCE_PRESSURE && (now - queued_at).as_millis() < DESKTOP_AGE_MS)
        {
            return false;
        }

        let (Some(mut source), Some(last)) = (self.latest, self.last_don) else {
            return false;
        };
        let mut previous = last;
        let mut mask = 0;
        let mut keep = None;
        for picture in waiting {
            if picture.generation != self.config.generation
                || picture.codec != self.config.codec
                || picture.stripe >= self.config.answer.video.stripes
                || previous.checked_add(1) != Some(picture.don)
            {
                return false;
            }
            let next = extend(source, picture.frame);
            if next != source {
                // A skipped capture ID can be legitimate on a sparse desktop.
                // Stay on the normal path when ordering is ambiguous.
                if source.checked_add(1) != Some(next) {
                    return false;
                }
                source = next;
                keep = Some(picture.don);
                mask = 0;
            }
            if mask & (1 << picture.stripe) != 0 {
                return false;
            }
            mask |= 1 << picture.stripe;
            previous = picture.don;
        }
        let Some(keep) = keep else { return false };
        if keep.saturating_sub(last) <= 1
            || mask != self.full
            || self
                .timing
                .gate
                .as_ref()
                .is_none_or(|g| g.blocks(source as u16, false))
            || !accept(last + 1..keep)
        {
            return false;
        }
        self.begin_catch_up(source, now);
        true
    }
}
