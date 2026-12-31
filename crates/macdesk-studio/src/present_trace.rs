// Identical QA hook for the v0.3.5 and native GPU workers. Timestamp
// successful DXGI submissions, not scanout. Do not save video or pixels.
#[cfg(feature = "qa")]
impl PerfTrace {
    pub(crate) fn submitted(&self, tokens: [i64; 4]) {
        use std::{
            fs::{File, OpenOptions},
            sync::{Mutex, OnceLock},
        };
        static DEST: OnceLock<Option<Mutex<File>>> = OnceLock::new();
        let Some(dest) = DEST.get_or_init(|| {
            let path = std::env::var_os("HU_QA_PRESENT_LOG")?;
            OpenOptions::new()
                .create(true)
                .append(true)
                .open(path)
                .ok()
                .map(Mutex::new)
        }) else {
            return;
        };

        #[link(name = "kernel32")]
        unsafe extern "system" {
            fn QueryPerformanceCounter(count: *mut i64) -> i32;
        }
        let mut ticks = 0i64;
        // SAFETY: A writable LARGE_INTEGER, no borrowed OS resources.
        if unsafe { QueryPerformanceCounter(&mut ticks) } == 0 {
            return;
        }
        let mut row = [0u8; 40];
        row[..8].copy_from_slice(&ticks.to_le_bytes());
        for (field, token) in row[8..].as_chunks_mut::<8>().0.iter_mut().zip(tokens) {
            field.copy_from_slice(&token.to_le_bytes());
        }
        if let Ok(mut file) = dest.lock() {
            let _ = file.write_all(&row);
        }
    }
}
