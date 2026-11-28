//! The `devlanes-gui-fixture` app as a [`Probe`] and [`AppDriver`]: it is
//! started with the unit's variables a backend reported, its lines are read
//! into [`AppEvent`]s, and its commands open windows, copy and paste.

use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use devlanes_gui_proto::{KeyCode, Point, Size, keys};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStdin, Command};
use tokio::sync::mpsc;

use super::{AppDriver, AppError, AppEvent, Probe, STEP_TIMEOUT};

/// The title the fixture is started with; its windows are this plus their
/// number.
pub const TITLE: &str = "acme fixture";

/// Variables a fixture never inherits from the test: a test machine's own
/// display (WSLg's, a developer's desktop) must never get its windows.
const DISPLAY_VARIABLES: [&str; 3] = ["DISPLAY", "WAYLAND_DISPLAY", "WAYLAND_SOCKET"];

/// A running fixture app.
#[derive(Debug)]
pub struct FixtureApp {
    program: PathBuf,
    args: Vec<String>,
    env: Vec<(String, Option<String>)>,
    child: Child,
    stdin: ChildStdin,
    lines: mpsc::UnboundedReceiver<String>,
    /// Lines a driver call read past, for the probe.
    backlog: VecDeque<String>,
    /// The number the next window the app opens gets.
    next_window: usize,
}

impl FixtureApp {
    /// Starts `program` with `args` (`--size`, `--focus-delay`) and the
    /// variables `env` names, `None` removing one; it never keeps the test's
    /// own display variables.
    pub async fn start(
        program: &Path,
        args: &[&str],
        env: &[(String, Option<String>)],
    ) -> Result<Self, AppError> {
        let args: Vec<String> = args.iter().map(|arg| (*arg).to_owned()).collect();
        let (child, stdin, lines) = spawn(program, &args, env)?;
        let mut app = Self {
            program: program.to_owned(),
            args,
            env: env.to_vec(),
            child,
            stdin,
            lines,
            backlog: VecDeque::new(),
            next_window: 2,
        };
        app.wait_for("open its window", |line| line.starts_with("opened 1 "))
            .await?;
        Ok(app)
    }

    /// The app's process id.
    pub fn pid(&self) -> Option<u32> {
        self.child.id()
    }

    /// Ends the app and waits for it.
    pub async fn stop(&mut self) {
        // Already gone is fine.
        let _ = self.child.start_kill();
        let _ = tokio::time::timeout(STEP_TIMEOUT, self.child.wait()).await;
    }

    /// Sends one command line.
    async fn send(&mut self, line: &str) -> Result<(), AppError> {
        self.stdin.write_all(format!("{line}\n").as_bytes()).await?;
        self.stdin.flush().await?;
        Ok(())
    }

    /// Reads lines until `wanted` takes one, keeping the others for the
    /// probe; an `error` line fails at once.
    async fn wait_for(
        &mut self,
        what: &'static str,
        mut wanted: impl FnMut(&str) -> bool,
    ) -> Result<String, AppError> {
        let deadline = tokio::time::Instant::now() + STEP_TIMEOUT;
        loop {
            let line = tokio::time::timeout_at(deadline, self.lines.recv())
                .await
                .map_err(|_| AppError::NoAnswer(what))?
                .ok_or(AppError::NoAnswer(what))?;
            if let Some(error) = line.strip_prefix("error ") {
                return Err(match error {
                    "popups need X11" => AppError::Unsupported("open popups"),
                    other => AppError::Failed(other.to_owned()),
                });
            }
            if wanted(&line) {
                return Ok(line);
            }
            self.backlog.push_back(line);
        }
    }
}

impl Drop for FixtureApp {
    /// The process ends with the test.
    fn drop(&mut self) {
        let _ = self.child.start_kill();
    }
}

/// Starts the app with its output read line by line into a channel.
fn spawn(
    program: &Path,
    args: &[String],
    env: &[(String, Option<String>)],
) -> Result<(Child, ChildStdin, mpsc::UnboundedReceiver<String>), AppError> {
    let mut command = Command::new(program);
    command
        .args(args)
        .arg("--title")
        .arg(TITLE)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .kill_on_drop(true);
    for name in DISPLAY_VARIABLES {
        command.env_remove(name);
    }
    for (name, value) in env {
        match value {
            Some(value) => command.env(name, value),
            None => command.env_remove(name),
        };
    }
    let mut child = command.spawn()?;
    let (Some(stdin), Some(stdout)) = (child.stdin.take(), child.stdout.take()) else {
        return Err(AppError::Failed("no pipes to the app".into()));
    };
    let (tx, rx) = mpsc::unbounded_channel();
    tokio::spawn(async move {
        let mut lines = BufReader::new(stdout).lines();
        while let Ok(Some(line)) = lines.next_line().await {
            // A failing test shows what the app saw; a passing one hides it.
            eprintln!("fixture: {line}");
            if tx.send(line).is_err() {
                break;
            }
        }
    });
    Ok((child, stdin, rx))
}

