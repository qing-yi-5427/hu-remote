//! Opt-in, content-free timing for the QA build.

#[cfg(feature = "qa")]
use std::{io::Write as _, path::PathBuf, time::Instant};

pub(crate) struct ColdTrace {
    #[cfg(feature = "qa")]
    output: Option<Output>,
}

#[cfg(feature = "qa")]
struct Output {
    path: PathBuf,
    start: Instant,
    events: Vec<(&'static str, f64)>,
    hot: u8,
}

impl ColdTrace {
    pub(crate) fn new(enabled: bool) -> Self {
        let _ = enabled;
        Self {
            #[cfg(feature = "qa")]
            output: enabled
                .then(|| std::env::var_os("PERCHDESK_QA_HEVC_TIMINGS"))
                .flatten()
                .map(|path| Output {
                    path: path.into(),
                    start: Instant::now(),
                    events: Vec::with_capacity(40),
                    hot: 0,
                }),
        }
    }

    pub(crate) fn point(&mut self, phase: &'static str) {
        let _ = phase;
        #[cfg(feature = "qa")]
        if let Some(output) = &mut self.output {
            // Repeated parser and display callbacks must not rescan every
            // cold driver milestone. Preserve insertion order and the
            // existing [label, elapsed_ms] file format on both builds.
            let bit = match phase {
                "first-submit" => 1,
                "first-sequence" => 2,
                "decoder-surfaces" => 4,
                "first-decode" => 8,
                "first-display" => 16,
                "first-stage" => 32,
                "first-reply" => 64,
                _ => 0,
            };
            if output.hot & bit != 0
                || (bit == 0 && output.events.iter().any(|&(prior, _)| prior == phase))
            {
                return;
            }
            output.hot |= bit;
            output
                .events
                .push((phase, output.start.elapsed().as_secs_f64() * 1000.0));
        }
    }

    pub(crate) fn finish(&mut self) {
        #[cfg(feature = "qa")]
        if let Some(output) = self.output.take() {
            append_line(output.path, &output.events);
        }
    }
}

#[derive(Clone, Copy)]
pub(crate) enum Phase {
    ParserSubmit,
    NvdecDecode,
    NvdecMap,
    NvdecStatus,
    CudaTextureMap,
    CudaSubresource,
    CudaCopy2d,
    CudaTextureUnmap,
    NvdecUnmap,
    D3dDraw,
    D3dPresent,
    DisplayColorRefresh,
    CommandIdle,
}

pub(crate) struct PerfTrace {
    #[cfg(feature = "qa")]
    output: Option<PerfOutput>,
}

pub(crate) struct Sample {
    #[cfg(feature = "qa")]
    started: Option<(Phase, Instant)>,
}

impl PerfTrace {
    pub(crate) fn new(enabled: bool) -> Self {
        let _ = enabled;
        Self {
            #[cfg(feature = "qa")]
            output: enabled
                .then(|| std::env::var_os("PERCHDESK_QA_HEVC_TIMINGS"))
                .flatten()
                .map(|path| PerfOutput {
                    path: path.into(),
                    start: Instant::now(),
                    phases: std::array::from_fn(|_| Samples::default()),
                    decode_batch_sizes: [0; 4],
                    display_modes: Vec::new(),
                    color_replays: 0,
                    next_dxgi_ms: 0.0,
                    dxgi_presentation: Vec::new(),
                    full: std::env::var_os("HU_QA_ALL_GPU_CALLS").is_some(),
                    slow: Vec::new(),
                }),
        }
    }

    pub(crate) fn begin(&mut self, phase: Phase) -> Sample {
        let _ = phase;
        Sample {
            #[cfg(feature = "qa")]
            started: self.output.as_mut().and_then(|output| {
                let samples = &mut output.phases[phase as usize];
                let index = samples.calls;
                samples.calls += 1;
                // Rotate the sampled slot across blocks. Always taking the
                // sixteenth call would favor one of four interleaved stripes.
                (output.full || matches!(phase, Phase::DisplayColorRefresh) || choose_sample(index))
                    .then(|| (phase, Instant::now()))
            }),
        }
    }

