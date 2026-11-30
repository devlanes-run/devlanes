//! Measures the frame rate a viewer gets from a window that redraws at the
//! display's pace (the fixture with `--animate`), through the Windows
//! backend and the host core over loopback, for 10 seconds after a 2
//! second ramp. It opens a window on this desktop without taking the focus
//! and sends no input. First it prints how long a 1 ms sleep of the async
//! runtime takes and whether this process is elevated and has a desktop
//! session, which is all `--timer-only` does (no window). Next to the
//! frames the viewer gets it prints the pictures the capture delivered,
//! before the host core paces them, and the display's refresh rate. Run it
//! in release from the workspace root:
//!
//! ```sh
//! cargo build --release -p devlanes-gui-fixture
//! cargo run --release -p devlanes-gui-host-windows --example frame_rate
//! ```

#[cfg(windows)]
#[tokio::main(flavor = "multi_thread", worker_threads = 4)]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    use std::time::{Duration, Instant};

    use devlanes_gui_client::{ClientOptions, Event, connect};
    use devlanes_gui_host::conformance::AppDriver;
    use devlanes_gui_host::conformance::fixture::FixtureApp;
    use devlanes_gui_host::{ServeOptions, serve, start_backend};
    use devlanes_gui_host_windows::WindowsBackend;
    use devlanes_gui_proto::{Role, Token};

    // How long a 1 ms sleep of the async runtime takes here, which is what
    // the host core's encode schedule rests on.
    let sleeps = |label: &'static str| async move {
        let mut taken = Vec::new();
        for _ in 0..100 {
            let at = Instant::now();
            tokio::time::sleep(Duration::from_millis(1)).await;
            taken.push(at.elapsed());
        }
        taken.sort();
        println!(
            "a 1 ms sleep {label}: median {:?}, p95 {:?}",
            taken[50], taken[95]
        );
    };
    sleeps("before the backend").await;
    println!(
        "elevated: {:?}; desktop session: {:?}",
        devlanes_sys_windows::token::elevated().ok(),
        devlanes_sys_windows::cert::interactive_desktop().ok()
    );
    if std::env::args().any(|arg| arg == "--timer-only") {
        return Ok(());
    }
    println!(
        "display refresh rate: {:?} Hz",
        devlanes_sys_windows::desktop::refresh_rate()
    );
    // Elevated too: a CI runner's user is an administrator, and this sends
    // no input.
    let running = start_backend(WindowsBackend::allowing_elevated()).await?;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let address = listener.local_addr()?;
    let mut options = ServeOptions::new("acme:desktop");
    options.control_token = Some(Token::new("0123456789abcdef"));
    let shutdown = options.shutdown.clone();
    let served = tokio::spawn(serve(listener, running, options));
    let (control, _control_events) = connect(
        address,
        ClientOptions::new(Role::Control, "measure", "frame rate")
            .with_token(Token::new("0123456789abcdef")),
    )
    .await?;
    let me = std::process::id();
    let start = devlanes_sys_windows::proc::start_time(me)?.ok_or("no start time")?;
    control.unit_process(me, start, None)?;

    let fixture = std::env::current_exe()?
        .parent()
        .and_then(std::path::Path::parent)
        .ok_or("no target directory")?
        .join("devlanes-gui-fixture.exe");
    let mut app = FixtureApp::start(
        &fixture,
        &["--inactive", "--animate", "--size", "800x600"],
        &[],
    )
    .await?;
    let title = app.first_title();
    let (viewer, mut events) = connect(
        address,
        ClientOptions::new(Role::Viewer, "measure", "frame rate"),
    )
    .await?;
    let window = loop {
        if let Some(window) = viewer.welcome().windows.iter().find(|w| w.title == title) {
            break window.id;
        }
        match tokio::time::timeout(Duration::from_secs(10), events.next()).await? {
            Some(Event::WindowAdded(info)) if info.title == title => break info.id,
            Some(_) => {}
            None => return Err("the host closed the connection".into()),
        }
    };
    let ramp = Instant::now() + Duration::from_secs(2);
    let end = ramp + Duration::from_secs(10);
    let mut frames = 0_u32;
    let mut gaps = Vec::new();
    let mut last = None;
    let mut captured_from = None;
    // The fixture writes its draw count as bits in 8 pixel squares along
    // its bottom edge, white for 1, so the frames tell how often the app
    // drew; the centre of each square survives H.264.
    let mut draws: Option<(u32, u32)> = None;
    let count = |frame: &devlanes_gui_codec::Frame| -> Option<u32> {
        let row = frame.row(frame.height().checked_sub(4)?)?;
        Some((0..32).fold(0_u32, |count, bit| {
            let on = row
                .get((bit * 8 + 4) * 4 + 1)
                .is_some_and(|green| *green > 0x80);
            count | (u32::from(on) << bit)
        }))
    };
    while Instant::now() < end {
        if captured_from.is_none() && Instant::now() >= ramp {
            captured_from = Some(devlanes_gui_host_windows::captured_pictures());
        }
        let Ok(Some(event)) = tokio::time::timeout(Duration::from_secs(1), events.next()).await
        else {
            continue;
        };
        if let Event::Frame(frame) = event
            && frame.window == window
            && Instant::now() >= ramp
        {
            let now = Instant::now();
            if let Some(last) = last {
                gaps.push(now.duration_since(last));
            }
            last = Some(now);
            frames += 1;
            if let Some(drawn) = count(&frame.frame) {
                draws = Some(draws.map_or((drawn, drawn), |(first, _)| (first, drawn)));
            }
        }
    }
    let captured = devlanes_gui_host_windows::captured_pictures() - captured_from.unwrap_or(0);
    println!(
        "the capture delivered {captured} pictures in 10 s: {:.1} a second",
        captured as f64 / 10.0
    );
    if let Some((first, latest)) = draws {
        println!(
            "the app drew {} pictures meanwhile: {:.1} a second",
            latest.wrapping_sub(first),
            f64::from(latest.wrapping_sub(first)) / 10.0
        );
    }
    gaps.sort();
    let at = |q: f64| {
        gaps.get(((gaps.len() as f64 - 1.0) * q) as usize)
            .copied()
            .unwrap_or_default()
    };
    println!(
        "{frames} frames in 10 s: {:.1} a second; gaps median {:?}, p95 {:?}, max {:?}",
        f64::from(frames) / 10.0,
        at(0.5),
        at(0.95),
        at(1.0)
    );
    app.stop().await;
    shutdown.cancel();
    let _ = served.await;
    Ok(())
}

#[cfg(not(windows))]
fn main() {}
