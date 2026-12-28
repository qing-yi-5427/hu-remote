//! Opt-in timing-only CSV. A separate QA writer receives bounded batches
//! from the audio worker without blocking it. No audio, video,
//! peer identity, absolute NTP, sequence number or RTP timestamp is retained.

use super::{AudioDiagnostics, AudioFrame, Playback, deferral::WaitStats, device::Wake};
use ard_core::hp_media::{ControlTiming, MediaStamp};
use std::{
    fs::{File, OpenOptions},
    io::{BufWriter, Write},
    path::PathBuf,
    sync::mpsc::{SyncSender, sync_channel},
    thread::{self, JoinHandle},
    time::Instant,
};

const CAPACITY: usize = 16_384;
const BATCH: usize = 32;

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
}

pub(super) struct Trace {
    tx: Option<SyncSender<Vec<Row>>>,
    writer: Option<JoinHandle<()>>,
    count: usize,
    rows: Vec<Row>,
    origin: Instant,
    revision: u64,
    observed_starts: u64,
}

impl Trace {
    pub fn open(control: Option<ControlTiming>) -> Option<Self> {
        if std::env::var("HU_QA_AUDIO_TIMING").as_deref() != Ok("1") {
            return None;
        }
        let root = PathBuf::from(std::env::var_os("HU_QA_NATIVE_OUTPUT")?);
        let (number, output) = (0..8).find_map(|n| {
            OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(root.join(format!("audio-{n}.csv")))
                .ok()
                .map(|file| (n, file))
        })?;
        let (tx, rx) = sync_channel::<Vec<Row>>(16);
        let writer = thread::Builder::new()
            .name("hu-audio-qa".to_owned())
            .spawn(move || {
                if write_rows(output, rx).is_err() {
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
            count: 0,
            rows: Vec::with_capacity(BATCH),
            origin: Instant::now(),
            revision: 0,
            observed_starts: 0,
        })
    }

    fn row(&self, kind: char, at: Instant, reference: Instant, stats: &AudioDiagnostics) -> Row {
        let origin = self.origin;
        Row {
            kind,
            at: at.saturating_duration_since(origin).as_micros() as u64,
            reference: reference.saturating_duration_since(origin).as_micros() as i64
                - origin.saturating_duration_since(reference).as_micros() as i64,
            revision: self.revision,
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
        }
    }

    pub fn packet(&mut self, frame: &AudioFrame, playback: &Playback) {
        if self.count >= CAPACITY {
            return;
        }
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

    pub fn shown(&mut self, stamp: MediaStamp, at: Instant, stats: &AudioDiagnostics) {
        if self.count >= CAPACITY {
            return;
        }
        let mut r = self.row('V', at, stamp.media_at, stats);
        r.correlated = stamp.sender_ntp.is_some();
        self.push(r);
    }

    pub fn reset(&mut self, revision: u64) {
        self.revision = revision;
    }

    pub fn render(&mut self, wake: Wake, at: Instant, stats: &AudioDiagnostics) {
        if self.count >= CAPACITY {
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
        self.count += 1;
        if self.rows.len() == BATCH {
            let batch = std::mem::replace(&mut self.rows, Vec::with_capacity(BATCH));
            if self.tx.as_ref().unwrap().try_send(batch).is_err() {
                // Preserve a complete prefix if the diagnostic disk is slow.
                self.count = CAPACITY;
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

fn write_rows(output: File, batches: impl IntoIterator<Item = Vec<Row>>) -> std::io::Result<()> {
    let mut file = BufWriter::new(output);
    writeln!(
        file,
        "kind,at_us,reference_us,revision,packets,max_gap_us,variation_us,lost,sr,queued,reserve,underflows,played,rendered,padding,buffer,position,clock_us,skew_us,waits,rescued,expired,empty,over_budget,max_wait_us,prepare_us,decoder_us,activate_us,initialize_us,start_us,mmcss"
    )?;
    for rows in batches {
        for r in rows {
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
        }
        file.flush()?;
    }
    file.flush()
}

impl Drop for Trace {
    fn drop(&mut self) {
        if let Some(tx) = self.tx.take()
            && !self.rows.is_empty()
        {
            let _ = tx.try_send(std::mem::take(&mut self.rows));
        }
        if let Some(writer) = self.writer.take() {
            let _ = writer.join();
        }
    }
}
