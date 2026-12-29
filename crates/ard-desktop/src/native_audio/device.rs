//! Shared-mode WASAPI. The stream owner releases all COM interfaces. A
//! dedicated MTA helper is available only during the muted QA experiment.
//! The control handle is separate from the endpoint event.

use std::{
    os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle},
    time::{Duration, Instant},
};

use ard_core::hp_media::{AUDIO_CHANNELS, AUDIO_RATE, AUDIO_SAMPLES};
use windows::{
    Win32::{
        Foundation::{HANDLE, WAIT_FAILED, WAIT_OBJECT_0, WAIT_TIMEOUT},
        Media::{
            Audio::{
                AUDCLNT_BUFFERFLAGS_SILENT, AUDCLNT_SHAREMODE_SHARED,
                AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM, AUDCLNT_STREAMFLAGS_EVENTCALLBACK,
                AUDCLNT_STREAMFLAGS_NOPERSIST, AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY,
                IAudioClient, IAudioClock, IAudioRenderClient, IMMDeviceEnumerator,
                MMDeviceEnumerator, WAVEFORMATEX, eConsole, eRender,
            },
            Multimedia::WAVE_FORMAT_IEEE_FLOAT,
        },
        System::{
            Com::{
                CLSCTX_ALL, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoUninitialize,
            },
            Performance::{QueryPerformanceCounter, QueryPerformanceFrequency},
            Threading::{CreateEventW, SetEvent, WaitForMultipleObjects},
        },
    },
    core::{Error, Result},
};

use super::{AudioDiagnostics, AudioError, Stereo, playout::Playout};

pub(super) struct Signal(OwnedHandle);

#[derive(Clone, Copy)]
pub(super) enum Wake {
    Deadline,
    Control,
    Render,
    Timeout,
}

impl Signal {
    pub fn new() -> Result<Self> {
        // SAFETY: The unnamed auto-reset event is owned by this value.
        let handle = unsafe { CreateEventW(None, false, false, None)? };
        Ok(Self(unsafe { OwnedHandle::from_raw_handle(handle.0) }))
    }

    fn handle(&self) -> HANDLE {
        HANDLE(self.0.as_raw_handle())
    }

    pub fn set(&self) {
        // SAFETY: self keeps the event open for the entire call.
        let _ = unsafe { SetEvent(self.handle()) };
    }

    pub fn wait(&self, output: Option<&Device>, millis: u32) -> Result<Wake> {
        let timer = output.and_then(Device::deadline);
        let events = [
            self.handle(),
            output.map_or_else(HANDLE::default, |d| d.ready.handle()),
            timer.unwrap_or_default(),
        ];
        let count = if output.is_some() { 2 } else { 1 };
        let count = count + usize::from(timer.is_some());
        // SAFETY: No event can be closed while borrowed by this method.
        match unsafe { WaitForMultipleObjects(&events[..count], false, millis) } {
            WAIT_OBJECT_0 => Ok(Wake::Control),
            WAIT_TIMEOUT => Ok(Wake::Timeout),
            WAIT_FAILED => Err(Error::from_thread()),
            other if other.0 == WAIT_OBJECT_0.0 + 2 => Ok(Wake::Deadline),
            _ => Ok(Wake::Render),
        }
    }
}

pub(super) struct Apartment;

impl Apartment {
    pub fn enter() -> Result<Self> {
        // SAFETY: A dedicated thread balances each success, including S_FALSE.
        unsafe {
            CoInitializeEx(None, COINIT_MULTITHREADED).ok()?;
        }
        Ok(Self)
    }
}

impl Drop for Apartment {
    fn drop(&mut self) {
        // SAFETY: All associated interfaces have already been released.
        unsafe { CoUninitialize() };
    }
}

/// Stream sample numbers include the silent prefill. GetCurrentPadding
/// describes just the frames still in the shared client buffer. Frames that
/// the mixer has already taken can still be ahead of the device clock.
struct StreamCursor {
    next: u64,
    timer_hz: u64,
}

