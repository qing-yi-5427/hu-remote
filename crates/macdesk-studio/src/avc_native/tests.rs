use super::*;

#[path = "profiles.rs"]
mod profiles;
use windows_core::Interface;

use crate::native_video::GpuDecoder;
use ard_core::hp_media::{AssemblyGate, CaptureQueue, MediaStamp};
use std::{
    env,
    ffi::c_void,
    fs,
    io::{Read, Seek, SeekFrom},
    path::Path,
    ptr,
    time::Instant,
};
use windows::Win32::Graphics::Dxgi::{CreateDXGIFactory1, IDXGIAdapter, IDXGIFactory1};
use windows_sys::Win32::{
    System::Threading::GetCurrentThreadId,
    UI::WindowsAndMessaging::{
        CreateWindowExW, DestroyWindow, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_POPUP, WS_VISIBLE,
    },
};
use windows_sys::core::w;

#[link(name = "user32")]
unsafe extern "system" {
    fn GetThreadDesktop(thread: u32) -> *mut c_void;
    fn GetUserObjectInformationW(
        object: *mut c_void,
        index: i32,
        info: *mut c_void,
        len: u32,
        needed: *mut u32,
    ) -> i32;
}

pub(crate) struct Window(pub(crate) *mut c_void);

impl Window {
    pub(crate) fn new() -> Self {
        let expected = env::var("HU_QA_AVC_DESKTOP").expect("use qa/native/avc/run.py");
        assert!(expected.starts_with("HuAvcTest_"));
        let mut name = [0u16; 128];
        let mut length = 0;
        // SAFETY: Only create a test window when the OS confirms this thread
        // is attached to the private desktop created by the launcher.
        unsafe {
            let desktop = GetThreadDesktop(GetCurrentThreadId());
            assert!(!desktop.is_null());
            assert_ne!(
                GetUserObjectInformationW(
                    desktop,
                    2,
                    name.as_mut_ptr().cast(),
                    size_of_val(&name) as u32,
                    &mut length
                ),
                0
            );
            let end = name.iter().position(|x| *x == 0).unwrap();
            assert_eq!(String::from_utf16_lossy(&name[..end]), expected);
            let hwnd = CreateWindowExW(
                WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW,
                w!("STATIC"),
                w!("Hu AVC QA"),
                WS_POPUP | WS_VISIBLE,
                0,
                0,
                960,
                540,
                ptr::null_mut(),
                ptr::null_mut(),
                ptr::null_mut(),
                ptr::null(),
            );
            assert!(!hwnd.is_null());
            Self(hwnd)
        }
    }
}

impl Drop for Window {
    fn drop(&mut self) {
        // SAFETY: The test owns the window and releases its media first.
        unsafe {
            DestroyWindow(self.0);
        }
    }
}

fn adapter() -> Option<IDXGIAdapter> {
    let requested = env::var("HU_QA_AVC_ADAPTER").unwrap().to_lowercase();
    if requested.is_empty() {
        return None;
    }
    // SAFETY: Enumerate adapters through a thread-local DXGI factory.
    unsafe {
        let factory: IDXGIFactory1 = CreateDXGIFactory1().unwrap();
        for index in 0..32 {
            let Ok(candidate) = factory.EnumAdapters1(index) else {
                break;
            };
            let desc = candidate.GetDesc1().unwrap();
            let name = String::from_utf16_lossy(&desc.Description)
                .trim_end_matches('\0')
                .to_string();
            if name.to_lowercase().contains(&requested) {
                eprintln!("requested adapter {name} vendor={:04x}", desc.VendorId);
                return Some(candidate.cast().unwrap());
            }
        }
    }
    panic!("requested adapter not found");
}

enum TestDecoder {
    Direct(Box<AvcDecoder>),
    Nvidia(Box<GpuDecoder>),
}

macro_rules! call {
    ($decoder:expr,$method:ident($($arg:expr),*)) => {
        match &mut $decoder {
            TestDecoder::Direct(d) => d.$method($($arg),*),
            TestDecoder::Nvidia(d) => d.$method($($arg),*),
        }
    }
}

#[path = "recovery.rs"]
mod recovery;

impl TestDecoder {
    fn name(&self) -> &'static str {
        match self {
            Self::Direct(d) => d.backend(),
            Self::Nvidia(_) => "nvdec",
        }
    }
}

fn verify_pixels(actual: &[u8], expected: &[u8]) {
    if actual == expected {
        return;
    }
    assert_eq!(actual.len(), expected.len());
    let mismatch = actual.iter().zip(expected).filter(|(a, b)| a != b).count();
    let worst = actual
        .iter()
        .zip(expected)
        .map(|(a, b)| a.abs_diff(*b))
        .max()
        .unwrap();
    assert_eq!(mismatch, 0, "decoded YUV mismatch, worst={worst}");
}

