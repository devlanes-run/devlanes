//! Checks every backend runs against itself: a window is found, a frame
//! contains the grid of [`crate::pattern`], a click arrives at the right
//! spot, typed text arrives, a resize applies.
//!
//! [`run`] drives a served host as a tool through the headless client. What
//! the app received comes from a [`Probe`]: the test pattern's own list here,
//! the lines the fixture app prints for real backends. The app must draw the
//! grid over its whole window and accept a resize to a smaller size.
//!
//! The `check_*` functions go further, for backends with a real app behind
//! them that an [`AppDriver`] can ask to open windows, restart, copy and
//! paste: physical keys, text typed as given whatever the viewer holds, text
//! right after a click, a second window, a popup, closing, an app restart
//! that takes over its window's id, freeze and thaw, the clipboard both
//! ways and the move notice. [`fixture::FixtureApp`] drives the
//! `devlanes-gui-fixture` app that way.

pub mod fixture;

use std::future::Future;
use std::time::Duration;

use devlanes_gui_client::{Client, ClientError, Event, Events};
use devlanes_gui_proto::{
    Buttons, KeyCode, LockState, Point, Pointer, Size, WindowId, WindowInfo, WindowKind, keys,
};

use crate::pattern::{cell_centre, shows_grid};
use crate::{Echo, TestPatternHandle};

/// How long each step may take.
pub const STEP_TIMEOUT: Duration = Duration::from_secs(10);

/// The text the typing check sends.
pub const TYPED: &str = "acme 42";

/// What the app reports it received.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AppEvent {
    /// A button went down at a position in the window.
    Pressed(Point),
    /// Text was typed.
    Text(String),
    /// The window took a new size.
    Resized(Size),
    /// A physical key went down or up in the window.
    Key {
        /// The key.
        code: KeyCode,
        /// Down or up.
        down: bool,
    },
    /// The app read this text from the clipboard.
    Clipboard(String),
    /// One of the app's windows closed.
    Closed,
}

/// What the app under test received.
pub trait Probe: Send {
    /// What the app reported since the last call, waiting a short while for
    /// the first report when there is none yet. Empty when nothing came.
    fn events(&mut self) -> impl Future<Output = Vec<AppEvent>> + Send;
}

