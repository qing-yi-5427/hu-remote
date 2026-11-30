use ard_core::{Authentication, ConnectionOptions, Event, Frame, Session, connect};
use std::io::{self, BufRead};
use std::time::{Duration, Instant};

type Failure = Box<dyn std::error::Error>;
type Color = [u8; 3];

fn color(frame: &Frame, x: usize, y: usize) -> Color {
    let offset = (y * usize::from(frame.width) + x) * 4;
    let bgr = &frame.bgra[offset..offset + 3];
    [bgr[2], bgr[1], bgr[0]]
}

fn difference(left: Color, right: Color) -> u32 {
    left.into_iter()
        .zip(right)
        .map(|(a, b)| u32::from(a.abs_diff(b)))
        .sum()
}

#[derive(Clone, Copy, Debug)]
struct Panel {
    left: usize,
    top: usize,
}

impl Panel {
    fn point(self, x: usize, y: usize) -> (usize, usize) {
        (self.left + x, self.top + y)
    }
}

fn locate(frame: &Frame) -> Option<Panel> {
    let width = usize::from(frame.width);
    let height = usize::from(frame.height);
    let mut bar = (0, 0, 0);
    for y in (0..height).step_by(8) {
        let mut run = None;
        for x in (0..=width).step_by(8) {
            if x < width && difference(color(frame, x, y), [143, 243, 217]) < 40 {
                run.get_or_insert(x);
            } else if let Some(first) = run.take() {
                if x - first > bar.1 - bar.0 {
                    bar = (first, x, y);
                }
            }
        }
    }
    let (left, right, top) = bar;
    if right - left < width / 10 {
        return None;
    }
    let mut bottom = top;
    for y in (top..height).step_by(8) {
        let purple = (left + 16..right - 16)
            .step_by(8)
            .filter(|x| difference(color(frame, *x, y), [107, 81, 146]) < 30)
            .count();
        if purple * 80 > (right - left) * 7 {
            bottom = y;
        }
    }
    (bottom - top > 560 && right - left > 970).then_some(Panel { left, top })
}

fn next_frame(session: &Session, timeout: Duration) -> Result<Option<Frame>, Failure> {
    let deadline = Instant::now() + timeout;
    while let Some(left) = deadline.checked_duration_since(Instant::now()) {
        match session.events.recv_timeout(left) {
            Ok(Event::FrameReady) => {
                if let Some(frame) = session.control.take_frame() {
                    return Ok(Some(frame));
                }
            }
            Ok(Event::Disconnected(reason)) => return Err(reason.into()),
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => break,
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
                return Err("Native event queue closed".into());
            }
            Ok(_) => {}
        }
    }
    Ok(None)
}

fn send_key(session: &Session, key: u32) -> Result<(), Failure> {
    session.control.key(key, true)?;
    session.control.key(key, false)?;
    Ok(())
}

fn click(session: &Session, x: usize, y: usize) -> Result<(), Failure> {
    session.control.pointer(x as u16, y as u16, 0)?;
    std::thread::sleep(Duration::from_millis(16));
    session.control.pointer(x as u16, y as u16, 1)?;
    std::thread::sleep(Duration::from_millis(16));
    session.control.pointer(x as u16, y as u16, 0)?;
    Ok(())
}

fn measure_echo(
    session: &Session,
    panel: Panel,
    mut previous: Color,
    mouse: bool,
) -> Result<(Vec<u128>, Color), Failure> {
    let mut timings = Vec::new();
    let (marker_x, marker_y) = panel.point(760, 264);
    for sample in 0..12 {
        let started = Instant::now();
        if mouse {
            click(session, marker_x, marker_y)?;
        } else {
            send_key(
                session,
                u32::from(if sample % 2 == 0 { b'a' } else { b'b' }),
            )?;
        }
        let mut seen = false;
        while let Some(remaining) = Duration::from_millis(2500).checked_sub(started.elapsed()) {
            let Some(frame) = next_frame(session, remaining)? else {
                break;
            };
            let rgb = color(&frame, marker_x, marker_y);
            session.control.recycle_frame(frame);
            if difference(previous, rgb) > 75 {
                timings.push(started.elapsed().as_millis());
                seen = true;
                previous = rgb;
                break;
            }
        }
        if !seen {
            break;
        }
        std::thread::sleep(Duration::from_millis(75));
    }
    Ok((timings, previous))
}

fn checker_contrast(frame: &Frame, panel: Panel) -> [u8; 4] {
    std::array::from_fn(|band| {
        let from = panel.left + 55 + band * 128;
        let mut intensities: Vec<_> = (from..from + 64)
            .map(|x| {
                let [r, g, b] = color(frame, x, panel.top + 91);
                ((u16::from(r) + u16::from(g) + u16::from(b)) / 3) as u8
            })
            .collect();
        intensities.sort_unstable();
        intensities[57] - intensities[6]
    })
}

