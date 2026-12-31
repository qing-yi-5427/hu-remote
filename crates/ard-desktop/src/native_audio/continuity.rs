//! Background-only, bounded notes on a long QA run. Preserve the complete
//! prefix separately for exact playout replay. A short window around a later
//! discontinuity records the receiver and device timing, never media bytes.

use super::{HEADER, Row, WaitStats, write_row};
use std::{
    collections::VecDeque,
    fs::OpenOptions,
    io::{BufWriter, Result, Write},
    path::Path,
};

const HISTORY: usize = 128;
const AFTER: u64 = 128;
const WINDOWS: u64 = 32;

const UNDERRUN: u8 = 1;
const EXPIRED: u8 = 2;
const DRY: u8 = 4;
const LATE: u8 = 8;

#[derive(Default)]
pub(super) struct Journal {
    sequence: u64,
    last_us: u64,
    revision: u64,
    last_packet: Option<i64>,
    last_tick: Option<u64>,
    audio: u64,
    lost: u64,
    reordered: u64,
    gap_us: u64,
    dispatch_us: u64,
    events: u64,
    clock_step_us: u64,
    empty: bool,
    zero_padding: u64,
    wait: WaitStats,
    starts: u64,
    playing: bool,
    underflows: u64,
    rendered: u64,
    played: u64,
    interrupted: u64,
    triggers: u64,
    omitted: u64,
    windows: u64,
    through: u64,
    saved: u64,
    history: VecDeque<(u64, Row)>,
    clocks: super::trend::Clocks,
    water: super::water::Monitor,
}

impl Journal {
    pub(super) fn header(out: &mut impl Write) -> Result<()> {
        writeln!(out, "window,sequence,reason,{HEADER}")
    }

    fn measure(&mut self, r: &Row) -> u8 {
        self.sequence += 1;
        self.last_us = self.last_us.max(r.at);
        if self.revision != r.revision {
            self.revision = r.revision;
            self.last_packet = None;
            self.last_tick = None;
            self.empty = false;
            self.playing = false;
        }
        if r.kind == 'A' {
            self.audio += 1;
            self.lost += u64::from(r.lost);
            self.dispatch_us = self
                .dispatch_us
                .max((r.at as i64 - r.reference).max(0) as u64);
            if let Some(last) = self.last_packet.replace(r.reference) {
                if r.reference >= last {
                    self.gap_us = self.gap_us.max((r.reference - last) as u64);
                } else {
                    self.reordered += 1;
                }
            }
            return 0;
        }
        if r.kind == 'V' {
            return 0;
        }
        if r.startup.is_some() {
            self.starts += 1;
            self.last_tick = None;
            self.empty = false;
            self.playing = false;
        }
        if r.kind == 'R' {
            self.events += 1;
            if let Some(last) = self.last_tick.replace(r.clock) {
                self.clock_step_us = self.clock_step_us.max(r.clock.saturating_sub(last));
            }
        }

        let mut reason = 0;
        if r.underflows > self.underflows {
            reason |= UNDERRUN;
        }
        self.underflows = r.underflows;
        if r.wait.expired > self.wait.expired {
            reason |= EXPIRED;
        }
        if r.wait.over_budget > self.wait.over_budget {
            reason |= LATE;
        }
        self.wait = r.wait;
        let dry = r.buffer != 0 && r.padding == 0;
        self.zero_padding += u64::from(dry);
        if dry && !self.empty {
            reason |= DRY;
        }
        self.empty = dry;

        let written = r.rendered.saturating_sub(self.rendered);
        let played = r.played.saturating_sub(self.played);
        if self.playing {
            self.interrupted += written.saturating_sub(played);
        }
        self.playing |= played > 0;
        self.rendered = r.rendered;
        self.played = r.played;
        reason
    }

    pub(super) fn observe(&mut self, r: Row, out: &mut impl Write) -> Result<()> {
        self.water.observe(&r, self.played, self.rendered);
        let reason = self.measure(&r);
        self.clocks.observe(&r);
        if reason != 0 {
            self.triggers += 1;
            if self.sequence > self.through {
                if self.windows < WINDOWS {
                    self.windows += 1;
                    self.through = self.sequence + AFTER;
                    for (seq, previous) in self.history.drain(..) {
                        write!(out, "{},{seq},0,", self.windows)?;
                        write_row(out, &previous)?;
                        self.saved += 1;
                    }
                } else {
                    self.omitted += 1;
                }
            }
        }
        if self.sequence <= self.through {
            write!(out, "{},{},{reason},", self.windows, self.sequence)?;
            write_row(out, &r)?;
            self.saved += 1;
        } else if self.windows < WINDOWS {
            if self.history.len() == HISTORY {
                self.history.pop_front();
            }
            self.history.push_back((self.sequence, r));
        }
        Ok(())
    }

