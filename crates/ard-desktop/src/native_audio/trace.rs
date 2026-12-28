//! Opt-in timing-only CSV. A separate QA writer receives bounded batches
//! from the audio worker without blocking it. No audio, video,
//! peer identity, absolute NTP, sequence number or RTP timestamp is retained.

#[path = "continuity.rs"]
mod continuity;
#[path = "trend.rs"]
mod trend;
#[path = "water.rs"]
mod water;

use super::{
    AudioDiagnostics, AudioFrame, Playback,
    deferral::WaitStats,
    device::Wake,
    terminal::{Admission, Snapshot, Worker},
};
use ard_core::hp_media::{ControlTiming, MediaStamp};
use std::{
    fs::{File, OpenOptions},
    io::{BufWriter, Write},
    path::{Path, PathBuf},
    sync::{
        Arc, OnceLock,
        atomic::{AtomicBool, Ordering},
        mpsc::{SyncSender, sync_channel},
    },
    thread::{self, JoinHandle},
    time::Instant,
};

const CAPACITY: usize = 16_384;
const BATCH: usize = 32;

#[derive(Clone, Copy, Default)]
struct Row {
    kind: char,
    at: u64,
    reference: i64,
    revision: u64,
    packets: u64,
    max_gap: u32,
    variation: u32,
    lost: u32,
    correlated: bool,
    queued: usize,
    reserve: usize,
    underflows: u64,
    played: u64,
    rendered: u64,
    padding: u32,
    buffer: u32,
    position: u64,
    clock: u64,
    skew: Option<i64>,
    wait: WaitStats,
    startup: Option<super::preparation::Startup>,
    drift: Option<water::Sample>,
}

pub(super) struct Trace {
    tx: Option<SyncSender<Vec<Row>>>,
    writer: Option<JoinHandle<()>>,
    complete: Arc<AtomicBool>,
    rows: Vec<Row>,
    origin: Instant,
    worker: Worker,
    terminal: Arc<OnceLock<Snapshot>>,
    observed_starts: u64,
}

impl Trace {
    pub fn open(control: Option<ControlTiming>) -> Option<Self> {
        if std::env::var("HU_QA_AUDIO_TIMING").as_deref() != Ok("1") {
            return None;
        }
        let root = PathBuf::from(std::env::var_os("HU_QA_NATIVE_OUTPUT")?);
        let (number, output) = (0..8).find_map(|n| {
            if ["control", "incidents"]
                .iter()
                .any(|name| root.join(format!("{name}-{n}.csv")).exists())
                || root.join(format!("continuity-{n}.json")).exists()
            {
                return None;
            }
            OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(root.join(format!("audio-{n}.csv")))
                .ok()
                .map(|file| (n, file))
        })?;
        let (tx, rx) = sync_channel::<Vec<Row>>(16);
        let complete = Arc::new(AtomicBool::new(true));
        let intact = complete.clone();
        let terminal = Arc::new(OnceLock::new());
        let cut = terminal.clone();
        let writer = thread::Builder::new()
            .name("hu-audio-qa".to_owned())
            .spawn(move || {
                if write_rows(output, rx, &root, number, &intact, &cut).is_err() {
                    eprintln!("Audio timing log could not be saved");
                }
                if let Some(timing) = control
                    && write_control(root.join(format!("control-{number}.csv")), timing).is_err()
                {
                    eprintln!("Audio control timing log could not be saved");
                }
            })
            .ok()?;
        Some(Self {
            tx: Some(tx),
            writer: Some(writer),
            complete,
            rows: Vec::with_capacity(BATCH),
            origin: Instant::now(),
            worker: Worker::default(),
            terminal,
            observed_starts: 0,
        })
    }

    pub(super) fn recording(&self) -> bool {
        self.tx.is_some() && self.complete.load(Ordering::Acquire)
    }