fn run_fixture(path: &Path, mode: &str, adapter: Option<&IDXGIAdapter>) {
    let file = fs::read(path).unwrap();
    let word = |i| u16::from_be_bytes([file[i], file[i + 1]]);
    let (width, rows, stripes, height, frames) =
        (word(0), word(2), word(4) as u8, word(6), word(8));
    let hevc = env::var("HU_QA_AVC_HEVC").as_deref() == Ok("1");
    let codec = if hevc {
        VideoCodec::Hevc
    } else {
        VideoCodec::H264
    };
    let size = usize::from(width) * usize::from(rows) * 3;
    let (expected, mut data) = file[10..].split_at(if hevc { size } else { size / 2 });
    let apple = env::var("HU_QA_AVC_APPLE").as_deref() == Ok("1");
    let ordered = env::var("HU_QA_AVC_ORDERED").as_deref() == Ok("1");
    let workers = env::var("HU_QA_AVC_WORKERS").is_ok_and(|value| value != "0");
    let pixels_path = path.with_extension("yuv");
    let mut oracle = pixels_path
        .exists()
        .then(|| fs::File::open(pixels_path).unwrap());
    let mut verified = 0;
    let mut total_outputs = 0;
    let mut tail = 0;
    let mut max_pending = 0;
    let mut stream = StreamConfig {
        generation: 42,
        codec,
        initial: true,
        ..Default::default()
    };
    stream.answer.video.width = width;
    stream.answer.video.height = height;
    stream.answer.video.stripes = stripes;
    let window = Window::new();
    let surface = VideoSurface::new(window.0 as isize).unwrap();
    let switch = env::var("HU_QA_DISPLAY_SWITCH").as_deref() == Ok("1");
    if env::var("HU_QA_AVC_RECOVER").is_ok_and(|s| s != "0") {
        recovery::verify(
            &surface,
            stream,
            mode,
            adapter,
            data,
            oracle.as_mut().unwrap(),
            expected.len(),
        );
    }
    let mut d = TestDecoder::open(&surface, stream, mode, adapter, switch);
    let fallback = env::var("HU_QA_MF_FALLBACK").as_deref() == Ok("1");
    if fallback {
        let TestDecoder::Direct(d) = &mut d else {
            panic!("need MF")
        };
        let Engine::Hardware(hw) = &mut d.engine else {
            panic!("MF unavailable")
        };
        hw.reject_token = Some(5);
    }
    let mut queue = CaptureQueue::<Layer>::new(stream).unwrap();
    let start = Instant::now();
    let gate = AssemblyGate::new(start);
    let mut presented = 0;
    let mut durations = Vec::new();
    let mut count = 0;
    for frame in 0..=frames {
        let eos = frame == frames;
        let mut batch = Vec::new();
        for stripe in 0..if eos { 0 } else { stripes } {
            let length = u32::from_be_bytes(data[..4].try_into().unwrap()) as usize;
            let (unit, rest) = data[4..].split_at(length);
            data = rest;
            let first = Instant::now();
            let picture = VideoPicture {
                generation: 42,
                codec,
                don: count,
                frame,
                stripe,
                timestamp: u32::from(frame) * 400,
                key: count == 0 || (apple && frame == 0),
                random_access: count == 0,
                data: unit.to_vec(),
                first_at: first,
                stamp: MediaStamp::arrival(first),
                assembly: gate.clone(),
            };
            queue.submit(&picture).unwrap();
            batch.push(picture);
            count += 1;
        }
        let before = Instant::now();
        if eos {
            if let TestDecoder::Direct(decoder) = &mut d {
                let flow = &mut decoder.flow;
                tail = flow.pending.len();
                if !workers && (!apple || ordered && mode == "hardware") {
                    assert_eq!(tail, 0, "unexpected pending pictures before EOS");
                }
                if tail != 0 {
                    // Measure any buffered tail separately; a finite clip has
                    // a known end. This does not imply idle live-stream output.
                    flow.collect();
                    match &mut decoder.engine {
                        Engine::Hardware(hw) => hw.finish_clip(flow).unwrap(),
                        Engine::Software(sw) => sw.finish_clip(flow).unwrap(),
                        Engine::Hevc(_) => panic!("delayed HEVC output"),
                    }
                    assert!(flow.pending.is_empty());
                }
            }
        } else {
            call!(d, decode(&batch)).unwrap();
            if let TestDecoder::Direct(decoder) = &d {
                max_pending = max_pending.max(decoder.flow.pending.len());
                assert!(max_pending <= MAX_STARTUP_PICTURES);
            }
        }
        while let Some(output) = call!(d, next_output()) {
            let Output::Frame {
                don,
                width: actual_width,
                height: actual_rows,
                layer,
            } = output
            else {
                panic!("unexpected reference-only picture");
            };
            assert_eq!((actual_width, actual_rows), (width.into(), rows.into()));
            assert_eq!(
                don, total_outputs,
                "synthetic input has monotonic POC and no B frames"
            );
            total_outputs += 1;
            if oracle.is_some() || don == 0 {
                let pixels = d.pixels(layer.token);
                if let Some(oracle) = &mut oracle {
                    let mut packed = vec![0u8; expected.len()];
                    oracle
                        .seek(SeekFrom::Start(don * expected.len() as u64))
                        .unwrap();
                    oracle.read_exact(&mut packed).unwrap();
                    verify_pixels(&pixels, &packed);
                } else {
                    verify_pixels(&pixels, expected);
                }
                verified += 1;
                if don == 0
                    && let TestDecoder::Direct(decoder) = &d
                {
                    decoder
                        .flow
                        .target
                        .check_planar_color(layer.token, expected);
                }
            }
            queue
                .decoded(don, actual_width, actual_rows, layer, Instant::now())
                .unwrap();
        }
        while let Some(mut capture) = queue.poll(Instant::now()) {
            assert!(capture.complete);
            call!(d, commit(capture.stripe_height, &mut capture.stripes)).unwrap();
            if presented == 0 {
                assert!(call!(d, place(Some(&Position::full(960, 540)))).unwrap());
                call!(d, sample(0, 0));
                let mut cursor = Vec::new();
                let deadline = Instant::now() + std::time::Duration::from_secs(1);
                while !call!(d, luma(&mut cursor)) {
                    assert!(Instant::now() < deadline, "cursor readback unavailable");
                    std::thread::sleep(std::time::Duration::from_millis(1));
                }
                let luma: Vec<_> = expected
                    .chunks_exact(usize::from(width))
                    .take(64)
                    .flat_map(|line| &line[..64])
                    .copied()
                    .collect();
                verify_pixels(&cursor, &luma);
                if switch {
                    match &mut d {
                        TestDecoder::Nvidia(decoder) => decoder.check_display_switch(),
                        TestDecoder::Direct(decoder) => decoder.flow.target.check_display_switch(),
                    }
                }
            }
            assert!(queue.acknowledge(capture.source, Instant::now()));
            presented += 1;
        }
        if frame > 0 && !eos {
            durations.push(before.elapsed());
        }
    }
    assert!(data.is_empty());
    assert_eq!(total_outputs, count);
    if oracle.is_some() {
        assert_eq!(verified, count);
    }
    eprintln!(
        "outputs={total_outputs} pixel_checks={verified} max_pending={max_pending} before_eos={tail}"
    );
    durations.sort_unstable();
    let p = |n: usize| durations[(durations.len() * n).div_ceil(100) - 1].as_secs_f64() * 1000.0;
    eprintln!(
        "{} {codec:?} {width}x{height} stripes={stripes} presented={presented}/{frames} p50={:.3} p95={:.3} p99={:.3} ms",
        d.name(),
        p(50),
        p(95),
        p(99)
    );
    assert_eq!(presented, frames);
    if fallback {
        assert_eq!(d.name(), "openh264-d3d11");
    } else if mode == "hardware" {
        assert_eq!(d.name(), "mf-d3d11");
    }
    assert!(!call!(d, place(None)).unwrap());
    assert!(!surface.window.has_attached_video());
    assert!(call!(d, freeze()).unwrap().is_none());
    if env::var("HU_QA_AVC_RECOVER").is_ok_and(|s| s != "0") {
        let position = Position::full(960, 540);
        assert!(call!(d, place(Some(&position))).unwrap());
        let mut still = call!(d, freeze()).unwrap().unwrap();
        drop(d);
        assert!(surface.window.has_attached_video());
        assert!(still.place(Some(&position)).unwrap());
        surface.revoke();
        assert!(!still.place(Some(&position)).unwrap());
        drop(still);
        assert!(!surface.window.has_attached_video());
    } else {
        surface.revoke();
    }
}

#[test]
#[ignore = "requires private Windows desktop launcher qa/native/avc/run.py"]
fn private_desktop() {
    let adapter = adapter();
    let mode = env::var("HU_QA_AVC_MODE").unwrap();
    let root = env::var_os("HU_QA_AVC_PATH").unwrap();
    for file in ["cropped.bin", "fullhd.bin", "uhd.bin"] {
        let path = Path::new(&root).join(file);
        if path.is_file() {
            run_fixture(&path, &mode, adapter.as_ref());
        }
    }
}