/// What a line of the app's first window means, if anything checks it.
fn event(line: &str) -> Option<AppEvent> {
    let mut words = line.splitn(3, ' ');
    let (kind, window, rest) = (
        words.next()?,
        words.next()?,
        words.next().unwrap_or_default(),
    );
    if kind == "closed" {
        return Some(AppEvent::Closed);
    }
    if kind == "clipboard" {
        let text = line.strip_prefix("clipboard ")?;
        return serde_json::from_str(text).ok().map(AppEvent::Clipboard);
    }
    if window != "1" {
        return None;
    }
    let numbers: Vec<i64> = rest
        .split(' ')
        .filter_map(|word| word.parse().ok())
        .collect();
    match kind {
        "pressed" => Some(AppEvent::Pressed(Point::new(
            *numbers.first()? as i32,
            *numbers.get(1)? as i32,
        ))),
        "resized" => Some(AppEvent::Resized(Size::new(
            *numbers.first()? as u32,
            *numbers.get(1)? as u32,
        ))),
        "text" => serde_json::from_str(rest).ok().map(AppEvent::Text),
        "key" => {
            let (state, name) = rest.split_once(' ')?;
            Some(AppEvent::Key {
                code: key_code(name)?,
                down: state == "down",
            })
        }
        _ => None,
    }
}

/// The HID code of a key by winit's name for it, for the keys the checks
/// press.
fn key_code(name: &str) -> Option<KeyCode> {
    if let Some(letter) = name.strip_prefix("Key") {
        return keys::letter(*letter.as_bytes().first()?);
    }
    if let Some(digit) = name.strip_prefix("Digit") {
        return keys::digit(*digit.as_bytes().first()?);
    }
    Some(match name {
        "ShiftLeft" => keys::SHIFT_LEFT,
        "ShiftRight" => keys::SHIFT_RIGHT,
        "ControlLeft" => keys::CONTROL_LEFT,
        "ControlRight" => keys::CONTROL_RIGHT,
        "AltLeft" => keys::ALT_LEFT,
        "AltRight" => keys::ALT_RIGHT,
        "Enter" => keys::ENTER,
        "Escape" => keys::ESCAPE,
        "Space" => keys::SPACE,
        _ => return None,
    })
}

impl Probe for FixtureApp {
    /// The lines since the last call that a check reads, waiting up to
    /// 100 ms for one when none came yet.
    async fn events(&mut self) -> Vec<AppEvent> {
        let mut lines: Vec<String> = self.backlog.drain(..).collect();
        while let Ok(line) = self.lines.try_recv() {
            lines.push(line);
        }
        if lines.is_empty()
            && let Ok(Some(line)) =
                tokio::time::timeout(Duration::from_millis(100), self.lines.recv()).await
        {
            lines.push(line);
        }
        lines.iter().filter_map(|line| event(line)).collect()
    }
}

impl AppDriver for FixtureApp {
    /// `open`, then its `opened` line.
    async fn open_window(&mut self, size: Size) -> Result<String, AppError> {
        let number = self.next_window;
        self.next_window += 1;
        self.send(&format!("open {}x{}", size.width, size.height))
            .await?;
        let opened = format!("opened {number} ");
        self.wait_for("open a window", |line| line.starts_with(&opened))
            .await?;
        Ok(format!("{TITLE} {number}"))
    }

    /// `popup 1 X Y SIZE`, then its `opened` line; X11 only.
    async fn open_popup(&mut self, offset: Point, size: Size) -> Result<(), AppError> {
        let number = self.next_window;
        self.send(&format!(
            "popup 1 {} {} {}x{}",
            offset.x, offset.y, size.width, size.height
        ))
        .await?;
        let opened = format!("opened {number} ");
        self.wait_for("open a popup", |line| line.starts_with(&opened))
            .await?;
        self.next_window += 1;
        Ok(())
    }

    /// Ends the process and starts it again with the same arguments.
    async fn restart(&mut self) -> Result<(), AppError> {
        self.stop().await;
        let (child, stdin, lines) = spawn(&self.program, &self.args, &self.env)?;
        self.child = child;
        self.stdin = stdin;
        self.lines = lines;
        self.backlog.clear();
        self.next_window = 2;
        self.wait_for("open its window again", |line| {
            line.starts_with("opened 1 ")
        })
        .await?;
        Ok(())
    }

    /// `copy TEXT`, then its `copied` line.
    async fn copy(&mut self, text: &str) -> Result<(), AppError> {
        self.send(&format!("copy {text}")).await?;
        self.wait_for("copy", |line| line.starts_with("copied "))
            .await?;
        Ok(())
    }

    /// `paste`, then its `clipboard` line.
    async fn paste(&mut self) -> Result<String, AppError> {
        self.send("paste").await?;
        let line = self
            .wait_for("paste", |line| line.starts_with("clipboard "))
            .await?;
        let text = line.strip_prefix("clipboard ").unwrap_or_default();
        serde_json::from_str(text).map_err(|error| AppError::Failed(error.to_string()))
    }

    /// `drag 1`, then its `armed` line.
    async fn arm_move(&mut self) -> Result<(), AppError> {
        self.send("drag 1").await?;
        self.wait_for("arm a move", |line| line == "armed 1")
            .await?;
        Ok(())
    }

    /// The first window's title.
    fn first_title(&self) -> String {
        format!("{TITLE} 1")
    }
}
