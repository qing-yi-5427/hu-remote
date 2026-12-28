//! Per-endpoint scheduling and optional QA preparation. No access to the audio
//! inbox, decoder context, output stream, endpoint identifiers or peer data.
use std::{marker::PhantomData, rc::Rc};

#[cfg(feature = "qa")]
use libloading::os::windows::Library;
use windows::{
    Win32::{
        Foundation::HANDLE,
        System::Threading::{AvRevertMmThreadCharacteristics, AvSetMmThreadCharacteristicsW},
    },
    core::w,
};

#[cfg(feature = "qa")]
use super::Decoder;
#[cfg(feature = "qa")]
use windows::Win32::{
    Media::Audio::{IAudioClient, IMMDeviceEnumerator, MMDeviceEnumerator, eConsole, eRender},
    System::Com::{CLSCTX_ALL, CoCreateInstance},
};

#[cfg(feature = "qa")]
#[derive(Clone, Copy, Default, Debug)]
pub struct Startup {
    pub prepare_us: u64,
    pub decoder_us: u64,
    pub activate_us: u64,
    pub initialize_us: u64,
    pub start_us: u64,
    pub mmcss: bool,
}

/// Pin local libraries and uninitialized COM objects through the first
/// normal open. Re-resolve the default endpoint then, as it may change.
#[cfg(feature = "qa")]
pub(super) struct Prepared {
    _library: Option<Library>,
    _enumerator: Option<IMMDeviceEnumerator>,
    _inactive: Option<IAudioClient>,
}

#[cfg(feature = "qa")]
impl Prepared {
    pub fn new() -> Option<Self> {
        if std::env::var("HU_QA_AUDIO_PREPARE").as_deref() != Ok("1") {
            return None;
        }
        let library = Decoder::library().ok();
        // SAFETY: The audio worker initialized COM and destroys these
        // interfaces before uninitializing. Neither Initialize nor Start
        // is called here. No stream or decoder context is constructed.
        let (enumerator, inactive) = unsafe {
            let enumerator =
                CoCreateInstance::<_, IMMDeviceEnumerator>(&MMDeviceEnumerator, None, CLSCTX_ALL)
                    .ok();
            let inactive = enumerator.as_ref().and_then(|e| {
                let endpoint = e.GetDefaultAudioEndpoint(eRender, eConsole).ok()?;
                endpoint.Activate::<IAudioClient>(CLSCTX_ALL, None).ok()
            });
            (enumerator, inactive)
        };
        Some(Self {
            _library: library,
            _enumerator: enumerator,
            _inactive: inactive,
        })
    }
}

/// Registration and reversion must execute on the same audio worker.
pub(super) struct AudioThread(HANDLE, PhantomData<Rc<()>>);

impl AudioThread {
    pub fn register() -> Option<Self> {
        #[cfg(feature = "qa")]
        if std::env::var("HU_QA_AUDIO_MMCSS").as_deref() == Ok("0") {
            return None;
        }
        let mut index = 0;
        // SAFETY: A local task index and constant terminated task name.
        // The handle is owned only here and reverted on this same thread.
        unsafe { AvSetMmThreadCharacteristicsW(w!("Audio"), &mut index) }
            .ok()
            .map(|h| Self(h, PhantomData))
    }
}

impl Drop for AudioThread {
    fn drop(&mut self) {
        // SAFETY: The guard is !Send, held until the endpoint has stopped.
        let _ = unsafe { AvRevertMmThreadCharacteristics(self.0) };
    }
}
