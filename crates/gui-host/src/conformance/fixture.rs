//! The `devlanes-gui-fixture` app as a [`Probe`] and [`AppDriver`]: it is
//! started with the unit's variables a backend reported, its lines are read
//! into [`AppEvent`]s, and its commands open windows, copy and paste.

use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, Mutex};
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

/// How many of the app's last standard error lines a failure quotes.
const STDERR_TAIL: usize = 20;

/// A running fixture app.
#[derive(Debug)]
pub struct FixtureApp {
    program: PathBuf,
    args: Vec<String>,
    env: Vec<(String, Option<String>)>,
    /// The `--title` it runs with: [`TITLE`] unless `args` name another.
    title: String,
    child: Child,
    stdin: ChildStdin,
    lines: mpsc::UnboundedReceiver<String>,
    /// The app's last lines of standard error, for a failure to quote.
    stderr: Arc<Mutex<VecDeque<String>>>,
    /// Lines a driver call read past, for the probe.
    backlog: VecDeque<String>,
    /// The number the next window the app opens gets.
    next_window: usize,
}

impl FixtureApp {
    /// Starts `program` with `args` (`--size`, `--focus-delay`,
    /// `--decorations`, `--title`) and the variables `env` names, `None`
    /// removing one; it never keeps the test's own display variables. An
    /// app that exits before its window opens fails with its exit status and
    /// the end of its standard error, which names what it lacked (a display,
    /// a library).
    pub async fn start(
        program: &Path,
        args: &[&str],
        env: &[(String, Option<String>)],
    ) -> Result<Self, AppError> {
        let mut args: Vec<String> = args.iter().map(|arg| (*arg).to_owned()).collect();
        let title = match args.iter().position(|arg| arg == "--title") {
            Some(at) => args.get(at + 1).cloned().unwrap_or_default(),
            None => {
                args.extend(["--title".to_owned(), TITLE.to_owned()]);
                TITLE.to_owned()
            }
        };
        let (child, stdin, lines, stderr) = spawn(program, &args, env)?;
        let mut app = Self {
            program: program.to_owned(),
            args,
            env: env.to_vec(),
            title,
            child,
            stdin,
            lines,
            stderr,
            backlog: VecDeque::new(),
            next_window: 2,
        };
        let opened = app
            .wait_for("open its window", |line| line.starts_with("opened 1 "))
            .await;
        match opened {
            Ok(_) => Ok(app),
            Err(error) => Err(app.why(error).await),
        }
    }

    /// `error`, or the app's exit status and the end of its standard error
    /// when it has exited.
    async fn why(&mut self, error: AppError) -> AppError {
        let status = tokio::time::timeout(Duration::from_secs(2), self.child.wait()).await;
        let Ok(Ok(status)) = status else {
            return error;
        };
        // The reader may still be at the last lines.
        tokio::time::sleep(Duration::from_millis(100)).await;
        let tail: Vec<String> = lock(&self.stderr).iter().cloned().collect();
        AppError::Failed(format!(
            "the app exited ({status}) before it opened its window; its standard error ends with: {}",
            tail.join(" | ")
        ))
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

/// The app's pipes once it runs: its standard input, its output lines, and
/// the end of its standard error.
type Spawned = (
    Child,
    ChildStdin,
    mpsc::UnboundedReceiver<String>,
    Arc<Mutex<VecDeque<String>>>,
);

/// Locks `tail`, also after a panic elsewhere.
fn lock(tail: &Mutex<VecDeque<String>>) -> std::sync::MutexGuard<'_, VecDeque<String>> {
    tail.lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// Starts the app with its output read line by line into a channel, and its
/// standard error passed on to the test's with the last lines kept.
fn spawn(
    program: &Path,
    args: &[String],
    env: &[(String, Option<String>)],
) -> Result<Spawned, AppError> {
    let mut command = Command::new(program);
    command
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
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
    let (Some(stdin), Some(stdout), Some(stderr)) =
        (child.stdin.take(), child.stdout.take(), child.stderr.take())
    else {
        return Err(AppError::Failed("no pipes to the app".into()));
    };
    let tail = Arc::new(Mutex::new(VecDeque::new()));
    let kept = tail.clone();
    tokio::spawn(async move {
        let mut lines = BufReader::new(stderr).lines();
        while let Ok(Some(line)) = lines.next_line().await {
            eprintln!("fixture stderr: {line}");
            let mut tail = lock(&kept);
            if tail.len() == STDERR_TAIL {
                tail.pop_front();
            }
            tail.push_back(line);
        }
    });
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
    Ok((child, stdin, rx, tail))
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
        Ok(format!("{} {number}", self.title))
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
        let (child, stdin, lines, stderr) = spawn(&self.program, &self.args, &self.env)?;
        self.child = child;
        self.stdin = stdin;
        self.lines = lines;
        self.stderr = stderr;
        self.backlog.clear();
        self.next_window = 2;
        let opened = self
            .wait_for("open its window again", |line| {
                line.starts_with("opened 1 ")
            })
            .await;
        match opened {
            Ok(_) => Ok(()),
            Err(error) => Err(self.why(error).await),
        }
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
        format!("{} 1", self.title)
    }
}
