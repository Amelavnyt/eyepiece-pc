//! Diagnostic: plug in the virtual display (Parsec VDD), capture it and report the frame rate
//! Desktop Duplication delivers. Drag a window with moving content onto it (or start a game on
//! it) while it runs, or pass --animate: a borderless Direct3D window on it presents with V-Sync,
//! as a fullscreen game would. The display is unplugged at the end.
//!
//!     cargo run --release -p eyepiece-capture --example virtual-display -- [--animate] [seconds] [hz] [capture fps]
//!     cargo run --release -p eyepiece-capture --example virtual-display -- --setup [hz]   (administrator)
//!     cargo run --release -p eyepiece-capture --example virtual-display -- --present X Y W H SECONDS
//!         (only the animated window, e.g. on the display a running eyepiece-pc plugged in)

#[cfg(windows)]
fn main() {
    use eyepiece_capture::vdd;
    use eyepiece_capture::Capture;
    let mut args: Vec<String> = std::env::args().skip(1).collect();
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
    if args.first().map(String::as_str) == Some("--present") {
        let n: Vec<f64> = args[1..].iter().map(|s| s.parse().expect("--present X Y W H SECONDS")).collect();
        let [x, y, w, h, secs] = n[..] else { panic!("--present X Y W H SECONDS") };
        let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let timer = {
            let stop = stop.clone();
            std::thread::spawn(move || {
                std::thread::sleep(std::time::Duration::from_secs_f64(secs));
                stop.store(true, std::sync::atomic::Ordering::Relaxed);
            })
        };
        match present::run(x as i32, y as i32, w as u32, h as u32, &stop) {
            Ok((n, secs)) => println!("presenter: {n} presents in {secs:.1} s = {:.1} per second", n as f64 / secs),
            Err(e) => println!("presenter: {e}"),
        }
        let _ = timer.join();
        return;
    }
    let animate = args.iter().any(|a| a == "--animate");
    args.retain(|a| a != "--animate");
    let seconds: f64 = args.first().map_or(10.0, |s| s.parse().expect("seconds"));
    let hz: u32 = args.get(1).map_or(100, |s| s.parse().expect("hz"));
    // above hz: every frame Desktop Duplication delivers is taken (no decimation)
    let fps: f64 = args.get(2).map_or(hz as f64, |s| s.parse().expect("capture fps"));
    let t0 = std::time::Instant::now();
    let mut capture = match vdd::VirtualCapture::open(1920, 1080, hz, fps, "auto".parse().unwrap()) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("{e}");
            std::process::exit(1);
        }
    };
    println!("{} (ready after {:.1} s)", capture.describe(), t0.elapsed().as_secs_f64());
    let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let presenter = animate.then(|| {
        let (x, y, w, h) = capture.bounds().expect("virtual display bounds");
        let stop = stop.clone();
        std::thread::spawn(move || present::run(x, y, w, h, &stop))
    });
    if animate {
        // let the window appear and settle before measuring
        let settle = std::time::Instant::now();
        while settle.elapsed().as_secs_f64() < 1.5 {
            let _ = capture.next_frame(false);
        }
    }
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
    let elapsed = start.elapsed().as_secs_f64();
    stop.store(true, std::sync::atomic::Ordering::Relaxed);
    if let Some(p) = presenter {
        match p.join().expect("presenter") {
            Ok((n, secs)) => println!("presenter: {n} presents in {secs:.1} s = {:.1} per second", n as f64 / secs),
            Err(e) => println!("presenter: {e}"),
        }
    }
    gaps.sort_by(f64::total_cmp);
    let pct = |q: f64| gaps.get(((gaps.len() as f64 * q) as usize).min(gaps.len().saturating_sub(1))).copied().unwrap_or(f64::NAN);
    println!(
        "{frames} frames of {}x{} in {elapsed:.1} s = {:.1} fps; frame interval p50 {:.2} ms, p95 {:.2} ms, max {:.2} ms",
        size.0,
        size.1,
        frames as f64 / elapsed,
        pct(0.5),
        pct(0.95),
        gaps.last().copied().unwrap_or(f64::NAN)
    );
}

/// A borderless window covering the display that presents a new colour every frame through a
/// flip-model swap chain with V-Sync (Present(1)), as a game in borderless fullscreen does.
#[cfg(windows)]
mod present {
    use std::sync::atomic::{AtomicBool, Ordering};
    use windows::core::{w, Interface};
    use windows::Win32::Foundation::*;
    use windows::Win32::Graphics::Direct3D::D3D_DRIVER_TYPE_HARDWARE;
    use windows::Win32::Graphics::Direct3D11::*;
    use windows::Win32::Graphics::Dxgi::Common::*;
    use windows::Win32::Graphics::Dxgi::*;
    use windows::Win32::UI::WindowsAndMessaging::*;

    extern "system" fn wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
        unsafe { DefWindowProcW(hwnd, msg, wp, lp) }
    }

    pub fn run(x: i32, y: i32, w: u32, h: u32, stop: &AtomicBool) -> Result<(u64, f64), String> {
        let e = |x: windows::core::Error| x.to_string();
        unsafe {
            let class = w!("eyepiece-virtual-display-test");
            let wc = WNDCLASSW { lpfnWndProc: Some(wndproc), lpszClassName: class, ..Default::default() };
            RegisterClassW(&wc);
            let hwnd = CreateWindowExW(WS_EX_TOPMOST, class, w!("virtual display test"), WS_POPUP | WS_VISIBLE,
                x, y, w as i32, h as i32, None, None, None, None).map_err(e)?;
            let (mut device, mut ctx) = (None, None);
            D3D11CreateDevice(None, D3D_DRIVER_TYPE_HARDWARE, HMODULE::default(), D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                None, D3D11_SDK_VERSION, Some(&mut device), None, Some(&mut ctx)).map_err(e)?;
            let (device, ctx): (ID3D11Device, ID3D11DeviceContext) = (device.ok_or("no device")?, ctx.ok_or("no context")?);
            let factory: IDXGIFactory2 = CreateDXGIFactory1().map_err(e)?;
            let desc = DXGI_SWAP_CHAIN_DESC1 {
                Width: w, Height: h, Format: DXGI_FORMAT_B8G8R8A8_UNORM,
                SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                BufferUsage: DXGI_USAGE_RENDER_TARGET_OUTPUT, BufferCount: 2,
                SwapEffect: DXGI_SWAP_EFFECT_FLIP_DISCARD, ..Default::default()
            };
            let chain = factory.CreateSwapChainForHwnd(&device, hwnd, &desc, None, None).map_err(e)?;
            let start = std::time::Instant::now();
            let mut n = 0u64;
            while !stop.load(Ordering::Relaxed) {
                let mut msg = MSG::default();
                while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                    let _ = TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                }
                let buffer: ID3D11Texture2D = chain.GetBuffer(0).map_err(e)?;
                let mut rtv = None;
                device.CreateRenderTargetView(&buffer.cast::<ID3D11Resource>().map_err(e)?, None, Some(&mut rtv)).map_err(e)?;
                let v = (n % 100) as f32 / 100.0;
                ctx.ClearRenderTargetView(&rtv.ok_or("no view")?, &[v, 1.0 - v, 0.5, 1.0]);
                chain.Present(1, DXGI_PRESENT(0)).ok().map_err(e)?;
                n += 1;
            }
            let secs = start.elapsed().as_secs_f64();
            let _ = DestroyWindow(hwnd);
            Ok((n, secs))
        }
    }
}

#[cfg(not(windows))]
fn main() {
    eprintln!("Windows only");
}
