//! The conformance suite of `devlanes-gui-host` against this backend, with
//! the fixture app on Wayland and on X11, and what only a client of the
//! test's own or a real toolkit can show.

use std::sync::Arc;
use std::time::Duration;

use devlanes_gui_client::{ClientOptions, Event, connect};
use devlanes_gui_codec::RawBackend;
use devlanes_gui_host::conformance::fixture::FixtureApp;
use devlanes_gui_host::conformance::{self, AppDriver};
use devlanes_gui_host::pattern::shows_grid;
use devlanes_gui_proto::{LockState, Role, WindowInfo, WindowKind};

use crate::client::RawClient;
use crate::{Host, PATIENCE, fixture};

/// The windows a new tool connection is welcomed with.
async fn windows(host: &Host) -> Vec<WindowInfo> {
    let (tool, _events) = host.connect(Role::Tool).await;
    let windows = tool.welcome().windows.clone();
    tool.close();
    windows
}

/// The window titled `title` once the host has it.
async fn titled(host: &Host, title: &str) -> WindowInfo {
    let wait = async {
        loop {
            if let Some(window) = windows(host).await.into_iter().find(|w| w.title == title) {
                return window;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    };
    tokio::time::timeout(PATIENCE, wait)
        .await
        .unwrap_or_else(|_| panic!("no window titled {title:?}"))
}

/// Stops (`true`) or continues the process `pid`, as the daemon freezes and
/// thaws a lane.
fn signal(pid: u32, stop: bool) {
    let signal = if stop {
        rustix::process::Signal::STOP
    } else {
        rustix::process::Signal::CONT
    };
    let pid = rustix::process::Pid::from_raw(pid as i32).expect("a pid");
    rustix::process::kill_process(pid, signal).expect("signals the app");
}

/// Everything the suite has, through the fixture on Wayland: windows,
/// grid, clicks, text and keys whatever the viewer holds, text right after
/// a click, a second window, the move notice, closing, freeze and thaw, and
/// a restart that takes over the window's id. Popups and the clipboard need
/// a toolkit with them: the X11 test and the client of this test's own.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_fixture_passes_the_suite_on_wayland() {
    let host = Host::start(false, Vec::new()).await;
    // --focus-delay drops keys between a press and the next draw, as egui does.
    let mut app = FixtureApp::start(fixture(), &["--focus-delay"], &host.env)
        .await
        .expect("the fixture starts");
    let (tool, mut events) = host.connect(Role::Tool).await;
    conformance::run(&tool, &mut events, &mut app)
        .await
        .expect("the basic checks pass");
    let main = titled(&host, &app.first_title()).await;
    assert_eq!(main.kind, WindowKind::Toplevel);
    assert!(main.draws_own_frame && main.reports_moves, "{main:?}");

    conformance::check_keys(&tool, &main, &mut app)
        .await
        .expect("keys arrive");
    conformance::check_text_as_given(&tool, &main, &mut app)
        .await
        .expect("text arrives as given");
    conformance::check_text_right_after_click(&tool, &main, &mut app)
        .await
        .expect("text right after a click arrives");
    let second = conformance::check_second_window(&tool, &mut events, &mut app)
        .await
        .expect("a second window");
    // Move notices go to viewers, which move their local window.
    let (viewer, mut viewer_events) = host.connect(Role::Viewer).await;
    conformance::check_move_notice(&tool, &mut viewer_events, &mut app, &main)
        .await
        .expect("a move notice");
    conformance::check_close(&tool, &mut events, &mut app, &second)
        .await
        .expect("the second window closes");

    let (control, _control_events) = host.connect(Role::Control).await;
    let pid = app.pid().expect("the app runs");
    conformance::check_freeze_and_thaw(
        &control,
        &viewer,
        &mut viewer_events,
        &mut app,
        &main,
        |stop| signal(pid, stop),
    )
    .await
    .expect("freeze and thaw");

    conformance::check_restart(&tool, &mut events, &mut app, &main)
        .await
        .expect("the restarted app takes over its window");
    app.stop().await;
    host.stop().await;
}

/// The fixture as an X11 app through Xwayland: the suite's basics, text
/// through a keymap Xwayland has to take over, a popup (an override-redirect
/// menu), the X11 clipboard bridge both ways and the move notice. Skipped
/// with the reason printed where Xwayland cannot run (WSLg).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_fixture_passes_the_suite_on_x11() {
    let host = Host::start(true, Vec::new()).await;
    if !host.has_x11() {
        host.stop().await;
        return;
    }
    // Without WAYLAND_DISPLAY winit takes the X11 display.
    let mut env = host.env.clone();
    env.push(("WAYLAND_DISPLAY".into(), None));
    let mut app = FixtureApp::start(fixture(), &[], &env)
        .await
        .expect("the fixture starts");
    let (tool, mut events) = host.connect(Role::Tool).await;
    conformance::run(&tool, &mut events, &mut app)
        .await
        .expect("the basic checks pass");
    let main = titled(&host, &app.first_title()).await;
    // Without decorations an X11 window draws its own frame, if any.
    assert!(main.draws_own_frame, "{main:?}");
    conformance::check_text_as_given(&tool, &main, &mut app)
        .await
        .expect("text arrives as given");
    let opened = conformance::check_popup(&tool, &mut events, &mut app, &main)
        .await
        .expect("a popup");
    assert!(opened, "X11 apps open popups");
    let (viewer, mut viewer_events) = host.connect(Role::Viewer).await;
    conformance::check_clipboard(&viewer, &mut viewer_events, &mut app)
        .await
        .expect("the clipboard both ways");
    conformance::check_move_notice(&tool, &mut viewer_events, &mut app, &main)
        .await
        .expect("a move notice");
    app.stop().await;

    // A second X11 app after the first is gone: Xwayland stays up for it,
    // since its window manager stays connected. This one wants the window
    // manager's frame, which the host leaves to the viewer, so the picture
    // is still the grid alone.
    let mut framed = FixtureApp::start(fixture(), &["--decorations"], &env)
        .await
        .expect("a second X11 app starts");
    let window = tokio::time::timeout(PATIENCE, async {
        loop {
            if let Some(window) = windows(&host)
                .await
                .into_iter()
                .find(|w| w.title == framed.first_title() && w.id != main.id)
            {
                return window;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("the second X11 app's window");
    assert!(!window.draws_own_frame, "{window:?}");
    let shot = tool
        .screenshot(Some(window.id))
        .await
        .expect("a screenshot");
    assert!(shows_grid(&shot.frame), "the frame is not in the picture");
    framed.stop().await;
    host.stop().await;
}

/// Xwayland that dies is started again on the same display, so an X11 app
/// started after that still opens its window with the unit's `DISPLAY`.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn xwayland_comes_back_after_it_dies() {
    let host = Host::start(true, Vec::new()).await;
    if !host.has_x11() {
        host.stop().await;
        return;
    }
    // nextest runs each test in a process of its own, so the one Xwayland
    // this process started is this host's.
    let ours = std::process::id().to_string();
    let xwayland = std::fs::read_dir("/proc")
        .expect("reads /proc")
        .filter_map(Result::ok)
        .filter_map(|entry| entry.file_name().to_str()?.parse::<i32>().ok())
        .find(|pid| {
            let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).unwrap_or_default();
            // "PID (comm) STATE PPID ..."
            let Some((comm, rest)) = stat.split_once(") ") else {
                return false;
            };
            comm.ends_with("(Xwayland") && rest.split(' ').nth(1) == Some(ours.as_str())
        })
        .expect("this host's Xwayland");
    let pid = rustix::process::Pid::from_raw(xwayland).expect("a pid");
    rustix::process::kill_process(pid, rustix::process::Signal::KILL).expect("kills Xwayland");

    let mut env = host.env.clone();
    env.push(("WAYLAND_DISPLAY".into(), None));
    // The display is gone until the new server listens, a moment later.
    let deadline = tokio::time::Instant::now() + PATIENCE;
    let mut app = loop {
        match FixtureApp::start(fixture(), &[], &env).await {
            Ok(app) => break app,
            Err(error) => {
                assert!(
                    tokio::time::Instant::now() < deadline,
                    "no X11 app starts after Xwayland died: {error}"
                );
                tokio::time::sleep(Duration::from_millis(200)).await;
            }
        }
    };
    let window = titled(&host, &app.first_title()).await;
    assert!(window.size.is_nonzero(), "{window:?}");
    app.stop().await;
    host.stop().await;
}

/// A window whose geometry leaves out a shadow, as GTK's does, is reported
/// and pictured at its geometry, and a click aimed in it lands at the same
/// spot of the geometry, which is that much into the surface.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn window_geometry_offsets_crop_and_aim() {
    use devlanes_gui_proto::{Buttons, Point};
    let host = Host::start(false, Vec::new()).await;
    let shadow = 12;
    let client =
        tokio::task::block_in_place(|| RawClient::open(&host.socket, "acme shadow", shadow));
    let window = titled(&host, "acme shadow").await;
    assert_eq!(
        (window.size.width, window.size.height),
        (200, 150),
        "{window:?}"
    );
    let (tool, _events) = host.connect(Role::Tool).await;
    let shot = tool
        .screenshot(Some(window.id))
        .await
        .expect("a screenshot");
    assert_eq!((shot.frame.width(), shot.frame.height()), (200, 150));
    assert!(
        shows_grid(&shot.frame),
        "cropped to the geometry, the shadow left out"
    );
    tool.click(window.id, Point::new(50, 40), Buttons::LEFT)
        .expect("clicks");
    tokio::task::block_in_place(|| client.wait("the press", |seen| !seen.pressed.is_empty()));
    let at = client.seen().pressed[0];
    assert_eq!(at, (50.0 + f64::from(shadow), 40.0 + f64::from(shadow)));
    drop(client);
    host.stop().await;
}

/// An xdg popup is a window of its own with its parent and offset, and the
/// clipboard goes both ways with a Wayland client that holds the keyboard.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_wayland_clients_popup_and_clipboard() {
    let host = Host::start(false, Vec::new()).await;
    let client = tokio::task::block_in_place(|| RawClient::open(&host.socket, "acme raw", 0));
    let (viewer, mut events) = host.connect(Role::Viewer).await;
    let main = titled(&host, "acme raw").await;

    client.popup((20, 30), (120, 80), false);
    let popup = tokio::time::timeout(PATIENCE, async {
        loop {
            match events.next().await {
                Some(Event::WindowAdded(window)) if window.kind == WindowKind::Popup => {
                    return window;
                }
                Some(_) => {}
                None => panic!("the connection closed"),
            }
        }
    })
    .await
    .expect("the popup appears");
    assert_eq!(popup.parent, Some(main.id), "{popup:?}");
    assert_eq!((popup.offset.x, popup.offset.y), (20, 30), "{popup:?}");
    assert_eq!(
        (popup.size.width, popup.size.height),
        (120, 80),
        "{popup:?}"
    );
    let shot = viewer
        .screenshot(Some(popup.id))
        .await
        .expect("a screenshot");
    assert!(shows_grid(&shot.frame), "the popup's picture is its own");

    // A viewer's text reaches the client that holds the keyboard...
    tokio::task::block_in_place(|| {
        client.wait("the keyboard", |seen| seen.keyboard_serial.is_some())
    });
    viewer.clipboard("acme from a viewer").expect("sends");
    let pasted = tokio::task::block_in_place(|| {
        client.wait("a selection", |seen| seen.selection.is_some());
        client.paste()
    });
    assert_eq!(pasted.as_deref(), Some("acme from a viewer"));
    // ...and the client's text reaches the viewer.
    tokio::task::block_in_place(|| client.copy("acme from a client"));
    let copied = tokio::time::timeout(PATIENCE, async {
        loop {
            match events.next().await {
                Some(Event::Clipboard(text)) => return text,
                Some(_) => {}
                None => panic!("the connection closed"),
            }
        }
    })
    .await
    .expect("the client's clipboard comes");
    assert_eq!(copied, "acme from a client");
    drop(client);
    host.stop().await;
}