    fn row(&self, kind: char, at: Instant, reference: Instant, stats: &AudioDiagnostics) -> Row {
        let origin = self.origin;
        Row {
            kind,
            at: at.saturating_duration_since(origin).as_micros() as u64,
            reference: reference.saturating_duration_since(origin).as_micros() as i64
                - origin.saturating_duration_since(reference).as_micros() as i64,
            revision: self.worker.revision,
            packets: 0,
            max_gap: 0,
            variation: 0,
            lost: 0,
            correlated: false,
            queued: stats.queued_samples,
            reserve: stats.reserve_samples,
            underflows: stats.underflows,
            played: stats.played_samples,
            rendered: stats.rendered_samples,
            padding: stats.device_padding_samples,
            buffer: stats.device_buffer_samples,
            position: stats.device_position_samples,
            clock: stats.device_elapsed_us,
            skew: stats.av_skew_us,
            wait: stats.wait,
            startup: None,
            drift: stats.drift.map(|d| water::Sample::new(d, stats)),
        }
    }

    pub fn packet(&mut self, frame: &AudioFrame, playback: &Playback) {
        if self.tx.is_none() {
            return;
        }
        self.worker.dispatched += 1;
        let at = Instant::now();
        let mut stats = playback.stats;
        playback.pcm.stats(at, &mut stats);
        let mut r = self.row('A', at, frame.first_at, &stats);
        r.packets = frame.arrivals.received;
        r.max_gap = frame.arrivals.max_gap_us;
        r.variation = frame.arrivals.variation_us;
        r.lost = frame.lost;
        r.correlated = frame.stamp.sender_ntp.is_some();
        self.push(r);
    }

    pub fn shown(&mut self, stamp: MediaStamp, at: Instant, playback: &Playback) {
        if self.tx.is_none() {
            return;
        }
        // The cached diagnostics belong to the preceding worker turn.
        // Snapshot only after associating this actual video observation.
        let mut stats = playback.stats;
        playback.pcm.stats(at, &mut stats);
        let mut r = self.row('V', at, stamp.media_at, &stats);
        r.correlated = stamp.sender_ntp.is_some();
        self.push(r);
    }

    pub fn reset(&mut self, revision: u64, generation: Option<u64>) {
        self.worker.revision = revision;
        self.worker.generation = generation;
    }

    pub fn abandon(&mut self, count: usize, closing: bool) {
        self.worker.abandon(count, closing);
    }

    pub fn finish(&mut self, cut: Admission, playback: &Playback) {
        let snapshot = self.worker.finish(cut, &playback.pcm, &playback.stats);
        if self.terminal.set(snapshot).is_err() {
            self.complete.store(false, Ordering::Release);
        }
    }

    pub fn render(&mut self, wake: Wake, at: Instant, stats: &AudioDiagnostics) {
        if self.tx.is_none() {
            return;
        }
        let kind = match wake {
            Wake::Control => 'D',
            Wake::Deadline | Wake::Timeout => 'T',
            Wake::Render => 'R',
        };
        let mut row = self.row(kind, at, at, stats);
        if stats.device_starts != self.observed_starts {
            row.startup = Some(stats.startup);
            self.observed_starts = stats.device_starts;
        }
        self.push(row);
    }

    fn push(&mut self, r: Row) {
        self.rows.push(r);
        if self.rows.len() == BATCH {
            let batch = std::mem::replace(&mut self.rows, Vec::with_capacity(BATCH));
            if self.tx.as_ref().unwrap().try_send(batch).is_err() {
                // Preserve a complete prefix if the diagnostic disk is slow.
                self.complete.store(false, Ordering::Release);
                self.tx = None;
            }
        }
    }
}

fn write_control(path: PathBuf, timing: ControlTiming) -> std::io::Result<()> {
    let mut file = BufWriter::new(OpenOptions::new().write(true).create_new(true).open(path)?);
    writeln!(file, "estimate_us,minimum_us")?;
    for point in timing.samples() {
        writeln!(file, "{},{}", point.estimate_us, point.minimum_us)?;
    }
    file.flush()
}

const HEADER: &str = "kind,at_us,reference_us,revision,packets,max_gap_us,variation_us,lost,sr,queued,reserve,underflows,played,rendered,padding,buffer,position,clock_us,skew_us,waits,rescued,expired,empty,over_budget,max_wait_us,prepare_us,decoder_us,activate_us,initialize_us,start_us,mmcss";

