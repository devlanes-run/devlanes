//! A session against a test-pattern host on loopback TCP: what each step
//! sends reaches the window it picked, with the keys and text as written,
//! and the steps refuse what the window cannot take.

use std::sync::Arc;
use std::time::Duration;

use devlanes_gui_client::ClientOptions;
use devlanes_gui_host::{
    Echo, ServeOptions, TestPattern, TestPatternOptions, serve, start_backend,
};
use devlanes_gui_proto::{
    Buttons, KeyCode, LockState, MAX_TEXT, Point, Role, Size, Token, WindowId,
};
use devlanes_gui_tool::{After, ToolError, connect, parse_chord, write_png};
use tokio::net::TcpListener;

/// Longest the whole test may take.
const PATIENCE: Duration = Duration::from_secs(60);

/// The control token of the test hosts.
const TOKEN: &str = "0123456789abcdef";

/// Picks the second window by id, sends a click, text longer than one
/// message, a chord and a resize to it, and reads the echoes. A click outside
/// the window is refused, and a screenshot writes a PNG of the window's size.
#[tokio::test]
async fn a_session_drives_the_window_it_picked() {
    let (backend, handle) = TestPattern::new(TestPatternOptions::default());
    let second = handle.open_window(Size::new(240, 160));
    let running = start_backend(backend).await.expect("the pattern starts");
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let address = listener.local_addr().expect("address");
    let options = ServeOptions::new("acme:desktop");
    let shutdown = options.shutdown.clone();
    let served = tokio::spawn(serve(listener, running, options));
    // Over one message's limit, with a two-byte character across the cut.
    let long: String = format!("{}é tail", "a".repeat(MAX_TEXT - 1));

    let work = async {
        let mut session = connect(address, "test").await.expect("connect");
        assert_eq!(session.window(None).expect("main window").id, WindowId(1));
        let window = session
            .window(Some(&second.0.to_string()))
            .expect("second window")
            .id;
        assert_eq!(window, second);

        let refused = session
            .click(window, Point::new(240, 10), Buttons::LEFT, false)
            .await;
        assert!(
            matches!(refused, Err(ToolError::OutsideWindow { size, .. }) if size == Size::new(240, 160)),
            "{refused:?}"
        );
        let after = session
            .click(window, Point::new(30, 40), Buttons::RIGHT, true)
            .await
            .expect("click");
        assert_eq!(after, After::Open);
        session.type_text(window, &long).await.expect("type");
        let chord = parse_chord("ctrl+s").expect("chord");
        session.keys(window, &[chord]).await.expect("keys");
        // The pattern takes the size; a size it keeps is reported too.
        let taken = session
            .resize(window, Size::new(200, 120))
            .await
            .expect("resize");
        assert_eq!(taken, (Some(Size::new(200, 120)), After::Open));
        let kept = session
            .resize(window, Size::new(200, 120))
            .await
            .expect("resize");
        assert_eq!(kept, (Some(Size::new(200, 120)), After::Open));

        let frame = session.screenshot(window).await.expect("screenshot");
        let mut png = Vec::new();
        write_png(&frame, &mut png).expect("png");
        let info = png::Decoder::new(std::io::Cursor::new(png))
            .read_info()
            .expect("a PNG header")
            .info()
            .clone();
        assert_eq!((info.width, info.height), (200, 120));

        // Another session shrinks the window; a click this session still
        // thinks is inside is dropped by the host and reported as outside.
        let mut other = connect(address, "other").await.expect("connect");
        other
            .resize(window, Size::new(100, 100))
            .await
            .expect("resize");
        other.close();
        let after = session
            .click(window, Point::new(150, 10), Buttons::LEFT, false)
            .await
            .expect("click");
        assert_eq!(after, After::Outside(Size::new(100, 100)));
        session.close();
    };
    tokio::time::timeout(PATIENCE, work)
        .await
        .expect("the session finishes");

    let ctrl = KeyCode::keyboard(0xe0);
    let s = KeyCode::keyboard(0x16);
    let echoes: Vec<Echo> = handle
        .echoes()
        .into_iter()
        .filter(|echo| !matches!(echo, Echo::Resized { .. }))
        .collect();
    let press = Echo::Pressed {
        window: second,
        position: Point::new(30, 40),
        buttons: Buttons::RIGHT,
    };
    let key = |code, down| Echo::Key {
        window: second,
        code,
        down,
    };
    let (texts, others): (Vec<Echo>, Vec<Echo>) = echoes
        .into_iter()
        .partition(|echo| matches!(echo, Echo::Text { .. }));
    let typed: String = texts
        .iter()
        .map(|echo| match echo {
            Echo::Text { window, text } if *window == second => text.as_str(),
            _ => "",
        })
        .collect();
    assert_eq!(texts.len(), 2, "two pieces");
    assert_eq!(typed, long);
    assert_eq!(
        others,
        [
            press.clone(),
            press,
            key(ctrl, true),
            key(s, true),
            key(s, false),
            key(ctrl, false),
        ]
    );
    shutdown.cancel();
    let _ = served.await;
}