/// A menu that grabs the keyboard keeps it while viewers send keys with the
/// id of its main window, which is their focused local window: the keys
/// reach the menu, and the menu stays open.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_grabbing_popup_keeps_the_keys_sent_to_its_window() {
    use devlanes_gui_proto::{Buttons, Point, keys};
    let host = Host::start(false, Vec::new()).await;
    let client = tokio::task::block_in_place(|| RawClient::open(&host.socket, "acme menu", 0));
    let main = titled(&host, "acme menu").await;
    let (tool, mut events) = host.connect(Role::Tool).await;
    tool.click(main.id, Point::new(10, 10), Buttons::LEFT)
        .expect("clicks");
    tokio::task::block_in_place(|| client.wait("the press", |seen| !seen.pressed.is_empty()));
    let menu = client.popup((20, 30), (120, 80), true);
    tokio::time::timeout(PATIENCE, async {
        loop {
            match events.next().await {
                Some(Event::WindowAdded(window)) if window.kind == WindowKind::Popup => return,
                Some(_) => {}
                None => panic!("the connection closed"),
            }
        }
    })
    .await
    .expect("the menu appears");
    tokio::task::block_in_place(|| {
        client.wait("the menu's keyboard", |seen| {
            seen.keyboard_focus == Some(menu)
        })
    });

    let letter = keys::letter(b'a').expect("a letter key");
    tool.key(main.id, letter, true).expect("presses");
    tool.key(main.id, letter, false).expect("releases");
    tool.text(main.id, "b").expect("types");
    tool.sync().await.expect("applied");
    tokio::task::block_in_place(|| client.wait("two keys", |seen| seen.keys.len() >= 2));
    let (keys, popups_done) = {
        let seen = client.seen();
        (seen.keys.clone(), seen.popups_done)
    };
    assert!(
        keys.iter().all(|(focus, _)| *focus == Some(menu)),
        "keys went past the menu: {keys:?}, the menu is {menu}, the window {}",
        client.main_surface()
    );
    assert_eq!(popups_done, 0, "the menu was dismissed");
    drop(client);
    host.stop().await;
}

