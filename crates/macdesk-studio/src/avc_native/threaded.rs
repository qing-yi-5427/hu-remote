//! Isolated finite-fixture probe. Never enabled by the live player. The
//! upstream thread option changes the context array and must precede
//! Initialize. Retain input and output descriptors until all workers exit.
use super::Report;
use openh264_sys2::{
    DECODER_OPTION_END_OF_STREAM, DECODER_OPTION_NUM_OF_FRAMES_REMAINING_IN_BUFFER,
    DECODER_OPTION_NUM_OF_THREADS, DECODER_OPTION_TRACE_LEVEL, DECODING_STATE, ISVCDecoder,
    ISVCDecoderVtbl, SBufferInfo, SDecodingParam, source::APILoader,
};
use std::ptr;

struct Submission {
    bytes: Box<[u8]>,
    planes: [*mut u8; 3],
    info: SBufferInfo,
}

pub(in crate::avc_native) struct Pool {
    decoder: *mut ISVCDecoder,
    api: ISVCDecoderVtbl,
    jobs: Vec<Submission>,
    initialized: bool,
    ended: bool,
}

impl Pool {
    pub fn open(mut workers: i32) -> Report<Self> {
        if !(2..=3).contains(&workers) {
            return Err("invalid OpenH264 QA worker count");
        }
        let mut raw = ptr::null_mut();
        // SAFETY: The statically linked source implementation creates its
        // own vtable. Pool alone owns the instance through uninitialization.
        unsafe {
            if APILoader::WelsCreateDecoder(&mut raw) != 0 || raw.is_null() {
                return Err("OpenH264 QA allocation");
            }
            let mut pool = Self {
                decoder: raw,
                api: **raw,
                jobs: Vec::with_capacity(32),
                initialized: false,
                ended: false,
            };
            let set = pool.api.SetOption.unwrap();
            let mut quiet = 0i32;
            if set(raw, DECODER_OPTION_TRACE_LEVEL, (&raw mut quiet).cast()) != 0
                || set(
                    raw,
                    DECODER_OPTION_NUM_OF_THREADS,
                    (&raw mut workers).cast(),
                ) != 0
                || pool.api.Initialize.unwrap()(raw, &SDecodingParam::default()) != 0
            {
                return Err("OpenH264 QA worker setup");
            }
            pool.initialized = true;
            let mut count = 0i32;
            if pool.api.GetOption.unwrap()(
                raw,
                DECODER_OPTION_NUM_OF_THREADS,
                (&raw mut count).cast(),
            ) != 0
                || count != workers
            {
                return Err("unexpected OpenH264 worker count");
            }
            eprintln!("OpenH264 QA workers={count}");
            Ok(pool)
        }
    }

    pub fn receive(
        &mut self,
        input: Option<(i64, &[u8])>,
        planes: &mut [*mut u8; 3],
        info: &mut SBufferInfo,
    ) -> Report<DECODING_STATE> {
        // SAFETY: Every test access unit is complete. The vector is reserved
        // before any submission and may never grow. Reorder output is used
        // synchronously, before another input or destructor can recycle it.
        unsafe {
            if let Some((token, bytes)) = input {
                if self.ended || self.jobs.len() == self.jobs.capacity() || bytes.len() > 8 << 20 {
                    return Err("excess OpenH264 QA input");
                }
                self.jobs.push(Submission {
                    bytes: bytes.into(),
                    planes: [ptr::null_mut(); 3],
                    info: SBufferInfo {
                        uiInBsTimeStamp: token as u64,
                        ..Default::default()
                    },
                });
                let job = self.jobs.last_mut().unwrap();
                let status = self.api.DecodeFrameNoDelay.unwrap()(
                    self.decoder,
                    job.bytes.as_ptr(),
                    job.bytes.len() as i32,
                    job.planes.as_mut_ptr(),
                    &mut job.info,
                );
                *info = job.info;
                *planes = job.planes;
                Ok(status)
            } else {
                if !self.ended {
                    self.ended = true;
                    let mut end = 1i32;
                    let mut remaining = 0i32;
                    if self.api.SetOption.unwrap()(
                        self.decoder,
                        DECODER_OPTION_END_OF_STREAM,
                        (&raw mut end).cast(),
                    ) != 0
                        || self.api.GetOption.unwrap()(
                            self.decoder,
                            DECODER_OPTION_NUM_OF_FRAMES_REMAINING_IN_BUFFER,
                            (&raw mut remaining).cast(),
                        ) != 0
                    {
                        return Err("OpenH264 QA worker drain");
                    }
                    eprintln!("OpenH264 QA EOS-only output count={remaining}");
                }
                Ok(self.api.FlushFrame.unwrap()(
                    self.decoder,
                    planes.as_mut_ptr(),
                    info,
                ))
            }
        }
    }
}

impl Drop for Pool {
    fn drop(&mut self) {
        // SAFETY: Join internal contexts before releasing the descriptors.
        unsafe {
            if self.initialized {
                self.api.Uninitialize.unwrap()(self.decoder);
            }
            APILoader::WelsDestroyDecoder(self.decoder);
        }
    }
}