impl StreamCursor {
    fn new(prefill: u32) -> Self {
        let mut timer = 0;
        // SAFETY: The output is a caller-owned LARGE_INTEGER.
        let _ = unsafe { QueryPerformanceFrequency(&mut timer) };
        Self {
            next: prefill.into(),
            timer_hz: timer.max(0) as u64,
        }
    }

    fn location(&mut self, position: u64, padding: u32) -> u64 {
        // When the endpoint really has starved, its clock may have crossed
        // the write cursor. Never mark new media as already heard.
        self.next = self.next.max(position.saturating_add(padding.into()));
        self.next
    }

    fn submitted(&mut self, count: u32) {
        self.next = self.next.saturating_add(count.into());
    }

    fn sample_time(&self, qpc_100ns: u64) -> Instant {
        let mut ticks = 0;
        // SAFETY: As above. IAudioClock reports QPC converted to 100 ns
        // units, unlike the raw counter tick count from kernel32.
        let counter = unsafe { QueryPerformanceCounter(&mut ticks) };
        let now = Instant::now();
        if counter.is_err() || ticks <= 0 || self.timer_hz == 0 || qpc_100ns == 0 {
            return now;
        }
        let observed = u128::from(ticks as u64) * 10_000_000 / u128::from(self.timer_hz);
        let lag = observed.saturating_sub(u128::from(qpc_100ns));
        if lag > 10_000_000 {
            return now;
        }
        now.checked_sub(Duration::from_nanos(lag as u64 * 100))
            .unwrap_or(now)
    }
}

pub(super) struct Device {
    #[cfg(feature = "qa")]
    rate: Option<drift::Rate>,
    render: IAudioRenderClient,
    clock: IAudioClock,
    client: IAudioClient,
    ready: Signal,
    size: u32,
    frequency: u64,
    cursor: StreamCursor,
    pub last_event: Instant,
    #[cfg(feature = "qa")]
    initial_qpc: Option<u64>,
    deferral: Option<super::deferral::Deferral>,
    _audio_thread: Option<super::preparation::AudioThread>,
}

#[cfg(feature = "qa")]
#[path = "clock_adjust.rs"]
mod adjustment;
#[cfg(feature = "qa")]
#[path = "demand.rs"]
mod demand;
#[cfg(feature = "qa")]
#[path = "drift.rs"]
mod drift;
#[cfg(feature = "qa")]
pub(super) use drift::Stats as DriftStats;

#[cfg(all(test, feature = "qa"))]
#[path = "clock_probe.rs"]
mod clock_probe;

fn wave_format() -> WAVEFORMATEX {
    WAVEFORMATEX {
        wFormatTag: WAVE_FORMAT_IEEE_FLOAT as u16,
        nChannels: AUDIO_CHANNELS as u16,
        nSamplesPerSec: AUDIO_RATE,
        nAvgBytesPerSec: AUDIO_RATE * size_of::<Stereo>() as u32,
        nBlockAlign: size_of::<Stereo>() as u16,
        wBitsPerSample: 32,
        cbSize: 0,
    }
}

impl Device {
    pub fn open(
        #[cfg(feature = "qa")] startup: &mut super::preparation::Startup,
        #[cfg(feature = "qa")] experiment: bool,
    ) -> Result<Self> {
        #[cfg(feature = "qa")]
        let activation = Instant::now();
        let format = wave_format();
        let flags = AUDCLNT_STREAMFLAGS_EVENTCALLBACK
            | AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM
            | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY
            | AUDCLNT_STREAMFLAGS_NOPERSIST;
        // SAFETY: The worker initialized COM. Shared mode preserves device
        // settings and lets the Windows mixer convert the stream as needed.
        // Initialize chooses the minimum buffer for the endpoint.
        unsafe {
            let enumerator: IMMDeviceEnumerator =
                CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
            let device = enumerator.GetDefaultAudioEndpoint(eRender, eConsole)?;
            let client: IAudioClient = device.Activate(CLSCTX_ALL, None)?;
            #[cfg(feature = "qa")]
            let initialization = {
                startup.activate_us = activation.elapsed().as_micros() as u64;
                Instant::now()
            };
            client.Initialize(AUDCLNT_SHAREMODE_SHARED, flags, 0, 0, &format, None)?;
            let size = client.GetBufferSize()?;
            #[cfg(feature = "qa")]
            if experiment
                && let Some((candidate, rate)) = drift::Rate::prepare(&device, &client, size, flags)
                && let Ok(ready) = Self::start(candidate, size, startup, initialization, Some(rate))
            {
                return Ok(ready);
            }
            Self::start(
                client,
                size,
                #[cfg(feature = "qa")]
                startup,
                #[cfg(feature = "qa")]
                initialization,
                #[cfg(feature = "qa")]
                None,
            )
        }
    }

