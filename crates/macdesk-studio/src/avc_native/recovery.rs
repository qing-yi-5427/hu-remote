//! Test decoder loss boundaries with synthetic input only. The first GOP is
//! repeated from its IDR, just as recovery from a missing capture must start
//! at the next random-access picture without using a broken reference chain.

use super::*;
use std::time::Duration;

impl TestDecoder {
    pub(super) fn open(
        surface: &VideoSurface,
        stream: StreamConfig,
        mode: &str,
        adapter: Option<&IDXGIAdapter>,
        wide: bool,
    ) -> Self {
        if mode == "nvdec" {
            return Self::Nvidia(Box::new(GpuDecoder::new(surface, stream, wide).unwrap()));
        }
        let hardware = matches!(mode, "hardware" | "auto");
        let warp = mode == "warp";
        let device = graphics::device(adapter, hardware, warp).unwrap();
        if mode == "hevc-cpu" {
            return Self::Direct(Box::new(
                AvcDecoder::hevc_with_device(surface, stream, wide, &device).unwrap(),
            ));
        }
        Self::Direct(Box::new(
            AvcDecoder::with_device(surface, stream, wide, device, hardware, warp).unwrap(),
        ))
    }

    pub(super) fn pixels(&self, token: i64) -> Vec<u8> {
        match self {
            Self::Direct(decoder) => decoder.flow.target.staged_pixels(token),
            Self::Nvidia(decoder) => decoder.staged_pixels(token),
        }
    }
}

pub(super) fn verify(
    surface: &VideoSurface,
    stream: StreamConfig,
    mode: &str,
    adapter: Option<&IDXGIAdapter>,
    mut input: &[u8],
    oracle: &mut fs::File,
    picture_bytes: usize,
) {
    let repetitions: u64 = env::var("HU_QA_AVC_RECOVER").unwrap().parse().unwrap();
    assert!((1..=8).contains(&repetitions));
    let stripes = stream.answer.video.stripes;
    let units: Vec<_> = (0..stripes)
        .map(|_| {
            let len = u32::from_be_bytes(input[..4].try_into().unwrap()) as usize;
            let (data, rest) = input[4..].split_at(len);
            input = rest;
            data
        })
        .collect();
    let mut expected = vec![0u8; picture_bytes];
    let mut stale: Option<Layer> = None;
    let mut base = 0;
    let mut checked = 0;
    let mut longest = Duration::ZERO;
    for attempt in 1..=repetitions {
        let config = StreamConfig {
            generation: attempt,
            ..stream
        };
        let mut d = TestDecoder::open(surface, config, mode, adapter, false);
        let mut queue = CaptureQueue::new(config).unwrap();
        let gate = AssemblyGate::new(Instant::now());
        let picture = |frame: u16, stripe: u8| {
            let first_at = Instant::now();
            VideoPicture {
                generation: attempt,
                codec: stream.codec,
                don: base + u64::from(frame) * u64::from(stripes) + u64::from(stripe),
                frame,
                stripe,
                timestamp: u32::from(frame) * 400,
                key: stripe == 0,
                random_access: stripe == 0,
                data: units[usize::from(stripe)].to_vec(),
                first_at,
                stamp: MediaStamp::arrival(first_at),
                assembly: gate.clone(),
            }
        };
        let mut old = picture(0, 0);
        old.generation -= 1;
        assert!(call!(d, decode(&[old])).is_err());
        for frame in [0, 2] {
            let batch: Vec<_> = (0..stripes).map(|stripe| picture(frame, stripe)).collect();
            for picture in &batch {
                queue.submit(picture).unwrap();
            }
            call!(d, decode(&batch)).unwrap();
            oracle.rewind().unwrap();
            for picture in &batch {
                let Some(Output::Frame {
                    don,
                    width,
                    height,
                    layer,
                }) = call!(d, next_output())
                else {
                    panic!("missing IDR recovery output")
                };
                assert_eq!(don, picture.don);
                // The previous owner has gone away. Even a layer with an
                // identical integer token must not consume the new surface.
                if let Some(previous) = stale.take() {
                    assert_eq!(layer.token, previous.token);
                    let mut rejected = [(0, previous)];
                    assert!(call!(d, commit(height, &mut rejected)).is_err());
                }
                oracle.read_exact(&mut expected).unwrap();
                verify_pixels(&d.pixels(layer.token), &expected);
                checked += 1;
                queue
                    .decoded(don, width, height, layer, Instant::now())
                    .unwrap();
            }
            assert!(call!(d, next_output()).is_none());
            let mut frame = queue.poll(Instant::now()).unwrap();
            assert!(frame.complete);
            call!(d, commit(frame.stripe_height, &mut frame.stripes)).unwrap();
            assert!(queue.acknowledge(frame.source, Instant::now()));
            assert!(call!(d, place(Some(&Position::full(960, 540)))).unwrap());
            assert!(surface.window.has_attached_video());
        }
        if mode == "hardware" {
            assert_eq!(d.name(), "mf-d3d11");
        }
        // Leave an uncommitted access unit outstanding on disconnect.
        let partial = picture(3, 0);
        base = partial.don;
        call!(d, decode(&[partial])).unwrap();
        let Some(Output::Frame { layer, .. }) = call!(d, next_output()) else {
            panic!("missing final layer")
        };
        queue.hold();
        let start = Instant::now();
        drop(d);
        longest = longest.max(start.elapsed());
        assert!(!surface.window.has_attached_video());
        assert_eq!(Rc::strong_count(&layer.owner), 1);
        stale = Some(layer);
    }
    assert_eq!(checked, 2 * repetitions * u64::from(stripes));
    eprintln!("recovery cycles={repetitions} checked={checked} longest_drop={longest:?}");
}