/// A click into a frozen window wakes its lane, as a viewer's click does:
/// the host reports the first input as activity and drops it, the daemon
/// (here a stand-in that thaws on activity) thaws the lane, and the click
/// then reaches the app once. A lane that stays frozen fails the step.
#[tokio::test]
async fn input_into_a_frozen_window_wakes_its_lane_first() {
    for thaws in [true, false] {
        let (backend, handle) = TestPattern::new(TestPatternOptions::default());
        let running = start_backend(backend).await.expect("the pattern starts");
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let address = listener.local_addr().expect("address");
        let mut options = ServeOptions::new("acme:desktop");
        options.control_token = Some(Token::new(TOKEN));
        let (activity, mut reported) = tokio::sync::mpsc::unbounded_channel();
        options.on_activity = Some(Arc::new(move || {
            let _ = activity.send(());
        }));
        let shutdown = options.shutdown.clone();
        let served = tokio::spawn(serve(listener, running, options));

        let work = async {
            let control = ClientOptions::new(Role::Control, "daemon:1", "daemon")
                .with_token(Token::new(TOKEN));
            let (control, _events) = devlanes_gui_client::connect(address, control)
                .await
                .expect("control");
            control.lane_frozen(true).expect("freeze");
            // The freeze travels on another connection: a session welcomed
            // before the host applied it sees the window unlocked.
            let (mut session, window) = loop {
                let session = connect(address, "test").await.expect("connect");
                let window = session.window(None).expect("main window");
                if window.lock == LockState::Frozen {
                    break (session, window);
                }
                session.close();
                tokio::time::sleep(Duration::from_millis(20)).await;
            };
            // The daemon thaws the lane on the activity the host reports.
            let daemon = tokio::spawn(async move {
                if reported.recv().await.is_some() && thaws {
                    control.lane_frozen(false).expect("thaw");
                }
                control
            });
            let clicked = session
                .click(window.id, Point::new(30, 40), Buttons::LEFT, false)
                .await;
            session.close();
            drop(daemon.await.expect("the daemon"));
            clicked
        };
        let clicked = tokio::time::timeout(PATIENCE, work)
            .await
            .expect("the session finishes");
        let presses = handle
            .echoes()
            .into_iter()
            .filter(|echo| matches!(echo, Echo::Pressed { .. }))
            .count();
        if thaws {
            assert_eq!(clicked.expect("the click"), After::Open);
            assert_eq!(presses, 1, "the click reached the app once");
        } else {
            assert!(
                matches!(clicked, Err(ToolError::StillFrozen)),
                "{clicked:?}"
            );
            assert_eq!(presses, 0);
        }
        shutdown.cancel();
        let _ = served.await;
    }
}

/// A window resizing because its app chose a new size while a viewer
/// streams it: a click from a session welcomed then waits for the host's
/// next frame, which ends Resizing, and reaches the app; so does a click
/// whose session saw the window unlocked and the lock come on after. A
/// window that keeps resizing past the host's own bound fails the step.
#[tokio::test]
async fn input_into_a_resizing_window_waits_for_it() {
    let (backend, handle) = TestPattern::new(TestPatternOptions::default());
    let running = start_backend(backend).await.expect("the pattern starts");
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let address = listener.local_addr().expect("address");
    let options = ServeOptions::new("acme:desktop");
    let shutdown = options.shutdown.clone();
    let served = tokio::spawn(serve(listener, running, options));
    let window = handle.first_window();
    let pressed = || {
        handle
            .echoes()
            .into_iter()
            .filter(|echo| matches!(echo, Echo::Pressed { .. }))
            .count()
    };
    let at = Point::new(30, 30);

    let work = async {
        // A viewer streams the window and reads what comes.
        let viewer = ClientOptions::new(Role::Viewer, "viewer:1", "viewer");
        let (viewer, mut seen) = devlanes_gui_client::connect(address, viewer)
            .await
            .expect("a viewer");
        tokio::spawn(async move { while seen.next().await.is_some() {} });

        // Welcomed while the window resizes.
        handle.resize_by_app(window, Size::new(300, 180));
        let mut session = loop {
            let session = connect(address, "test").await.expect("connect");
            if session.window(None).expect("main window").lock == LockState::Resizing {
                break session;
            }
            session.close();
            tokio::time::sleep(Duration::from_millis(20)).await;
        };
        let after = session
            .click(window, at, Buttons::LEFT, false)
            .await
            .expect("the click");
        assert_eq!(after, After::Open);
        assert_eq!(pressed(), 1, "the click reached the app");

        // Welcomed unlocked; the app resizes before the click.
        handle.resize_by_app(window, Size::new(320, 200));
        session
            .click(window, at, Buttons::LEFT, false)
            .await
            .expect("the click");
        assert_eq!(pressed(), 2, "the click after the lock reached the app");
        session.close();

        // An app that keeps resizing, with no frame: the step gives up.
        handle.hold_frames(true);
        let mut session = connect(address, "test").await.expect("connect");
        let keep = tokio::spawn({
            let handle = handle.clone();
            async move {
                for n in 0..20u32 {
                    handle.resize_by_app(window, Size::new(300 + n, 180));
                    tokio::time::sleep(Duration::from_millis(500)).await;
                }
            }
        });
        let refused = session.click(window, at, Buttons::LEFT, false).await;
        assert!(
            matches!(refused, Err(ToolError::StillResizing)),
            "{refused:?}"
        );
        keep.abort();
        session.close();
        viewer.close();
    };
    tokio::time::timeout(PATIENCE, work)
        .await
        .expect("the steps finish");
    shutdown.cancel();
    let _ = served.await;
}