/// A frozen client gets nothing the host would otherwise send it: a
/// viewer's clipboard text and a frame callback wait until the thaw, when
/// they arrive.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_frozen_client_gets_nothing_until_the_thaw() {
    let host = Host::start(false, Vec::new()).await;
    let client = tokio::task::block_in_place(|| RawClient::open(&host.socket, "acme raw", 0));
    let main = titled(&host, "acme raw").await;
    let (control, _control_events) = host.connect(Role::Control).await;
    let (viewer, mut events) = host.connect(Role::Viewer).await;
    tokio::task::block_in_place(|| {
        client.wait("the keyboard", |seen| seen.keyboard_serial.is_some())
    });

    client.pause(true);
    control.lane_frozen(true).expect("sends");
    tokio::time::timeout(PATIENCE, async {
        loop {
            match events.next().await {
                Some(Event::Lock {
                    window,
                    state: LockState::Frozen,
                }) if window == main.id => return,
                Some(_) => {}
                None => panic!("the connection closed"),
            }
        }
    })
    .await
    .expect("the window shows Frozen");
    // Requests still go out, as a process stopped after it sent them did.
    let frames = client.seen().frames;
    client.frame();
    viewer.clipboard("acme while frozen").expect("sends");
    // A screenshot is answered once the backend handled every command sent
    // before it, the clipboard included.
    let shot = viewer
        .screenshot(Some(main.id))
        .await
        .expect("a frozen window's screenshot");
    assert!(shows_grid(&shot.frame));
    client.pause(false);
    tokio::task::block_in_place(|| client.round_trip());
    assert_eq!(
        client.seen().selections,
        0,
        "a selection reached a frozen client"
    );
    assert_eq!(
        client.seen().frames,
        frames,
        "a frame callback reached a frozen client"
    );

    control.lane_frozen(false).expect("sends");
    tokio::task::block_in_place(|| {
        client.wait("the selection after the thaw", |seen| seen.selections > 0);
        client.wait("a frame callback after the thaw", |seen| {
            seen.frames > frames
        });
    });
    let pasted = tokio::task::block_in_place(|| client.paste());
    assert_eq!(pasted.as_deref(), Some("acme while frozen"));
    drop(client);
    host.stop().await;
}