fn write_row(file: &mut impl Write, r: &Row) -> std::io::Result<()> {
    write!(
        file,
        "{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},",
        r.kind,
        r.at,
        r.reference,
        r.revision,
        r.packets,
        r.max_gap,
        r.variation,
        r.lost,
        u8::from(r.correlated),
        r.queued,
        r.reserve,
        r.underflows,
        r.played,
        r.rendered,
        r.padding,
        r.buffer,
        r.position,
        r.clock
    )?;
    if let Some(skew) = r.skew {
        write!(file, "{skew}")?;
    }
    let w = r.wait;
    write!(
        file,
        ",{},{},{},{},{},{}",
        w.attempts, w.rescued, w.expired, w.empty, w.over_budget, w.max_wait_us
    )?;
    if let Some(s) = r.startup {
        writeln!(
            file,
            ",{},{},{},{},{},{}",
            s.prepare_us,
            s.decoder_us,
            s.activate_us,
            s.initialize_us,
            s.start_us,
            u8::from(s.mmcss)
        )?;
    } else {
        writeln!(file, ",,,,,,")?;
    }
    Ok(())
}

fn write_rows(
    output: File,
    batches: impl IntoIterator<Item = Vec<Row>>,
    root: &Path,
    number: u32,
    complete: &AtomicBool,
    terminal: &OnceLock<Snapshot>,
) -> std::io::Result<()> {
    let mut file = BufWriter::new(output);
    writeln!(file, "{HEADER}")?;
    let mut incidents = BufWriter::new(
        OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(root.join(format!("incidents-{number}.csv")))?,
    );
    let mut journal = continuity::Journal::default();
    continuity::Journal::header(&mut incidents)?;
    let mut prefix = 0;
    for rows in batches {
        for row in rows {
            if prefix < CAPACITY {
                write_row(&mut file, &row)?;
                prefix += 1;
            }
            journal.observe(row, &mut incidents)?;
        }
        file.flush()?;
        incidents.flush()?;
    }
    file.flush()?;
    incidents.flush()?;
    journal.finish(
        &root.join(format!("continuity-{number}.json")),
        complete.load(Ordering::Acquire),
        terminal.get(),
    )
}

