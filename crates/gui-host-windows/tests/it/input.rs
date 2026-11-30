//! The conformance suite with input: these tests move the desktop's real
//! pointer and type into the fixture, so they run where nobody uses the
//! desktop, or with the user's consent.

use devlanes_gui_host::conformance::fixture::FixtureApp;
use devlanes_gui_host::conformance::{self, AppDriver};
use devlanes_gui_proto::{Role, WindowKind};
use devlanes_sys_windows::power::{PowerAccess, PowerHandle};

use crate::{Host, fixture};

/// Suspends (`true`) or resumes the process `pid`, as the daemon freezes and
/// thaws a lane's job.
fn freeze(process: &mut Option<PowerHandle>, pid: u32, stop: bool) {
    if stop {
        let start = devlanes_sys_windows::proc::start_time(pid)
            .expect("reads the process table")
            .expect("the app runs");
        let mut handle = PowerHandle::open(pid, start, PowerAccess::Suspend)
            .expect("opens the app")
            .expect("the app runs");
        handle.suspend().expect("suspends the app");
        *process = Some(handle);
    } else if let Some(mut handle) = process.take() {
        handle.resume().expect("resumes the app");
    }
}

/// Everything the suite has that a Windows desktop does: a window, the
/// grid, a click on the spot, text, a resize, physical keys with Shift,
/// text exactly as given whatever the viewer holds (Control and right Alt
/// for AltGr included), text right after the focusing click, a second
/// window and its close, the clipboard both ways, freeze and thaw with the
/// app suspended, and a restart that takes over the window's id. No move
/// notices (this host reports none) and no popups (they are part of their
/// window's picture).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "needs a desktop session; moves the real pointer and types"]
async fn the_fixture_passes_the_suite() {
    let host = Host::start().await;
    let mut app = FixtureApp::start(fixture(), &["--focus-delay"], &[])
        .await
        .expect("the fixture starts");
    let (tool, mut events) = host.connect(Role::Tool).await;
    conformance::run(&tool, &mut events, &mut app)
        .await
        .expect("the basic checks pass");
    let main = host.titled(&app.first_title()).await;
    assert_eq!(main.kind, WindowKind::Toplevel);
    assert!(!main.reports_moves, "{main:?}");

    conformance::check_keys(&tool, &main, &mut app)
        .await
        .expect("keys arrive");
    conformance::check_text_as_given(&tool, &main, &mut app)
        .await
        .expect("text arrives as given");
    conformance::check_text_right_after_click(&tool, &main, &mut app)
        .await
        .expect("text right after a click arrives");
    let (viewer, mut viewer_events) = host.connect(Role::Viewer).await;
    // The fixture is in front after the clicks, so its clipboard changes
    // count as the unit's.
    conformance::check_clipboard(&viewer, &mut viewer_events, &mut app)
        .await
        .expect("the clipboard goes both ways");
    let second = conformance::check_second_window(&tool, &mut events, &mut app)
        .await
        .expect("a second window");
    conformance::check_close(&tool, &mut events, &mut app, &second)
        .await
        .expect("the second window closes");

    let pid = app.pid().expect("the app runs");
    let mut suspended = None;
    conformance::check_freeze_and_thaw(
        &host.control,
        &viewer,
        &mut viewer_events,
        &mut app,
        &main,
        |stop| freeze(&mut suspended, pid, stop),
    )
    .await
    .expect("freeze and thaw");

    conformance::check_restart(&tool, &mut events, &mut app, &main)
        .await
        .expect("the restarted app takes over its window");
    app.stop().await;
    host.stop().await;
}

/// Text typed into a window that was just opened and never clicked, as an
/// agent types right after the service started, arrives. The log has the
/// window's lock state as a tool saw it then.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "needs a desktop session; moves the real pointer and types"]
async fn text_reaches_a_window_never_clicked() {
    let host = Host::start().await;
    let mut app = FixtureApp::start(fixture(), &[], &[])
        .await
        .expect("the fixture starts");
    let (tool, _events) = host.connect(Role::Tool).await;
    let main = host.titled(&app.first_title()).await;
    eprintln!("typing at once into a window that is {:?}", main.lock);
    conformance::check_typed(&tool, &main, &mut app, &[(&[], "acme")])
        .await
        .expect("text typed at once arrives");
    app.stop().await;
    host.stop().await;
}

/// A click into a window that was just opened, as an agent's first `devlanes
/// gui click` after the service started, reaches the app.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "needs a desktop session; moves the real pointer and types"]
async fn a_click_reaches_a_window_never_clicked() {
    use conformance::Probe;
    use devlanes_gui_host::conformance::AppEvent;
    use devlanes_gui_proto::{Buttons, Point};

    let host = Host::start().await;
    let mut app = FixtureApp::start(fixture(), &[], &[])
        .await
        .expect("the fixture starts");
    let (tool, _events) = host.connect(Role::Tool).await;
    let main = host.titled(&app.first_title()).await;
    eprintln!("clicking at once into a window that is {:?}", main.lock);
    let at = Point::new(40, 30);
    tool.click(main.id, at, Buttons::LEFT).expect("clicks");
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(5);
    let mut pressed = None;
    while pressed.is_none() && tokio::time::Instant::now() < deadline {
        pressed = app
            .events()
            .await
            .into_iter()
            .find_map(|event| match event {
                AppEvent::Pressed(point) => Some(point),
                _ => None,
            });
    }
    let pressed = pressed.expect("the click reached the app");
    assert!(
        (pressed.x - at.x).abs() <= 1 && (pressed.y - at.y).abs() <= 1,
        "aimed at {at:?}, pressed at {pressed:?}"
    );
    app.stop().await;
    host.stop().await;
}

/// The same character typed several times in a row arrives that many
/// times. Windows can merge identical `VK_PACKET` presses into one message
/// with a repeat count, which winit types once (rust-windowing/winit#4827);
/// the fixture's `wm_char` lines show what Windows delivered next to the
/// text winit reported.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "needs a desktop session; moves the real pointer and types"]
async fn doubled_characters_arrive() {
    let host = Host::start().await;
    let mut app = FixtureApp::start(fixture(), &[], &[])
        .await
        .expect("the fixture starts");
    let (tool, mut events) = host.connect(Role::Tool).await;
    // As the suite starts: the basic checks click into the window first.
    // Typing into a never-clicked window has a test of its own.
    conformance::run(&tool, &mut events, &mut app)
        .await
        .expect("the basic checks pass");
    let main = host.titled(&app.first_title()).await;
    conformance::check_typed(
        &tool,
        &main,
        &mut app,
        &[(&[], "aa 11 éé"), (&[], "zzzzzzzz")],
    )
    .await
    .expect("doubled characters arrive");
    app.stop().await;
    host.stop().await;
}
