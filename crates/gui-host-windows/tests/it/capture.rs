//! What needs no input: the fixture's windows found, pictured, resized and
//! closed, with every window opened without the focus.

use devlanes_gui_client::Event;
use devlanes_gui_host::conformance::fixture::FixtureApp;
use devlanes_gui_host::conformance::{self, AppDriver};
use devlanes_gui_host::pattern::shows_grid;
use devlanes_gui_proto::{LockState, Role, Size, WindowKind};

use crate::{Host, PATIENCE, fixture};

/// The fixture's window as viewers get it, with no input sent: found with
/// its title, a picture of its size that is the grid, the same picture
/// again for a second screenshot of the unchanged window, a resize that the
/// window takes and the next picture shows, a viewer's first frame, a
/// second window that the app closes on a close request, and the windows
/// gone once the app exits.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "needs a desktop session"]
async fn the_fixture_is_found_pictured_and_resized() {
    let host = Host::start().await;
    let mut app = FixtureApp::start(fixture(), &["--inactive", "--size", "320x200"], &[])
        .await
        .expect("the fixture starts");
    let main = host.titled(&app.first_title()).await;
    eprintln!("the fixture's window: {main:?}");
    assert_eq!(main.kind, WindowKind::Toplevel);
    assert!(main.parent.is_none());
    let (tool, mut events) = host.connect(Role::Tool).await;
    assert!(tool.welcome().real_desktop);

    let shot = tool.screenshot(Some(main.id)).await.expect("a screenshot");
    let size = Size::new(shot.frame.width(), shot.frame.height());
    assert_eq!(size, main.size, "the picture has the window's size");
    assert!(shows_grid(&shot.frame), "the picture is the grid");
    // The window does not change, so no new picture comes: the last answers.
    let again = tokio::time::timeout(PATIENCE, tool.screenshot(Some(main.id)))
        .await
        .expect("a second screenshot in time")
        .expect("a second screenshot");
    assert_eq!(again.frame.width(), size.width);

    let wanted = Size::new(size.width - 40, size.height - 30);
    let request = tool.resize(main.id, wanted).expect("asks for a size");
    tokio::time::timeout(PATIENCE, async {
        while let Some(event) = events.next().await {
            if let Event::ResizeApplied {
                window,
                request: answered,
                ..
            } = event
                && window == main.id
                && answered == request
            {
                return;
            }
        }
        panic!("the events ended");
    })
    .await
    .expect("the resize is answered");
    tool.sync().await.expect("a sync");
    let resized = tool.screenshot(Some(main.id)).await.expect("a screenshot");
    assert_eq!(
        Size::new(resized.frame.width(), resized.frame.height()),
        wanted,
        "the window took the size"
    );
    assert!(shows_grid(&resized.frame), "drawn again at its new size");

    let (_viewer, mut viewer_events) = host.connect(Role::Viewer).await;
    tokio::time::timeout(PATIENCE, async {
        while let Some(event) = viewer_events.next().await {
            if let Event::Frame(frame) = event
                && frame.window == main.id
            {
                return;
            }
        }
        panic!("the viewer's events ended");
    })
    .await
    .expect("a viewer gets a frame");

    let title = app.open_window(Size::new(240, 160)).await.expect("opens");
    let second = host.titled(&title).await;
    assert_ne!(second.id, main.id);
    // A viewer watches it from the moment it appears, so its first picture
    // is the one taken before the app drew: it must not be what comes.
    let shot = tool
        .screenshot(Some(second.id))
        .await
        .expect("a screenshot");
    assert!(
        shows_grid(&shot.frame),
        "the new window's picture is the grid"
    );
    conformance::check_close(&tool, &mut events, &mut app, &second)
        .await
        .expect("the second window closes");

    app.stop().await;
    tokio::time::timeout(PATIENCE, async {
        while let Some(event) = events.next().await {
            match event {
                Event::WindowRemoved(id) if id == main.id => return,
                Event::Lock { window, state }
                    if window == main.id
                        && matches!(state, LockState::Waiting | LockState::Closed) =>
                {
                    return;
                }
                _ => {}
            }
        }
        panic!("the events ended");
    })
    .await
    .expect("the window goes with the app");
    host.stop().await;
}