    pub(super) fn finish(
        &self,
        path: &Path,
        complete: bool,
        terminal: Option<&super::Snapshot>,
    ) -> Result<()> {
        // A worker error or an early writer exit must never look like a
        // complete pre-terminal log. The final cut is not another event.
        let complete = complete && terminal.is_some();
        let mut file = BufWriter::new(OpenOptions::new().write(true).create_new(true).open(path)?);
        let wait = self.wait;
        let clocks = self.clocks.summary(
            complete
                && self.starts == 1
                && self.lost == 0
                && self.interrupted == 0
                && self.underflows == 0
                && self.zero_padding == 0,
        );
        let mut data = serde_json::json!({
            "schema": 1,
            "complete": complete,
            "rows": self.sequence,
            "prefix_rows": self.sequence.min(super::CAPACITY as u64),
            "duration_us": self.last_us,
            "clocks": clocks,
            "authorized_audio": self.audio,
            "lost": self.lost,
            "arrival_reversals": self.reordered,
            "max_gap_us": self.gap_us,
            "max_dispatch_us": self.dispatch_us,
            "starts": self.starts,
            "device_events": self.events,
            "max_clock_step_us": self.clock_step_us,
            "zero_padding_events": self.zero_padding,
            "underflows": self.underflows,
            "rendered": self.rendered,
            "played": self.played,
            "interrupted_samples_after_start": self.interrupted,
            "waits": wait.attempts,
            "rescued": wait.rescued,
            "expired": wait.expired,
            "empty": wait.empty,
            "over_budget": wait.over_budget,
            "max_wait_us": wait.max_wait_us,
            "triggers": self.triggers,
            "omitted_triggers": self.omitted,
            "windows": self.windows,
            "incident_rows": self.saved,
        });
        data["terminal"] = serde_json::to_value(terminal)?;
        if let Some(water) = self.water.summary() {
            data["water"] = water;
        }
        serde_json::to_writer(&mut file, &data)?;
        file.flush()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn event(n: u64, played: u64) -> Row {
        Row {
            kind: 'R',
            at: n * 10_000,
            revision: 1,
            clock: n * 10_000,
            rendered: n * 480,
            played,
            padding: 576,
            buffer: 1056,
            ..Default::default()
        }
    }

    #[test]
    fn catches_an_underrun_after_the_replay_prefix_once() {
        let mut log = Journal::default();
        let mut out = Vec::new();
        let end = super::super::CAPACITY as u64 + 500;
        let trigger = end - 250;
        for n in 1..=end {
            let mut row = event(n, (n - u64::from(n >= trigger)) * 480);
            if n >= trigger {
                row.underflows = 1;
                row.wait.expired = 1;
            }
            if n == trigger {
                row.padding = 0;
            }
            log.observe(row, &mut out).unwrap();
        }
        let text = String::from_utf8(out).unwrap();
        assert_eq!(text.lines().count(), HISTORY + 1 + AFTER as usize);
        assert!(
            text.lines()
                .nth(HISTORY)
                .unwrap()
                .starts_with(&format!("1,{trigger},7,R,"))
        );
        assert_eq!((log.windows, log.triggers, log.omitted), (1, 1, 0));
        assert_eq!(log.interrupted, 480);
        assert_eq!(log.zero_padding, 1);
        assert_eq!(log.clock_step_us, 10_000);
    }

    #[test]
    fn persistent_events_never_extend_a_window_or_grow_disk_usage() {
        let mut log = Journal::default();
        let mut out = std::io::sink();
        for n in 1..=100_000 {
            let mut row = event(n, n * 480);
            row.wait.over_budget = n;
            log.observe(row, &mut out).unwrap();
        }
        assert_eq!(log.windows, WINDOWS);
        assert_eq!(log.saved, WINDOWS * (1 + AFTER));
        assert_eq!(log.omitted + log.saved, 100_000);
        assert_eq!(log.wait.over_budget, 100_000);
        assert_eq!(log.interrupted, 0);
    }

    #[test]
    fn generation_change_excludes_device_prefill_and_old_packet_gaps() {
        let mut log = Journal::default();
        let mut out = Vec::new();
        for n in 1..=4 {
            let rev = 1 + u64::from(n > 2);
            log.observe(
                Row {
                    kind: 'A',
                    at: 100_000 * rev + n * 10_000,
                    reference: (100_000 * rev + n * 10_000 - 300) as i64,
                    revision: rev,
                    ..Default::default()
                },
                &mut out,
            )
            .unwrap();
            let mut r = event(n, (n / 2) * 480);
            r.revision = rev;
            log.observe(r, &mut out).unwrap();
        }
        assert_eq!((log.gap_us, log.dispatch_us), (10_000, 300));
        assert_eq!(log.interrupted, 0);
        assert_eq!(log.audio, 4);
        assert!(out.is_empty());
    }
}