/// Why a check failed.
#[derive(Debug, thiserror::Error)]
pub enum ConformanceError {
    /// The client failed.
    #[error("the GUI client failed")]
    Client(#[from] ClientError),
    /// A step took longer than [`STEP_TIMEOUT`].
    #[error("timed out waiting for {0}")]
    Timeout(&'static str),
    /// No top-level window with a size appeared.
    #[error("no window appeared")]
    NoWindow,
    /// The screenshot does not show the grid.
    #[error("the {0}x{1} screenshot does not show the test grid")]
    NoGrid(u32, u32),
    /// The press arrived somewhere else, or not at all.
    #[error("clicked at {expected:?}, the app got {got:?}")]
    ClickMissed {
        /// Where the click was sent.
        expected: Point,
        /// The presses the app reported.
        got: Vec<Point>,
    },
    /// The typed text did not arrive whole.
    #[error("typed {expected:?}, the app got {got:?}")]
    TextMissed {
        /// What was typed.
        expected: &'static str,
        /// What the app reported.
        got: String,
    },
    /// The window did not take the requested size.
    #[error("asked for {wanted:?}, the window is {got:?}")]
    ResizeNotApplied {
        /// The size requested.
        wanted: Size,
        /// The size of the screenshot after it.
        got: Size,
    },
    /// The app could not do what a check asked of it.
    #[error("the app under test failed")]
    App(#[from] AppError),
    /// Something else came than the check wanted.
    #[error("{0}")]
    Unexpected(String),
}

/// Why an [`AppDriver`] could not do what it was asked.
#[derive(Debug, thiserror::Error)]
pub enum AppError {
    /// This app or display cannot do it, such as popups of a winit app on
    /// Wayland; the check is skipped.
    #[error("the app cannot {0} here")]
    Unsupported(&'static str),
    /// The app did not confirm it in time.
    #[error("the app did not {0} in time")]
    NoAnswer(&'static str),
    /// The app reported an error.
    #[error("the app reports: {0}")]
    Failed(String),
    /// Starting or talking to the app failed.
    #[error("the app's process failed")]
    Io(#[from] std::io::Error),
}

/// What the checks past [`run`] ask of the app itself. A window is named by
/// its title, which the app sets and the host reports.
pub trait AppDriver: Probe {
    /// Opens another main window of `size` and returns its title.
    fn open_window(&mut self, size: Size) -> impl Future<Output = Result<String, AppError>> + Send;
    /// Opens a popup (a menu) of the app's first window at `offset` from it.
    fn open_popup(
        &mut self,
        offset: Point,
        size: Size,
    ) -> impl Future<Output = Result<(), AppError>> + Send;
    /// Exits and starts again, the way a dev server restarts an app.
    fn restart(&mut self) -> impl Future<Output = Result<(), AppError>> + Send;
    /// Puts `text` on the clipboard as the app.
    fn copy(&mut self, text: &str) -> impl Future<Output = Result<(), AppError>> + Send;
    /// The clipboard text as the app reads it.
    fn paste(&mut self) -> impl Future<Output = Result<String, AppError>> + Send;
    /// Makes the next left press in the first window start an interactive
    /// move, as a press on a title bar the app draws does.
    fn arm_move(&mut self) -> impl Future<Output = Result<(), AppError>> + Send;
    /// The title of the app's first window.
    fn first_title(&self) -> String;
}

/// The text the held-modifier checks type, with the keys held: none, Shift
/// (a viewer typing "A"), and Control with right Alt (AltGr on a Windows
/// viewer). Each must arrive exactly as given. The last has more distinct
/// characters than a backend may have spare keys for, so one that types
/// through spare keys changes its keymap in the middle while the modifiers
/// are held.
pub const TYPED_AS_GIVEN: [(&[KeyCode], &str); 4] = [
    (&[], "café ü € 😀"),
    (&[keys::SHIFT_LEFT], "acme"),
    (&[keys::CONTROL_LEFT, keys::ALT_RIGHT], "€ @ {"),
    (
        &[keys::CONTROL_LEFT, keys::ALT_RIGHT],
        "αβγδεζηθικλμνξοπρστυφχψωΑΒΓΔΕΖΗΘΙΚΛΜΝΞΟΠΡΣΤΥΦΧΨΩабвгдежзийкл",
    ),
];

/// Physical keys go down and up in order, and Shift held over a letter key
/// types the upper case letter, as on a desktop.
pub async fn check_keys(
    client: &Client,
    window: &WindowInfo,
    probe: &mut impl Probe,
) -> Result<(), ConformanceError> {
    let letter = keys::letter(b'a').unwrap_or(keys::SPACE);
    let sent = [
        (keys::SHIFT_LEFT, true),
        (letter, true),
        (letter, false),
        (keys::SHIFT_LEFT, false),
    ];
    for (code, down) in sent {
        client.key(window.id, code, down)?;
    }
    step("the keys to apply", client.sync()).await??;
    let mut got = Vec::new();
    let mut typed = String::new();
    collect(probe, |event| {
        match event {
            AppEvent::Key { code, down } => got.push((code, down)),
            AppEvent::Text(text) => typed.push_str(&text),
            _ => {}
        }
        got.len() >= sent.len() && !typed.is_empty()
    })
    .await;
    if got != sent || typed != "A" {
        return Err(ConformanceError::Unexpected(format!(
            "sent {sent:?} and expected the text \"A\"; the app got {got:?} and {typed:?}"
        )));
    }
    Ok(())
}

/// Text arrives exactly as given while the viewer holds modifiers as
/// physical keys: [`TYPED_AS_GIVEN`].
pub async fn check_text_as_given(
    client: &Client,
    window: &WindowInfo,
    probe: &mut impl Probe,
) -> Result<(), ConformanceError> {
    check_typed(client, window, probe, &TYPED_AS_GIVEN).await
}

/// Each of `cases`, its text typed while its keys are held, arrives exactly
/// as given: [`check_text_as_given`] with a backend's own texts.
pub async fn check_typed(
    client: &Client,
    window: &WindowInfo,
    probe: &mut impl Probe,
    cases: &[(&[KeyCode], &str)],
) -> Result<(), ConformanceError> {
    for &(held, text) in cases {
        for code in held {
            client.key(window.id, *code, true)?;
        }
        client.text(window.id, text)?;
        for code in held.iter().rev() {
            client.key(window.id, *code, false)?;
        }
        step("the text to apply", client.sync()).await??;
        let mut typed = String::new();
        let mut down = HeldKeys::default();
        collect(probe, |event| {
            down.see(&event);
            if let AppEvent::Text(got) = event {
                typed.push_str(&got);
            }
            typed.chars().count() >= text.chars().count() && down.none()
        })
        .await;
        if typed != text {
            // Where it went wrong: a backend that types through spare keys
            // changes its keymap every few dozen characters, so the position
            // tells which keymap step it was.
            let first = text
                .chars()
                .zip(typed.chars())
                .position(|(sent, got)| sent != got)
                .unwrap_or_else(|| text.chars().count().min(typed.chars().count()));
            let wanted: Option<char> = text.chars().nth(first);
            let got: Option<char> = typed.chars().nth(first);
            return Err(ConformanceError::Unexpected(format!(
                "typed {text:?} holding {held:?}; the app got {typed:?}: the first difference is character {first}, {wanted:?} sent, {got:?} typed"
            )));
        }
    }
    Ok(())
}

/// Text sent in the same instant as the click that focuses the window's
/// field arrives whole, without the tool waiting in between.
pub async fn check_text_right_after_click(
    client: &Client,
    window: &WindowInfo,
    probe: &mut impl Probe,
) -> Result<(), ConformanceError> {
    let target = cell_centre(2, 1, window.size);
    client.click(window.id, target, Buttons::LEFT)?;
    client.text(window.id, TYPED)?;
    step("the text to apply", client.sync()).await??;
    let mut typed = String::new();
    let mut down = HeldKeys::default();
    collect(probe, |event| {
        down.see(&event);
        if let AppEvent::Text(got) = event {
            typed.push_str(&got);
        }
        typed.contains(TYPED) && down.none()
    })
    .await;
    if !typed.contains(TYPED) {
        return Err(ConformanceError::TextMissed {
            expected: TYPED,
            got: typed,
        });
    }
    Ok(())
}

/// A second main window appears with its title and a size, and its
/// screenshot shows the grid.
pub async fn check_second_window(
    client: &Client,
    events: &mut Events,
    app: &mut impl AppDriver,
) -> Result<WindowInfo, ConformanceError> {
    let title = app.open_window(Size::new(240, 160)).await?;
    let window = window_titled(events, &title).await?;
    let shot = step("a screenshot", client.screenshot(Some(window.id))).await??;
    if !shows_grid(&shot.frame) {
        return Err(ConformanceError::NoGrid(
            shot.frame.width(),
            shot.frame.height(),
        ));
    }
    Ok(window)
}

/// A popup of the first window appears as a window of its own with that
/// parent, at its offset, and shows the grid. Returns `false` when the app
/// cannot open one on this display.
pub async fn check_popup(
    client: &Client,
    events: &mut Events,
    app: &mut impl AppDriver,
    parent: &WindowInfo,
) -> Result<bool, ConformanceError> {
    let offset = Point::new(20, 30);
    let size = Size::new(120, 80);
    match app.open_popup(offset, size).await {
        Err(AppError::Unsupported(_)) => return Ok(false),
        other => other?,
    }
    let popup = step("a popup", async {
        while let Some(event) = events.next().await {
            if let Event::WindowAdded(window) = event
                && matches!(window.kind, WindowKind::Popup | WindowKind::Tooltip)
            {
                return Ok(window);
            }
        }
        Err(ConformanceError::NoWindow)
    })
    .await??;
    if popup.parent != Some(parent.id) || !near(popup.offset, offset) || popup.size != size {
        return Err(ConformanceError::Unexpected(format!(
            "asked for a {size:?} popup of {:?} at {offset:?}; got {popup:?}",
            parent.id
        )));
    }
    let shot = step("a screenshot", client.screenshot(Some(popup.id))).await??;
    if !shows_grid(&shot.frame) {
        return Err(ConformanceError::NoGrid(
            shot.frame.width(),
            shot.frame.height(),
        ));
    }
    Ok(true)
}

/// A close request reaches the app, which closes the window, and the host
/// reports it gone or waiting for the app.
pub async fn check_close(
    client: &Client,
    events: &mut Events,
    probe: &mut impl Probe,
    window: &WindowInfo,
) -> Result<(), ConformanceError> {
    client.close_window(window.id)?;
    let mut closed = false;
    collect(probe, |event| {
        closed |= event == AppEvent::Closed;
        closed
    })
    .await;
    if !closed {
        return Err(ConformanceError::Unexpected(
            "the app never closed the window".into(),
        ));
    }
    step("the window to go", async {
        while let Some(event) = events.next().await {
            match event {
                Event::WindowRemoved(id) if id == window.id => return Ok(()),
                Event::Lock { window: id, state }
                    if id == window.id
                        && matches!(state, LockState::Waiting | LockState::Closed) =>
                {
                    return Ok(());
                }
                _ => {}
            }
        }
        Err(ConformanceError::Client(ClientError::Closed))
    })
    .await?
}

/// An app that exits and starts again gets its main window's old id back:
/// clients see the window change, not a new one, and it shows the grid.
pub async fn check_restart(
    client: &Client,
    events: &mut Events,
    app: &mut impl AppDriver,
    main: &WindowInfo,
) -> Result<(), ConformanceError> {
    app.restart().await?;
    step("the window to come back", async {
        while let Some(event) = events.next().await {
            match event {
                Event::WindowAdded(window) if window.kind == WindowKind::Toplevel => {
                    return Err(ConformanceError::Unexpected(format!(
                        "the restarted app's window came as a new one: {window:?}"
                    )));
                }
                Event::WindowChanged(window)
                    if window.id == main.id
                        && window.size.is_nonzero()
                        && !window.lock.is_locked() =>
                {
                    return Ok(());
                }
                _ => {}
            }
        }
        Err(ConformanceError::Client(ClientError::Closed))
    })
    .await??;
    let shot = step("a screenshot", client.screenshot(Some(main.id))).await??;
    if !shows_grid(&shot.frame) {
        return Err(ConformanceError::NoGrid(
            shot.frame.width(),
            shot.frame.height(),
        ));
    }
    Ok(())
}

/// A frozen lane shows its windows Frozen; after the thaw the app is still
/// there, input reaches it again, and the picture it draws for it reaches a
/// viewer as a fresh frame. The app must draw a different picture for each
/// input, as the fixture does. `freeze` stops (`true`) and continues the
/// app's processes, as the daemon does around telling the host.
pub async fn check_freeze_and_thaw(
    control: &Client,
    viewer: &Client,
    viewer_events: &mut Events,
    probe: &mut impl Probe,
    window: &WindowInfo,
    mut freeze: impl FnMut(bool),
) -> Result<(), ConformanceError> {
    freeze(true);
    control.lane_frozen(true)?;
    lock_becomes(viewer_events, window.id, LockState::Frozen).await?;
    // Long enough for dozens of frame callbacks, had the host kept sending them.
    tokio::time::sleep(Duration::from_secs(1)).await;
    freeze(false);
    control.lane_frozen(false)?;
    step("the thaw", async {
        while let Some(event) = viewer_events.next().await {
            match event {
                Event::Lock { window: id, state } if id == window.id && !state.is_locked() => {
                    return Ok(());
                }
                Event::WindowRemoved(id) if id == window.id => {
                    return Err(ConformanceError::Unexpected(
                        "the window went while the lane was frozen".into(),
                    ));
                }
                _ => {}
            }
        }
        Err(ConformanceError::Client(ClientError::Closed))
    })
    .await??;
    let target = cell_centre(0, 0, window.size);
    viewer.click(window.id, target, Buttons::LEFT)?;
    let mut pressed = false;
    collect(probe, |event| {
        pressed |= matches!(event, AppEvent::Pressed(at) if near(at, target));
        pressed
    })
    .await;
    if !pressed {
        return Err(ConformanceError::Unexpected(
            "a click after the thaw never arrived".into(),
        ));
    }
    step("a frame after the thaw", async {
        while let Some(event) = viewer_events.next().await {
            if let Event::Frame(frame) = event
                && frame.window == window.id
            {
                return Ok(());
            }
        }
        Err(ConformanceError::Client(ClientError::Closed))
    })
    .await?
}

/// Clipboard text goes both ways: a viewer's reaches the app, and the app's
/// reaches the viewer.
pub async fn check_clipboard(
    viewer: &Client,
    viewer_events: &mut Events,
    app: &mut impl AppDriver,
) -> Result<(), ConformanceError> {
    let ours = "acme from a viewer";
    viewer.clipboard(ours)?;
    let deadline = tokio::time::Instant::now() + STEP_TIMEOUT;
    loop {
        // The text reaches the app's display some time after the viewer sent
        // it: the host passes clipboard text on at most every 200 ms, and an
        // X server hears of it after the host. Until then the app reads the
        // old text, or none, which some toolkits report as an error.
        let last = match app.paste().await {
            Ok(text) if text == ours => break,
            Ok(text) => format!("the app read {text:?}"),
            Err(AppError::Failed(error)) => format!("the app reports: {error}"),
            Err(error) => return Err(error.into()),
        };
        if tokio::time::Instant::now() >= deadline {
            return Err(ConformanceError::Unexpected(format!(
                "the viewer's clipboard never reached the app within {} s; last, {last}",
                STEP_TIMEOUT.as_secs()
            )));
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let theirs = "acme from the app";
    app.copy(theirs).await?;
    step("the app's clipboard", async {
        while let Some(event) = viewer_events.next().await {
            if let Event::Clipboard(text) = event
                && text == theirs
            {
                return Ok(());
            }
        }
        Err(ConformanceError::Client(ClientError::Closed))
    })
    .await?
}

/// A press where the app starts a move reaches viewers as a move notice of
/// that window, from where the pointer grabbed it. `client` presses and
/// `events` are a viewer's, since tools get no move notices; `client` may be
/// the tool that sent the checks' other input, so no viewer has to wait for
/// the input arbiter to let it in.
pub async fn check_move_notice(
    client: &Client,
    events: &mut Events,
    app: &mut impl AppDriver,
    window: &WindowInfo,
) -> Result<(), ConformanceError> {
    app.arm_move().await?;
    let at = cell_centre(1, 0, window.size);
    let press = |buttons| Pointer {
        window: window.id,
        position: at,
        buttons,
        screen_delta: None,
    };
    client.pointer(press(Buttons::LEFT))?;
    let notice = step("a move notice", async {
        while let Some(event) = events.next().await {
            if let Event::MoveResizeStarted(notice) = event {
                return Ok(notice);
            }
        }
        Err(ConformanceError::Client(ClientError::Closed))
    })
    .await;
    client.pointer(press(Buttons::NONE))?;
    let notice = notice??;
    if notice.window != window.id || notice.edge.is_some() || !near(notice.grab, at) {
        return Err(ConformanceError::Unexpected(format!(
            "pressed {:?} at {at:?} to move it; the notice was {notice:?}",
            window.id
        )));
    }
    Ok(())
}

/// The window titled `title`, as it appears.
async fn window_titled(events: &mut Events, title: &str) -> Result<WindowInfo, ConformanceError> {
    step("a window", async {
        while let Some(event) = events.next().await {
            if let Event::WindowAdded(window) | Event::WindowChanged(window) = event
                && window.title == title
                && window.size.is_nonzero()
            {
                return Ok(window);
            }
        }
        Err(ConformanceError::NoWindow)
    })
    .await?
}

/// Waits until `window` shows `state`.
async fn lock_becomes(
    events: &mut Events,
    window: WindowId,
    state: LockState,
) -> Result<(), ConformanceError> {
    step("the lock state", async {
        while let Some(event) = events.next().await {
            if let Event::Lock {
                window: id,
                state: now,
            } = event
                && id == window
                && now == state
            {
                return Ok(());
            }
        }
        Err(ConformanceError::Client(ClientError::Closed))
    })
    .await?
}

/// Runs every check in order against the host `client` is connected to as a
/// tool, stopping at the first failure.
pub async fn run(
    client: &Client,
    events: &mut Events,
    probe: &mut impl Probe,
) -> Result<(), ConformanceError> {
    let window = find_window(client, events).await?;
    let shot = step("a screenshot", client.screenshot(Some(window.id))).await??;
    let size = Size::new(shot.frame.width(), shot.frame.height());
    if !shows_grid(&shot.frame) {
        return Err(ConformanceError::NoGrid(size.width, size.height));
    }

    let target = cell_centre(1, 1, size);
    client.click(window.id, target, Buttons::LEFT)?;
    step("the click to apply", client.sync()).await??;
    let mut presses = Vec::new();
    collect(probe, |event| match event {
        AppEvent::Pressed(at) => {
            presses.push(at);
            presses.iter().any(|at| near(*at, target))
        }
        _ => false,
    })
    .await;
    if !presses.iter().any(|at| near(*at, target)) {
        return Err(ConformanceError::ClickMissed {
            expected: target,
            got: presses,
        });
    }

    client.text(window.id, TYPED)?;
    step("the text to apply", client.sync()).await??;
    let mut typed = String::new();
    let mut down = HeldKeys::default();
    collect(probe, |event| {
        down.see(&event);
        if let AppEvent::Text(text) = event {
            typed.push_str(&text);
        }
        typed.contains(TYPED) && down.none()
    })
    .await;
    if !typed.contains(TYPED) {
        return Err(ConformanceError::TextMissed {
            expected: TYPED,
            got: typed,
        });
    }

    let wanted = Size::new(
        size.width.saturating_sub(40).max(100),
        size.height.saturating_sub(30).max(100),
    );
    let request = client.resize(window.id, wanted)?;
    step("the resize to apply", async {
        while let Some(event) = events.next().await {
            if let Event::ResizeApplied {
                window: id,
                request: answered,
                ..
            } = event
                && id == window.id
                && answered == request
            {
                return Ok(());
            }
        }
        Err(ConformanceError::Client(ClientError::Closed))
    })
    .await??;
    step("a frame after the resize", client.sync()).await??;
    let after = step("a screenshot", client.screenshot(Some(window.id))).await??;
    let got = Size::new(after.frame.width(), after.frame.height());
    if got != wanted {
        return Err(ConformanceError::ResizeNotApplied { wanted, got });
    }
    // The app's own report of the new size, so the next check does not
    // read it.
    let mut reported = false;
    collect(probe, |event| {
        reported |= matches!(event, AppEvent::Resized(_));
        reported
    })
    .await;
    if !reported {
        return Err(ConformanceError::Unexpected(format!(
            "the window took {got:?}, and the app never reported a new size"
        )));
    }
    Ok(())
}

/// The keys an app reported down and not up yet. A check that sent keys
/// reads until every one it saw go down came up, so the releases its input
/// caused are not left for the next check to read.
#[derive(Debug, Default)]
struct HeldKeys(Vec<KeyCode>);

impl HeldKeys {
    /// Takes `event` into account.
    fn see(&mut self, event: &AppEvent) {
        if let AppEvent::Key { code, down } = event {
            if *down {
                self.0.push(*code);
            } else if let Some(at) = self.0.iter().position(|held| held == code) {
                self.0.remove(at);
            }
        }
    }

    /// Whether no key is down.
    fn none(&self) -> bool {
        self.0.is_empty()
    }
}

/// Runs `future` for at most [`STEP_TIMEOUT`].
async fn step<T>(
    what: &'static str,
    future: impl Future<Output = T>,
) -> Result<T, ConformanceError> {
    tokio::time::timeout(STEP_TIMEOUT, future)
        .await
        .map_err(|_| ConformanceError::Timeout(what))
}

/// The first top-level window with a size, from the welcome or as it appears.
async fn find_window(client: &Client, events: &mut Events) -> Result<WindowInfo, ConformanceError> {
    let usable = |w: &WindowInfo| {
        w.kind == WindowKind::Toplevel && w.parent.is_none() && w.size.is_nonzero()
    };
    if let Some(window) = client.welcome().windows.iter().find(|w| usable(w)) {
        return Ok(window.clone());
    }
    step("a window", async {
        while let Some(event) = events.next().await {
            if let Event::WindowAdded(window) | Event::WindowChanged(window) = event
                && usable(&window)
            {
                return Ok(window);
            }
        }
        Err(ConformanceError::NoWindow)
    })
    .await?
}

/// Feeds reports to `done` until it says so or the probe stays quiet for a
/// whole [`STEP_TIMEOUT`].
async fn collect(probe: &mut impl Probe, mut done: impl FnMut(AppEvent) -> bool) {
    let deadline = tokio::time::Instant::now() + STEP_TIMEOUT;
    while tokio::time::Instant::now() < deadline {
        for event in probe.events().await {
            if done(event) {
                return;
            }
        }
    }
}

/// Whether two points are at most a pixel apart on each axis, for backends
/// that round through another coordinate system.
fn near(a: Point, b: Point) -> bool {
    (a.x - b.x).abs() <= 1 && (a.y - b.y).abs() <= 1
}

/// A [`Probe`] over a test pattern's echoes of one window.
#[derive(Debug)]
pub struct TestPatternProbe {
    handle: TestPatternHandle,
    window: WindowId,
    seen: usize,
}

impl TestPatternProbe {
    /// A probe of `window` that reports echoes from now on.
    pub fn new(handle: TestPatternHandle, window: WindowId) -> Self {
        let seen = handle.echoes().len();
        Self {
            handle,
            window,
            seen,
        }
    }
}

impl Probe for TestPatternProbe {
    /// The pattern's echoes since the last call. The pattern records input
    /// as the host hands it over, so after a sync nothing is left to wait for;
    /// an empty answer still yields a tick so a caller's loop moves on.
    async fn events(&mut self) -> Vec<AppEvent> {
        let echoes = self.handle.echoes();
        let new = echoes.get(self.seen..).unwrap_or_default().to_vec();
        self.seen = echoes.len();
        if new.is_empty() {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        new.into_iter()
            .filter_map(|echo| match echo {
                Echo::Pressed {
                    window, position, ..
                } if window == self.window => Some(AppEvent::Pressed(position)),
                Echo::Text { window, text } if window == self.window => Some(AppEvent::Text(text)),
                Echo::Resized { window, size } if window == self.window => {
                    Some(AppEvent::Resized(size))
                }
                _ => None,
            })
            .collect()
    }
}
