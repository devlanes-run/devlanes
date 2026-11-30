//! Times each H.264 encoder of this machine on pictures captured from a
//! real window (the fixture with `--animate`, a grid with a moving band) at
//! 1920x1080 and 2560x1440, and at 3840x2160 made by repeating the 1440p
//! pictures, which a 1440p screen cannot show whole: wall time per frame
//! and the process's CPU time per frame, one encoder at a time, as the
//! `h264_timing` example of `devlanes-gui-codec` measures generated
//! pictures. It opens a window on this desktop without taking the focus and
//! sends no input. Run it in release from the workspace root:
//!
//! ```sh
//! cargo build --release -p devlanes-gui-fixture
//! cargo run --release -p devlanes-gui-host-windows --example encoder_timing
//! ```

#[cfg(windows)]
#[tokio::main(flavor = "multi_thread", worker_threads = 2)]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    use std::sync::{Arc, Mutex};
    use std::time::{Duration, Instant};

    use devlanes_gui_codec::{EncodeParams, Frame, h264};
    use devlanes_gui_host::conformance::AppDriver;
    use devlanes_gui_host::conformance::fixture::FixtureApp;
    use devlanes_sys_windows::capture::{CaptureDevice, WindowCapture};
    use devlanes_sys_windows::desktop;

    /// Frames each encoder encodes per size.
    const FRAMES: usize = 60;
    /// Pictures captured per size.
    const PICTURES: usize = 8;

    let cpu = || -> Option<Duration> {
        let pid = std::process::id();
        let start = devlanes_sys_windows::proc::start_time(pid).ok()??;
        let usage = devlanes_sys_windows::usage::process_usage(pid, start).ok()??;
        // In 100 ns units.
        Some(Duration::from_nanos(usage.cpu_time * 100))
    };
    desktop::per_monitor_dpi();
    let fixture = std::env::current_exe()?
        .parent()
        .and_then(std::path::Path::parent)
        .ok_or("no target directory")?
        .join("devlanes-gui-fixture.exe");
    let mut app = FixtureApp::start(
        &fixture,
        &["--inactive", "--animate", "--size", "1920x1080"],
        &[],
    )
    .await?;
    let pid = app.pid().ok_or("the app exited")?;
    let title = app.first_title();
    let window = desktop::top_level_windows()
        .into_iter()
        .filter(|(_, owner)| *owner == pid)
        .map(|(window, _)| window)
        .find(|window| desktop::facts(*window).is_some_and(|f| f.title == title))
        .ok_or("the fixture's window is not there")?;
    let device = Arc::new(CaptureDevice::new()?);
    let mut sets: Vec<(String, Vec<Frame>)> = Vec::new();
    for (width, height) in [(1920_u32, 1080_u32), (2560, 1440)] {
        let outer = desktop::window_rect(window)?;
        let visible = desktop::frame_bounds(window)?;
        desktop::resize(
            window,
            width + outer.width() - visible.width(),
            height + outer.height() - visible.height(),
        )?;
        tokio::time::sleep(Duration::from_millis(500)).await;
        let caught: Arc<Mutex<Vec<Frame>>> = Arc::default();
        let sink = caught.clone();
        let interval = Duration::from_millis(16);
        let capture = WindowCapture::start(&device, window.raw(), interval, move |image| {
            if image.width == width && image.height == height {
                let mut caught = sink
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                if caught.len() < PICTURES
                    && let Ok(frame) = Frame::packed(image.width, image.height, image.pixels)
                {
                    caught.push(frame);
                }
            }
        })?;
        let deadline = Instant::now() + Duration::from_secs(10);
        while caught.lock().map(|c| c.len()).unwrap_or(0) < PICTURES && Instant::now() < deadline {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        drop(capture);
        let frames = std::mem::take(
            &mut *caught
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner),
        );
        println!("captured {} pictures at {width}x{height}", frames.len());
        sets.push((format!("{width}x{height}"), frames));
    }
    app.stop().await;
    // 4K from the 1440p pictures, repeated across and down.
    let tiled: Vec<Frame> = sets[1]
        .1
        .iter()
        .filter_map(|small| {
            let (width, height) = (3840_usize, 2160_usize);
            let mut pixels = vec![0_u8; width * height * 4];
            for y in 0..height {
                let source = small.row((y % small.height() as usize) as u32)?;
                for x in 0..width {
                    let from = (x % small.width() as usize) * 4;
                    pixels[(y * width + x) * 4..][..4].copy_from_slice(&source[from..from + 4]);
                }
            }
            Frame::packed(3840, 2160, pixels).ok()
        })
        .collect();
    sets.push(("3840x2160".to_owned(), tiled));

    let found = h264();
    let params = EncodeParams {
        bitrate_bps: 8_000_000,
        frame_interval: Duration::from_millis(16),
        quality: 60,
        keyframe: false,
        refine: false,
    };
    for (size, pictures) in &sets {
        if pictures.is_empty() {
            println!("{size}: no pictures");
            continue;
        }
        for backend in &found.encoders {
            let kind = if backend.offer().hardware {
                "hardware"
            } else {
                "software"
            };
            let (width, height) = (pictures[0].width(), pictures[0].height());
            if !backend.fits(width, height) {
                println!("{size} {kind}: too large for this encoder");
                continue;
            }
            let mut encoder = backend.encoder()?;
            let before = cpu();
            let start = Instant::now();
            let mut bytes = 0;
            for i in 0..FRAMES {
                if let Some(encoded) = encoder.encode(&pictures[i % pictures.len()], &params)? {
                    bytes += encoded.payload.len();
                }
            }
            let wall = start.elapsed().as_secs_f64() * 1000.0 / FRAMES as f64;
            let spent = before
                .zip(cpu())
                .map(|(before, after)| (after - before).as_secs_f64() * 1000.0 / FRAMES as f64);
            println!(
                "{size} {kind}: wall {wall:.2} ms/frame, CPU {} per frame, {} KB/frame",
                spent.map_or_else(|| "n/a".to_owned(), |ms| format!("{ms:.2} ms")),
                bytes / FRAMES / 1024
            );
        }
    }
    Ok(())
}

#[cfg(not(windows))]
fn main() {}
