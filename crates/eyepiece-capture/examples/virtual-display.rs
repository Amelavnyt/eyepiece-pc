//! Diagnostic: plug in the virtual display (Parsec VDD), capture it and report the frame rate
//! Desktop Duplication delivers. Drag a window with moving content onto it (or start a game on
//! it) while it runs; it is unplugged at the end.
//!
//!     cargo run --release -p eyepiece-capture --example virtual-display -- [seconds] [hz]
//!     cargo run --release -p eyepiece-capture --example virtual-display -- --setup [hz]   (administrator)

#[cfg(windows)]
fn main() {
    use eyepiece_capture::vdd;
    use eyepiece_capture::Capture;
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.first().map(String::as_str) == Some("--setup") {
        let hz = args.get(1).map_or(100, |s| s.parse().expect("hz"));
        match vdd::register_custom_mode(1920, 1080, hz) {
            Ok(()) => println!("1920x1080 at {hz} Hz registered, adapter restarted"),
            Err(e) => {
                eprintln!("{e}");
                std::process::exit(1);
            }
        }
        return;
    }
    let seconds: f64 = args.first().map_or(10.0, |s| s.parse().expect("seconds"));
    let hz: u32 = args.get(1).map_or(100, |s| s.parse().expect("hz"));
    let t0 = std::time::Instant::now();
    let mut capture = match vdd::VirtualCapture::open(1920, 1080, hz, hz as f64, "auto".parse().unwrap()) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("{e}");
            std::process::exit(1);
        }
    };
    println!("{} (ready after {:.1} s)", capture.describe(), t0.elapsed().as_secs_f64());
    let start = std::time::Instant::now();
    let (mut frames, mut last_t, mut gaps) = (0u32, None::<u64>, Vec::new());
    let mut size = (0, 0);
    while start.elapsed().as_secs_f64() < seconds {
        let Some(frame) = capture.next_frame(frames == 0).expect("capture") else { continue };
        size = frame.size();
        if let Some(t) = last_t {
            gaps.push((frame.t_us - t) as f64 / 1000.0);
        }
        last_t = Some(frame.t_us);
        frames += 1;
    }
    gaps.sort_by(f64::total_cmp);
    let pct = |q: f64| gaps.get(((gaps.len() as f64 * q) as usize).min(gaps.len().saturating_sub(1))).copied().unwrap_or(f64::NAN);
    println!(
        "{frames} frames of {}x{} in {seconds} s = {:.1} fps; frame interval p50 {:.2} ms, p95 {:.2} ms, max {:.2} ms",
        size.0,
        size.1,
        frames as f64 / seconds,
        pct(0.5),
        pct(0.95),
        gaps.last().copied().unwrap_or(f64::NAN)
    );
}

#[cfg(not(windows))]
fn main() {
    eprintln!("Windows only");
}