    pub(crate) fn end(&mut self, sample: Sample) {
        let _ = sample;
        #[cfg(feature = "qa")]
        if let Some((phase, start)) = sample.started
            && let Some(output) = &mut self.output
        {
            let ms = start.elapsed().as_secs_f64() * 1000.0;
            output.phases[phase as usize].record(ms);
            if output.full && ms >= 32.0 && output.slow.len() < 512 {
                output.slow.push((
                    PHASE_NAMES[phase as usize],
                    start.duration_since(output.start).as_secs_f64() * 1000.,
                    ms,
                ));
            }
        }
    }

    pub(crate) fn time<T>(&mut self, phase: Phase, operation: impl FnOnce() -> T) -> T {
        let sample = self.begin(phase);
        let result = operation();
        self.end(sample);
        result
    }

    pub(crate) fn decode_batch(&mut self, size: usize) {
        let _ = size;
        #[cfg(feature = "qa")]
        if let Some(output) = &mut self.output {
            output.decode_batch_sizes[size - 1] += 1;
        }
    }

    pub(crate) fn color_output(&mut self, white: Option<f32>, replay: bool) {
        let _ = (white, replay);
        #[cfg(feature = "qa")]
        if let Some(output) = &mut self.output {
            output.color_replays += u64::from(replay);
            if output.display_modes.len() < 64 {
                let ms = output.start.elapsed().as_secs_f64() * 1000.0;
                output.display_modes.push((ms, white));
            }
        }
    }

    #[cfg(feature = "qa")]
    pub(crate) fn dxgi_presentation(&mut self, query: impl FnOnce() -> Option<(u32, i32)>) {
        let Some(output) = &mut self.output else {
            return;
        };
        if output.dxgi_presentation.len() == 600 {
            return;
        }
        let ms = output.start.elapsed().as_secs_f64() * 1000.0;
        if ms >= output.next_dxgi_ms {
            output.next_dxgi_ms = ms + 1000.0;
            output.dxgi_presentation.push((ms, query()));
        }
    }
}

impl Drop for PerfTrace {
    fn drop(&mut self) {
        #[cfg(feature = "qa")]
        if let Some(output) = self.output.take() {
            let phases: std::collections::BTreeMap<_, _> = PHASE_NAMES
                .into_iter()
                .zip(output.phases)
                .filter(|(_, samples)| samples.calls != 0)
                .map(|(phase, samples)| (phase, samples.summary()))
                .collect();
            append_line(
                output.path,
                &serde_json::json!({
                    "kind": "hevc-active",
                    "sampleEvery": if output.full { 1 } else { SAMPLE_EVERY },
                    "slowCalls": output.slow,
                    "allCalls": ["displayColorRefresh"],
                    "workerLifetimeMs": output.start.elapsed().as_secs_f64() * 1000.0,
                    "decodeAheadBatchCountsForSizes1To4": output.decode_batch_sizes,
                    "displayModes": output.display_modes,
                    "colorReplays": output.color_replays,
                    "dxgiPresentationSamples": output.dxgi_presentation,
                    "parserSubmitIncludesCallbacks": true,
                    "phases": phases,
                }),
            );
        }
    }
}

#[cfg(feature = "qa")]
const SAMPLE_EVERY: u64 = 16;

#[cfg(feature = "qa")]
fn choose_sample(index: u64) -> bool {
    index % SAMPLE_EVERY == (index / SAMPLE_EVERY) % SAMPLE_EVERY
}

#[cfg(feature = "qa")]
const PHASE_NAMES: [&str; Phase::CommandIdle as usize + 1] = [
    "parserSubmit",
    "nvdecDecode",
    "nvdecMap",
    "nvdecStatus",
    "cudaTextureMap",
    "cudaSubresource",
    "cudaCopy2d",
    "cudaTextureUnmap",
    "nvdecUnmap",
    "d3dDraw",
    "d3dPresent",
    "displayColorRefresh",
    "commandIdle",
];

#[cfg(feature = "qa")]
struct PerfOutput {
    path: PathBuf,
    start: Instant,
    phases: [Samples; PHASE_NAMES.len()],
    decode_batch_sizes: [u64; 4],
    display_modes: Vec<(f64, Option<f32>)>,
    color_replays: u64,
    next_dxgi_ms: f64,
    dxgi_presentation: Vec<(f64, Option<(u32, i32)>)>,
    full: bool,
    slow: Vec<(&'static str, f64, f64)>,
}

#[cfg(feature = "qa")]
#[derive(Default)]
struct Samples {
    calls: u64,
    count: u64,
    total: f64,
    max: f64,
    retained: Vec<f64>,
    random: u64,
}

#[cfg(feature = "qa")]
impl Samples {
    fn record(&mut self, ms: f64) {
        const RETAIN: usize = 4096;
        self.count += 1;
        self.total += ms;
        self.max = self.max.max(ms);
        if self.retained.len() < RETAIN {
            self.retained.push(ms);
            return;
        }
        // Reservoir replacement keeps long sessions bounded and retains
        // observations from both early and late parts of the run.
        self.random = self
            .random
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1);
        let slot = (self.random >> 32) % self.count;
        if let Some(old) = self.retained.get_mut(slot as usize) {
            *old = ms;
        }
    }

