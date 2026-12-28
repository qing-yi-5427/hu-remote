//! Shared-mode WASAPI. Every COM call, including destruction, happens on the
//! audio worker. The control handle is separate from the endpoint event.

use std::{
    os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle},
    time::Instant,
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
            Threading::{CreateEventW, SetEvent, WaitForMultipleObjects},
        },
    },
    core::{Error, Result},
};

use super::{AudioDiagnostics, AudioError, Stereo, playout::Playout};

pub(super) struct Signal(OwnedHandle);

pub(super) enum Wake {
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
        let events = [
            self.handle(),
            output.map_or_else(HANDLE::default, |d| d.ready.handle()),
        ];
        let count = if output.is_some() { 2 } else { 1 };
        // SAFETY: No event can be closed while borrowed by this method.
        match unsafe { WaitForMultipleObjects(&events[..count], false, millis) } {
            WAIT_OBJECT_0 => Ok(Wake::Control),
            WAIT_TIMEOUT => Ok(Wake::Timeout),
            WAIT_FAILED => Err(Error::from_thread()),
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

pub(super) struct Device {
    render: IAudioRenderClient,
    clock: IAudioClock,
    client: IAudioClient,
    ready: Signal,
    size: u32,
    frequency: u64,
    pub last_event: Instant,
    #[cfg(feature = "qa")]
    initial_qpc: Option<u64>,
}

impl Device {
    pub fn open() -> Result<Self> {
        let format = WAVEFORMATEX {
            wFormatTag: WAVE_FORMAT_IEEE_FLOAT as u16,
            nChannels: AUDIO_CHANNELS as u16,
            nSamplesPerSec: AUDIO_RATE,
            nAvgBytesPerSec: AUDIO_RATE * size_of::<Stereo>() as u32,
            nBlockAlign: size_of::<Stereo>() as u16,
            wBitsPerSample: 32,
            cbSize: 0,
        };
        let flags = AUDCLNT_STREAMFLAGS_EVENTCALLBACK
            | AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM
            | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY
            | AUDCLNT_STREAMFLAGS_NOPERSIST;
        let ready = Signal::new()?;
        // SAFETY: The worker initialized COM. Shared mode preserves device
        // settings and lets the Windows mixer convert the stream as needed.
        // Initialize chooses the minimum buffer for the endpoint.
        unsafe {
            let enumerator: IMMDeviceEnumerator =
                CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
            let device = enumerator.GetDefaultAudioEndpoint(eRender, eConsole)?;
            let client: IAudioClient = device.Activate(CLSCTX_ALL, None)?;
            client.Initialize(AUDCLNT_SHAREMODE_SHARED, flags, 0, 0, &format, None)?;
            client.SetEventHandle(ready.handle())?;
            let render: IAudioRenderClient = client.GetService()?;
            let clock: IAudioClock = client.GetService()?;
            let frequency = clock.GetFrequency()?;
            let size = client.GetBufferSize()?;
            if frequency == 0 || size == 0 || size > AUDIO_RATE {
                return Err(Error::from_hresult(
                    windows::Win32::Foundation::E_UNEXPECTED,
                ));
            }
            // Prime with silence before starting. The decoder reserve remains
            // independent of endpoint-specific sample counts.
            render.GetBuffer(size)?;
            render.ReleaseBuffer(size, AUDCLNT_BUFFERFLAGS_SILENT.0 as u32)?;
            client.Start()?;
            Ok(Self {
                render,
                clock,
                client,
                ready,
                size,
                frequency,
                last_event: Instant::now(),
                #[cfg(feature = "qa")]
                initial_qpc: None,
            })
        }
    }

    pub fn render(
        &mut self,
        pcm: &mut Playout,
        gain: f32,
        stats: &mut AudioDiagnostics,
    ) -> Result<()> {
        // SAFETY: This method exclusively owns the three interfaces. The driver
        // returns a writable stereo f32 buffer until its matching ReleaseBuffer.
        unsafe {
            self.last_event = Instant::now();
            let mut pos = 0;
            #[cfg(feature = "qa")]
            {
                let mut qpc = 0;
                self.clock.GetPosition(&mut pos, Some(&mut qpc))?;
                if qpc != 0 {
                    stats.device_elapsed_us =
                        qpc.saturating_sub(*self.initial_qpc.get_or_insert(qpc)) / 10;
                }
            }
            #[cfg(not(feature = "qa"))]
            self.clock.GetPosition(&mut pos, None)?;
            let position =
                ((u128::from(pos) * u128::from(AUDIO_RATE)) / u128::from(self.frequency)) as u64;
            pcm.played(position, self.last_event);
            let padding = self.client.GetCurrentPadding()?;
            let mut available = self.size.saturating_sub(padding);
            let mut start = position.saturating_add(u64::from(padding));
            stats.device_buffer_samples = self.size;
            stats.device_padding_samples = padding;
            stats.device_position_samples = position;
            while available != 0 {
                let count = available.min(AUDIO_SAMPLES as u32);
                let dest = self.render.GetBuffer(count)?;
                let mut scratch = [[0.0; 2]; AUDIO_SAMPLES];
                let block = &mut scratch[..count as usize];
                let signal = pcm.read(block, gain, start);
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
                start = start.saturating_add(u64::from(count));
            }
        }
        Ok(())
    }
}

impl Drop for Device {
    fn drop(&mut self) {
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