/// The window's pictures through OpenH264 to a viewer that decodes only
/// H.264. Skipped with the reason printed where OpenH264 is missing, unless
/// `DEVLANES_REQUIRE_H264` lists `encode`.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn frames_go_through_h264() {
    let h264 = devlanes_gui_codec::h264();
    let required = std::env::var("DEVLANES_REQUIRE_H264").unwrap_or_default();
    if h264.encoders.is_empty() || h264.decoders.is_empty() {
        assert!(
            !required.split(',').any(|side| side.trim() == "encode"),
            "H.264 is required here: {:?} {:?}",
            h264.encode,
            h264.decode
        );
        eprintln!("skipped: {:?} {:?}", h264.encode, h264.decode);
        return;
    }
    let mut encoders = h264.encoders.clone();
    encoders.push(Arc::new(RawBackend));
    let host = Host::start(false, encoders).await;
    let mut app = FixtureApp::start(fixture(), &[], &host.env)
        .await
        .expect("starts");
    let options =
        ClientOptions::new(Role::Viewer, "ci", "h264 only").with_decoders(h264.decoders.clone());
    assert_grid_frame(&host, options).await;
    app.stop().await;
    host.stop().await;
}

/// A viewer with `options` gets a frame of the fixture's window that shows
/// the grid.
async fn assert_grid_frame(host: &Host, options: ClientOptions) {
    let (_viewer, mut events) = tokio::time::timeout(PATIENCE, connect(host.address, options))
        .await
        .expect("in time")
        .expect("welcomed");
    let frame = tokio::time::timeout(PATIENCE, async {
        loop {
            match events.next().await {
                Some(Event::Frame(frame)) if shows_grid(&frame.frame) => return frame,
                Some(Event::CodecFailed(codec)) => panic!("the codec {codec:?} failed"),
                Some(_) => {}
                None => panic!("the connection closed"),
            }
        }
    })
    .await
    .expect("a frame with the grid");
    assert!(frame.frame.width() > 0);
}