    fn start(
        client: IAudioClient,
        size: u32,
        #[cfg(feature = "qa")] startup: &mut super::preparation::Startup,
        #[cfg(feature = "qa")] initialization: Instant,
        #[cfg(feature = "qa")] rate: Option<drift::Rate>,
    ) -> Result<Self> {
        let ready = Signal::new()?;
        // SAFETY: Only the owner starts this initialized, unstarted client.
        unsafe {
            client.SetEventHandle(ready.handle())?;
            let render: IAudioRenderClient = client.GetService()?;
            let clock: IAudioClock = client.GetService()?;
            let frequency = clock.GetFrequency()?;
            if frequency == 0 || size == 0 || size > AUDIO_RATE {
                return Err(Error::from_hresult(
                    windows::Win32::Foundation::E_UNEXPECTED,
                ));
            }
            #[cfg(feature = "qa")]
            let starting = {
                startup.initialize_us = initialization.elapsed().as_micros() as u64;
                Instant::now()
            };
            let registration = super::preparation::AudioThread::register();
            // Prime with silence before starting. The decoder reserve remains
            // independent of endpoint-specific sample counts.
            render.GetBuffer(size)?;
            render.ReleaseBuffer(size, AUDCLNT_BUFFERFLAGS_SILENT.0 as u32)?;
            client.Start()?;
            #[cfg(feature = "qa")]
            {
                startup.start_us = starting.elapsed().as_micros() as u64;
                startup.mmcss = registration.is_some();
            }
            Ok(Self {
                #[cfg(feature = "qa")]
                rate,
                _audio_thread: registration,
                deferral: super::deferral::Deferral::open(&client, size),
                render,
                clock,
                client,
                ready,
                size,
                frequency,
                cursor: StreamCursor::new(size),
                last_event: Instant::now(),
                #[cfg(feature = "qa")]
                initial_qpc: None,
            })
        }
    }

    #[cfg(feature = "qa")]
    pub(super) fn note_arrival(&mut self, at: Instant, good: bool) {
        if let Some(rate) = &mut self.rate {
            rate.arrival(at, good);
        }
    }

    #[cfg(feature = "qa")]
    pub(super) fn cancel_experiment(&mut self) -> Result<()> {
        if let Some(rate) = &mut self.rate
            && !rate.cancel()
        {
            return Err(Error::from_hresult(
                windows::Win32::Foundation::E_UNEXPECTED,
            ));
        }
        Ok(())
    }

    pub fn deadline(&self) -> Option<HANDLE> {
        self.deferral.as_ref()?.timer()
    }