impl Drop for Trace {
    fn drop(&mut self) {
        if let Some(tx) = self.tx.take()
            && !self.rows.is_empty()
            && tx.try_send(std::mem::take(&mut self.rows)).is_err()
        {
            self.complete.store(false, Ordering::Release);
        }
        if let Some(writer) = self.writer.take() {
            let _ = writer.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn last_dispatch_without_a_render_uses_the_live_ring_and_does_not_add_a_row() {
        use crate::native_audio::{AUDIO_SAMPLES, Inbox, Playout};

        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path();
        let file = File::create(dir.join("audio-0.csv")).unwrap();
        let (tx, rx) = sync_channel(1);
        let complete = Arc::new(AtomicBool::new(true));
        let terminal = Arc::new(OnceLock::new());
        let now = Instant::now();
        let mut trace = Trace {
            tx: Some(tx),
            writer: None,
            complete: complete.clone(),
            rows: Vec::new(),
            origin: now,
            worker: Worker::default(),
            terminal: terminal.clone(),
            observed_starts: 0,
        };
        let mut playback = Playback {
            decoder: None,
            device: None,
            pcm: Playout::default(),
            stats: AudioDiagnostics {
                device_starts: 1,
                active: true,
                device_buffer_samples: 1056,
                device_padding_samples: 576,
                ..AudioDiagnostics::default()
            },
            retry: now,
            last_input: now,
            experiment: false,
        };
        let mut inbox = Inbox {
            generation: Some(7),
            received: 7,
            ..Inbox::default()
        };
        trace.reset(1, Some(7));
        let frame = AudioFrame {
            generation: 7,
            seq: 0,
            timestamp: 0,
            data: Vec::new(),
            lost: 0,
            first_at: now,
            arrivals: Default::default(),
            stamp: MediaStamp::arrival(now),
        };
        let mut block = [[0.0; 2]; AUDIO_SAMPLES];
        for i in 0..7 {
            trace.packet(&frame, &playback);
            playback.pcm.write(&block, None);
            playback.stats.decoded += 1;
            if i == 5 {
                assert!(!playback.pcm.read(&mut block, 0.0, 0));
                playback.stats.silent_samples = 480;
                playback.stats.rendered_samples = 480;
                playback.pcm.stats(now, &mut playback.stats);
                trace.render(Wake::Render, Instant::now(), &playback.stats);
            }
        }
        assert_eq!(playback.stats.queued_samples, 2400);
        trace.finish(inbox.freeze(1), &playback);
        playback.reset();
        drop(trace);
        write_rows(file, rx, dir, 0, &complete, &terminal).unwrap();
        let summary: serde_json::Value =
            serde_json::from_slice(&std::fs::read(dir.join("continuity-0.json")).unwrap()).unwrap();
        assert_eq!(summary["complete"], true);
        assert_eq!(summary["authorized_audio"], 7);
        assert_eq!(summary["rows"], 8);
        assert_eq!(summary["device_events"], 1);
        assert_eq!(summary["terminal"]["decoded"], 7);
        assert_eq!(summary["terminal"]["pcm"]["queued"], 2880);
        assert_eq!(summary["terminal"]["pcm"]["cleared"], 0);
    }

    #[test]
    fn terminal_is_not_a_fake_render_and_missing_close_cannot_pass() {
        use crate::native_audio::{Inbox, Playout};

        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path();
        let terminal = OnceLock::new();
        for n in 0..2 {
            if n == 1 {
                let cut = Inbox::default().freeze(0);
                let snapshot = Worker::default().finish(
                    cut,
                    &Playout::default(),
                    &AudioDiagnostics::default(),
                );
                terminal.set(snapshot).unwrap();
            }
            let file = File::create(dir.join(format!("audio-{n}.csv"))).unwrap();
            write_rows(file, [], dir, n, &AtomicBool::new(true), &terminal).unwrap();
            let path = dir.join(format!("continuity-{n}.json"));
            let summary: serde_json::Value =
                serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
            assert_eq!(summary["rows"], 0);
            assert_eq!(summary["complete"], n == 1);
            assert_eq!(summary["terminal"].is_null(), n == 0);
            if n == 1 {
                assert_eq!(summary["terminal"]["version"], 1);
                assert_eq!(summary["terminal"]["worker"]["dispatched"], 0);
            }
        }
    }

    #[test]
    fn long_journal_keeps_an_exact_prefix_and_marks_a_slow_writer() {
        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path();
        let file = File::create(dir.join("audio-0.csv")).unwrap();
        let count = CAPACITY + 1_024;
        let batches = (0..count / BATCH).map(|batch| {
            (0..BATCH)
                .map(|index| {
                    let i = batch * BATCH + index;
                    let n = i as u64;
                    Row {
                        kind: if i.is_multiple_of(2) { 'A' } else { 'R' },
                        at: n * 5_000,
                        reference: n as i64 * 5_000,
                        buffer: 1056,
                        padding: 576,
                        underflows: u64::from(i >= CAPACITY + 513),
                        ..Default::default()
                    }
                })
                .collect::<Vec<_>>()
        });
        write_rows(
            file,
            batches,
            dir,
            0,
            &AtomicBool::new(false),
            &OnceLock::new(),
        )
        .unwrap();
        let summary: serde_json::Value =
            serde_json::from_slice(&std::fs::read(dir.join("continuity-0.json")).unwrap()).unwrap();
        assert_eq!(summary["complete"], false);
        assert_eq!(summary["rows"], count);
        assert_eq!(summary["prefix_rows"], CAPACITY);
        assert_eq!(summary["underflows"], 1);
        assert_eq!(summary["windows"], 1);
        let prefix = std::fs::read_to_string(dir.join("audio-0.csv")).unwrap();
        let detail = std::fs::read_to_string(dir.join("incidents-0.csv")).unwrap();
        assert_eq!(prefix.lines().count(), CAPACITY + 1);
        assert_eq!(detail.lines().count(), 1 + 128 + 1 + 128);
        for text in [&prefix, &detail] {
            let fields = text.lines().next().unwrap().split(',').count();
            assert!(text.lines().all(|row| row.split(',').count() == fields));
        }
    }
}