fn measure_motion(session: &Session, panel: Panel) -> Result<(), Failure> {
    let prior_stats = session.control.stats();
    send_key(session, b'm'.into())?;
    let started = Instant::now();
    let duration = Duration::from_secs(8);
    let mut transitions = Vec::new();
    let mut previous = None;
    println!("{{\"motionStart\":true}}");
    while let Some(remaining) = duration.checked_sub(started.elapsed()) {
        let Some(frame) = next_frame(session, remaining)? else {
            break;
        };
        let mut sequence = 0;
        for bit in 0..8 {
            let (x, y) = panel.point(67 + bit * 80, 448);
            let intensity: u32 = color(&frame, x, y).into_iter().map(u32::from).sum();
            if intensity > 440 {
                sequence |= 1 << bit;
            }
        }
        session.control.recycle_frame(frame);
        let elapsed = started.elapsed().as_millis();
        if previous != Some(sequence) {
            if elapsed > 1000 {
                transitions.push((elapsed, sequence));
            }
            previous = Some(sequence);
        }
    }
    send_key(session, b'm'.into())?;
    let stats = session.control.stats();
    let prior_framebuffer = prior_stats.framebuffer;
    let framebuffer = stats.framebuffer;
    let points: Vec<_> = transitions
        .iter()
        .map(|(ms, sequence)| format!("[{ms},{sequence}]"))
        .collect();
    println!(
        "{{\"motion\":[{}],\"receivedBytes\":{},\"decodedUpdates\":{},\"coalescedFrames\":{}}}",
        points.join(","),
        stats.received_bytes - prior_stats.received_bytes,
        stats.decoded_updates - prior_stats.decoded_updates,
        stats.coalesced_frames - prior_stats.coalesced_frames
    );
    println!(
        concat!(
            "{{\"framebufferDecode\":{{\"rawRectangles\":{},\"zlibRectangles\":{},\"zrleRectangles\":{},",
            "\"reducedColorRectangles\":{},\"otherRectangles\":{},\"pixels\":{},\"compressedBytes\":{},\"decodeMicros\":{},\"snapshotMicros\":{}}}}}"
        ),
        framebuffer.raw_rectangles - prior_framebuffer.raw_rectangles,
        framebuffer.zlib_rectangles - prior_framebuffer.zlib_rectangles,
        framebuffer.zrle_rectangles - prior_framebuffer.zrle_rectangles,
        framebuffer.reduced_color_rectangles - prior_framebuffer.reduced_color_rectangles,
        framebuffer.other_rectangles - prior_framebuffer.other_rectangles,
        framebuffer.pixels - prior_framebuffer.pixels,
        framebuffer.compressed_bytes - prior_framebuffer.compressed_bytes,
        framebuffer.decode_micros - prior_framebuffer.decode_micros,
        stats.snapshot_micros - prior_stats.snapshot_micros,
    );
    Ok(())
}

fn run() -> Result<(), Failure> {
    let mut input = io::stdin().lock().lines();
    let mut read = || {
        input
            .next()
            .ok_or(io::Error::from(io::ErrorKind::UnexpectedEof))?
    };
    let mode = read()?;
    let host = read()?;
    let port = read()?.parse()?;
    let username = read()?;
    let password = read()?;
    let started = Instant::now();
    let session = connect(ConnectionOptions {
        host,
        port,
        auth: Authentication::MacAccount { username, password },
    })?;
    println!("{{\"authenticatedMs\":{}}}", started.elapsed().as_millis());
    let first =
        next_frame(&session, Duration::from_secs(10))?.ok_or("No native framebuffer arrived")?;
    println!(
        "{{\"firstFrameMs\":{},\"framebuffer\":[{},{}]}}",
        started.elapsed().as_millis(),
        first.width,
        first.height
    );
    if mode == "visual" {
        let mut frame = first;
        let locate_until = Instant::now() + Duration::from_secs(10);
        let panel = loop {
            if let Some(panel) = locate(&frame) {
                break panel;
            }
            let remaining = locate_until
                .checked_duration_since(Instant::now())
                .ok_or("No visual fixture visible")?;
            frame = next_frame(&session, remaining)?.ok_or("No visual fixture visible")?;
        };
        let (x, y) = panel.point(760, 264);
        let mut previous = color(&frame, x, y);
        println!(
            "{{\"checkerStripeLumaContrast\":{:?}}}",
            checker_contrast(&frame, panel)
        );
        session.control.recycle_frame(frame);
        click(&session, x, y)?;
        let until_focused = Instant::now() + Duration::from_millis(750);
        while let Some(remaining) = until_focused.checked_duration_since(Instant::now()) {
            let Some(frame) = next_frame(&session, remaining)? else {
                break;
            };
            previous = color(&frame, x, y);
            session.control.recycle_frame(frame);
        }
        let (keys, previous) = measure_echo(&session, panel, previous, false)?;
        println!("{{\"keysMs\":{keys:?}}}");
        measure_motion(&session, panel)?;
        let (mouse, _) = measure_echo(&session, panel, previous, true)?;
        println!("{{\"clicksMs\":{mouse:?}}}");
        session.control.key(0xffeb, true)?;
        send_key(&session, b'w'.into())?;
        session.control.key(0xffeb, false)?;
        std::thread::sleep(Duration::from_millis(200));
    }
    session.control.disconnect();
    Ok(())
}

fn main() {
    if let Err(error) = run() {
        eprintln!("Native probe failed: {error}");
        std::process::exit(1);
    }
}