    pub fn render(
        &mut self,
        wake: Wake,
        pcm: &mut Playout,
        gain: f32,
        stats: &mut AudioDiagnostics,
    ) -> Result<()> {
        // SAFETY: This method exclusively owns the three interfaces. The driver
        // returns a writable stereo f32 buffer until its matching ReleaseBuffer.
        unsafe {
            #[cfg(feature = "qa")]
            if gain != 0.0 && self.rate.is_some() {
                self.cancel_experiment()?;
            }
            let now = Instant::now();
            if matches!(wake, Wake::Render) {
                self.last_event = now;
            }
            let mut pos = 0;
            let mut qpc = 0;
            self.clock.GetPosition(&mut pos, Some(&mut qpc))?;
            let observed = self.cursor.sample_time(qpc);
            #[cfg(feature = "qa")]
            if qpc != 0 {
                stats.device_elapsed_us =
                    qpc.saturating_sub(*self.initial_qpc.get_or_insert(qpc)) / 10;
            }
            let position =
                ((u128::from(pos) * u128::from(AUDIO_RATE)) / u128::from(self.frequency)) as u64;
            let padding = self.client.GetCurrentPadding()?;
            stats.device_buffer_samples = self.size;
            stats.device_padding_samples = padding;
            stats.device_position_samples = position;
            let (head, logical) = (position, self.size);
            #[cfg(feature = "qa")]
            let (head, logical) = if let Some(rate) = &mut self.rate {
                let state = rate.observe(
                    now,
                    stats.device_elapsed_us,
                    position,
                    padding,
                    pcm.playing_queue(),
                );
                stats.drift = Some(rate.snapshot());
                state
                    .ok_or_else(|| Error::from_hresult(windows::Win32::Foundation::E_UNEXPECTED))?
            } else {
                (head, logical)
            };
            #[cfg(feature = "qa")]
            if pcm.trial.is_some() {
                let queued = pcm.playing_queue();
                if let Some(t) = &mut pcm.trial {
                    if gain != 0.0 {
                        t.stop();
                    }
                    t.observe(now, stats, queued);
                }
            }
            pcm.played(head, observed);
            let mut available = logical.saturating_sub(padding);
            self.cursor.location(head, padding);
            let cadence = available;
            #[cfg(feature = "qa")]
            let cadence = if self.rate.is_some() {
                drift::cadence(available, padding)
            } else {
                cadence
            };
            if let Some(strategy) = &mut self.deferral
                && strategy.hold(
                    super::deferral::Read {
                        wake,
                        now,
                        padding,
                        available: cadence,
                        short: pcm.short(available as usize),
                    },
                    &mut stats.wait,
                )
            {
                return Ok(());
            }
            while available != 0 {
                let count = available.min(AUDIO_SAMPLES as u32);
                let dest = self.render.GetBuffer(count)?;
                let mut scratch = [[0.0; 2]; AUDIO_SAMPLES];
                let block = &mut scratch[..count as usize];
                let signal = pcm.read(block, gain, self.cursor.next);
                let flags = if signal {
                    std::ptr::copy_nonoverlapping(
                        block.as_ptr().cast::<u8>(),
                        dest,
                        size_of_val(block),
                    );
                    0
                } else {
                    stats.silent_samples += u64::from(count);
                    AUDCLNT_BUFFERFLAGS_SILENT.0 as u32
                };
                self.render.ReleaseBuffer(count, flags)?;
                stats.rendered_samples += u64::from(count);
                available -= count;
                self.cursor.submitted(count);
                #[cfg(feature = "qa")]
                if let Some(rate) = &mut self.rate {
                    rate.submitted(count);
                }
            }
        }
        Ok(())
    }
}

impl Drop for Device {
    fn drop(&mut self) {
        #[cfg(feature = "qa")]
        drop(self.rate.take());
        // SAFETY: Same worker and same COM apartment as Initialize. Reset
        // discards pending frames before a different generation starts.
        unsafe {
            let _ = self.client.Stop();
            let _ = self.client.Reset();
        }
    }
}

impl From<Error> for AudioError {
    fn from(value: Error) -> Self {
        AudioError::Device(value.code().0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mixer_tail_does_not_move_the_write_cursor_back_to_padding() {
        let mut cursor = StreamCursor::new(1056);
        assert_eq!(cursor.location(0, 576), 1056);
        cursor.submitted(480);
        assert_eq!(cursor.location(5, 576), 1536);
        cursor.submitted(480);
        // Position + padding is only 1066. The first audible frame really
        // follows 1056 prefill frames and 960 released silent frames.
        assert_eq!(cursor.location(490, 576), 2016);
        cursor.submitted(240);
        assert_eq!(cursor.location(973, 816), 2256);
        assert_eq!(cursor.location(2400, 0), 2400);
    }
}