    fn summary(mut self) -> serde_json::Value {
        self.retained.sort_unstable_by(f64::total_cmp);
        let quantile = |percent: usize| {
            let rank = (self.retained.len() * percent).div_ceil(100);
            rank.checked_sub(1).map(|i| self.retained[i])
        };
        serde_json::json!({
            "calls": self.calls,
            "samples": self.count,
            "retained": self.retained.len(),
            "sampleTotalMs": self.total,
            "estimatedTotalMs": (self.count != 0).then(|| self.total * self.calls as f64 / self.count as f64),
            "p50Ms": quantile(50),
            "p95Ms": quantile(95),
            "p99Ms": quantile(99),
            "maxMs": (self.count != 0).then_some(self.max),
        })
    }
}

#[cfg(feature = "qa")]
fn append_line(path: PathBuf, value: &impl serde::Serialize) {
    if let Ok(mut line) = serde_json::to_vec(value)
        && let Ok(mut file) = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(path)
    {
        line.push(b'\n');
        let _ = file.write_all(&line);
    }
}

#[cfg(all(test, feature = "qa"))]
mod tests {
    use super::*;

    #[test]
    fn startup_trace_records_each_milestone_only_on_its_first_occurrence() {
        let mut trace = ColdTrace {
            output: Some(Output {
                path: PathBuf::new(),
                start: Instant::now(),
                events: Vec::new(),
                hot: 0,
            }),
        };
        let phases = [
            "socket-worker",
            "cuda-first-context",
            "parser",
            "first-submit",
            "first-sequence",
            "decoder-surfaces",
            "first-decode",
            "first-display",
            "first-stage",
            "first-reply",
        ];
        for _ in 0..32 {
            for phase in phases {
                trace.point(phase);
            }
        }
        let events = trace.output.take().unwrap().events;
        assert_eq!(events.iter().map(|v| v.0).collect::<Vec<_>>(), phases);
        assert!(events.windows(2).all(|p| p[0].1 <= p[1].1));
    }

    #[test]
    fn samples_one_call_per_block_and_covers_all_stripe_offsets() {
        let choices: Vec<_> = (0..256).filter(|&index| choose_sample(index)).collect();
        assert_eq!(choices.len(), 16);
        for (block, index) in choices.into_iter().enumerate() {
            assert_eq!(index, 17 * block as u64);
        }
    }

    #[test]
    fn reports_nearest_rank_quantiles_and_distinguishes_estimated_totals() {
        let mut samples = Samples {
            calls: 320,
            ..Samples::default()
        };
        for ms in 1..=20 {
            samples.record(f64::from(ms));
        }
        let summary = samples.summary();
        for (key, expected) in [
            ("sampleTotalMs", 210.0),
            ("estimatedTotalMs", 3360.0),
            ("p50Ms", 10.0),
            ("p95Ms", 19.0),
            ("maxMs", 20.0),
        ] {
            assert_eq!(summary[key], expected);
        }
        assert_eq!(summary["calls"], 320);
        assert_eq!(summary["samples"], 20);
    }
}

impl Drop for ColdTrace {
    fn drop(&mut self) {
        self.finish();
    }
}

include!("present_trace.rs");