/// An X11 app gets text through Xwayland as given, characters of the US
/// layout and ones that need a keymap with spare keys alike, while Shift is
/// held: xev prints the symbol of every key it gets.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "needs xev and Xwayland"]
async fn xev_gets_text_as_given() {
    use devlanes_gui_proto::keys;
    use tokio::io::AsyncBufReadExt;
    let host = Host::start(true, Vec::new()).await;
    if !host.has_x11() {
        host.stop().await;
        return;
    }
    let mut command = tokio::process::Command::new("xev");
    command
        .args(["-event", "keyboard", "-name", "acme xev"])
        .env_remove("WAYLAND_DISPLAY")
        .env_remove("WAYLAND_SOCKET")
        .stdout(std::process::Stdio::piped())
        .kill_on_drop(true);
    for (name, value) in host
        .env
        .iter()
        .filter(|(name, _)| name != "WAYLAND_DISPLAY")
    {
        match value {
            Some(value) => command.env(name, value),
            None => command.env_remove(name),
        };
    }
    let mut xev = command.spawn().expect("xev starts");
    let stdout = xev.stdout.take().expect("xev's output");
    let window = tokio::time::timeout(PATIENCE, async {
        loop {
            if let Some(window) = windows(&host)
                .await
                .into_iter()
                .find(|w| w.size.is_nonzero())
            {
                return window;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    })
    .await
    .expect("xev's window");
    let (tool, _events) = host.connect(Role::Tool).await;
    tool.focus(window.id, true).expect("focuses");
    tool.key(window.id, keys::SHIFT_LEFT, true)
        .expect("holds Shift");
    tool.text(window.id, "aé€").expect("types");
    tool.key(window.id, keys::SHIFT_LEFT, false)
        .expect("releases");
    let mut lines = tokio::io::BufReader::new(stdout).lines();
    let mut pressed = Vec::new();
    let wanted = ["a", "eacute", "EuroSign"];
    tokio::time::timeout(PATIENCE, async {
        while let Ok(Some(line)) = lines.next_line().await {
            // "    state 0x0, keycode 38 (keysym 0x61, a), same_screen YES,"
            if let Some((_, rest)) = line.split_once("(keysym ")
                && let Some((_, name)) = rest.split_once(", ")
            {
                let name = name.split(')').next().unwrap_or_default();
                if pressed.last().is_none_or(|last: &String| last != name) {
                    pressed.push(name.to_owned());
                }
            }
            if wanted
                .iter()
                .all(|want| pressed.iter().any(|got| got == want))
            {
                return;
            }
        }
    })
    .await
    .unwrap_or_else(|_| panic!("xev got {pressed:?}"));
    assert!(
        !pressed.iter().any(|got| got == "A"),
        "Shift combined with the text: {pressed:?}"
    );
    host.stop().await;
}

/// foot, a real terminal, gets text exactly as given while Shift or
/// AltGr's Control and Alt are held, and text right after the click that
/// focuses it: it runs a shell that writes the line it reads to a file.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "needs foot"]
async fn foot_gets_text_as_given() {
    use devlanes_gui_proto::{Buttons, Point, keys};
    let host = Host::start(false, Vec::new()).await;
    let out = tempfile::tempdir().expect("a directory");
    let file = out.path().join("line");
    let mut command = tokio::process::Command::new("foot");
    command
        .arg("--title=acme foot")
        .arg("sh")
        .arg("-c")
        .arg(format!(
            "IFS= read -r line; printf %s \"$line\" > {}",
            file.display()
        ))
        .env_remove("DISPLAY")
        .env_remove("WAYLAND_SOCKET")
        .kill_on_drop(true);
    for (name, value) in &host.env {
        match value {
            Some(value) => command.env(name, value),
            None => command.env_remove(name),
        };
    }
    let mut foot = command.spawn().expect("foot starts");
    let (tool, _events) = host.connect(Role::Tool).await;
    let window = tokio::time::timeout(PATIENCE, async {
        loop {
            if let Some(window) = windows(&host)
                .await
                .into_iter()
                .find(|w| w.title.contains("acme foot"))
            {
                return window;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    })
    .await
    .expect("foot's window");
    // Right after the click that focuses the terminal.
    tool.click(window.id, Point::new(40, 40), Buttons::LEFT)
        .expect("clicks");
    tool.text(window.id, "café ").expect("types");
    tool.key(window.id, keys::SHIFT_LEFT, true)
        .expect("holds Shift");
    tool.text(window.id, "a😀").expect("types");
    tool.key(window.id, keys::SHIFT_LEFT, false)
        .expect("releases");
    tool.key(window.id, keys::CONTROL_LEFT, true)
        .expect("holds Control");
    tool.key(window.id, keys::ALT_RIGHT, true)
        .expect("holds Alt");
    tool.text(window.id, "€@").expect("types");
    tool.key(window.id, keys::ALT_RIGHT, false)
        .expect("releases");
    tool.key(window.id, keys::CONTROL_LEFT, false)
        .expect("releases");
    tool.text(window.id, "\n").expect("types Enter");
    let status = tokio::time::timeout(PATIENCE, foot.wait())
        .await
        .expect("foot exits once the line is read")
        .expect("foot ran");
    assert!(status.success(), "{status:?}");
    let line = std::fs::read_to_string(&file).expect("the shell wrote the line");
    assert_eq!(line, "café a😀€@");
    host.stop().await;
}
