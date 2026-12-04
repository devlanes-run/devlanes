//! The TUI's unit pane at every size: the real TUI runs in a pseudo-terminal
//! against the real daemon, and its screen is read back through vt100. Lines
//! printed before a zoom, an unzoom or a window resize must show re-wrapped at
//! the pane's new width and fill its rows. `devlanes attach` is driven the
//! same way.

use std::{
    io::{Read, Write},
    num::NonZeroU16,
    sync::{Arc, Mutex},
    thread,
    time::{Duration, Instant},
};

use devlanes_e2e::{Error, Lab, Result};
use portable_pty::{CommandBuilder, MasterPty, PtySize, native_pty_system};

use crate::BUDGET;

/// Size of the outer terminal the TUI starts in; zoomed, the pane is 200x45.
const COLUMNS: u16 = 203;
const ROWS: u16 = 50;
/// Width of the zoomed pane at `COLUMNS`.
const ZOOMED: usize = 200;
/// Outer terminal size after the window resize.
const RESIZED: (u16, u16) = (160, 40);
/// Length of every line the services print: wider than the unzoomed pane,
/// narrower than the zoomed one.
const LINE: usize = 180;
/// Lines a service prints at once before it slows down.
const BURST: usize = 150;
/// How long the pane may take to settle after a key or a resize.
const SETTLE: Duration = Duration::from_secs(6);

/// A service printing numbered `LINE`-character lines like a dev server: a
/// burst of `BURST` at startup, then one every 4 s, so nothing new arrives to
/// push old rows off the pane. Lines end in `END`.
fn service(name: &str, prefix: char, pty: bool) -> String {
    let fill = "abcdefghij"
        .repeat(LINE)
        .chars()
        .take(LINE - 10)
        .collect::<String>();
    format!(
        "  {name}:\n    run: 'i=0; while :; do i=$((i+1)); printf \"{prefix}%05d {fill}END\\n\" $i; \
         if [ $i -ge {BURST} ]; then sleep 4; fi; done'\n    pty: {pty}\n"
    )
}

/// vt100 sizes are nonzero.
fn cells(value: u16) -> NonZeroU16 {
    NonZeroU16::new(value).unwrap_or(NonZeroU16::MIN)
}

/// The real TUI in a pseudo-terminal, with its screen parsed as it draws.
struct Tui {
    screen: Arc<Mutex<vt100::Parser>>,
    writer: Arc<Mutex<Box<dyn Write + Send>>>,
    master: Box<dyn MasterPty + Send>,
    child: Box<dyn portable_pty::Child + Send + Sync>,
}

impl Tui {
    /// Runs `devlanes ui` in the lab's repository at `COLUMNS`x`ROWS`, with
    /// the first-launch welcome already dismissed so keys reach the TUI.
    fn open(lab: &Lab) -> Result<Self> {
        std::fs::write(
            lab.home().join("notices.json"),
            r#"{"dismissed":["tui-first-run"]}"#,
        )
        .map_err(setup)?;
        Self::run(lab, &["ui"], (COLUMNS, ROWS))
    }

    /// Runs `devlanes <args>` in the lab's repository in a pseudo-terminal of
    /// `columns`x`rows`.
    fn run(lab: &Lab, args: &[&str], (columns, rows): (u16, u16)) -> Result<Self> {
        let pair = native_pty_system()
            .openpty(PtySize {
                rows,
                cols: columns,
                pixel_width: 0,
                pixel_height: 0,
            })
            .map_err(setup)?;
        let template = lab.command(lab.repo(), args)?;
        let mut command = CommandBuilder::new(template.get_program());
        command.args(template.get_args());
        command.cwd(lab.repo());
        command.env_clear();
        for (key, value) in template.get_envs() {
            if let Some(value) = value {
                command.env(key, value);
            }
        }
        command.env("TERM", "xterm-256color");
        let child = pair.slave.spawn_command(command).map_err(setup)?;
        drop(pair.slave);
        if let Some(pid) = child.process_id() {
            lab.track(pid.cast_signed());
        }
        let screen = Arc::new(Mutex::new(vt100::Parser::new(
            cells(rows),
            cells(columns),
            0,
        )));
        let mut reader = pair.master.try_clone_reader().map_err(setup)?;
        let writer = Arc::new(Mutex::new(pair.master.take_writer().map_err(setup)?));
        let (parsed, answer) = (screen.clone(), writer.clone());
        // Ends when the TUI exits and the pseudo-terminal closes.
        thread::spawn(move || {
            let mut buffer = [0; 8192];
            while let Ok(read) = reader.read(&mut buffer) {
                if read == 0 {
                    break;
                }
                let chunk = &buffer[..read];
                let Ok(mut parser) = parsed.lock() else {
                    break;
                };
                parser.process(chunk);
                // crossterm asks for the cursor position at startup and fails
                // without an answer.
                if chunk.windows(4).any(|w| w == b"\x1b[6n") {
                    let (row, column) = parser.screen().cursor_position();
                    let reply = format!("\x1b[{};{}R", row + 1, column + 1);
                    if let Ok(mut writer) = answer.lock() {
                        let _ = writer.write_all(reply.as_bytes());
                        let _ = writer.flush();
                    }
                }
            }
        });
        Ok(Self {
            screen,
            writer,
            master: pair.master,
            child,
        })
    }

    /// Types `bytes` as if from the keyboard.
    fn keys(&mut self, bytes: &[u8]) -> Result<()> {
        let mut writer = self.writer.lock().unwrap_or_else(|e| e.into_inner());
        writer.write_all(bytes)?;
        writer.flush()?;
        Ok(())
    }

    /// Resizes the window, as a user dragging it would.
    fn resize(&mut self, (columns, rows): (u16, u16)) -> Result<()> {
        self.screen
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .screen_mut()
            .set_size(cells(rows), cells(columns));
        self.master
            .resize(PtySize {
                rows,
                cols: columns,
                pixel_width: 0,
                pixel_height: 0,
            })
            .map_err(setup)
    }

    /// The screen as text with row numbers, for failure messages.
    fn dump(&self) -> String {
        let parser = self.screen.lock().unwrap_or_else(|e| e.into_inner());
        let columns = parser.screen().size().1.get();
        parser
            .screen()
            .rows(0, columns)
            .enumerate()
            .map(|(i, row)| format!("{i:>2}|{}", row.trim_end()))
            .collect::<Vec<_>>()
            .join("\n")
    }

    /// The unit pane, the box at the right edge: its text width and the text
    /// of each row inside it, without trailing blanks.
    fn pane(&self) -> Option<(usize, Vec<String>)> {
        let parser = self.screen.lock().unwrap_or_else(|e| e.into_inner());
        let screen = parser.screen();
        let (rows, columns) = (screen.size().0.get(), screen.size().1.get());
        let at = |row: u16, column: u16| {
            screen
                .cell(row, column)
                .map(|cell| cell.contents().to_owned())
                .unwrap_or_default()
        };
        let right = columns - 1;
        let bottom = (2..rows).find(|&row| at(row, right) == "┘")?;
        let left = (0..right).rev().find(|&column| at(bottom, column) == "└")?;
        let top = (0..bottom).rev().find(|&row| at(row, left) == "┌")?;
        // A border and a blank column on the left, a border on the right.
        let width = right.checked_sub(left + 2)?;
        let text = screen
            .rows(left + 2, width)
            .skip(usize::from(top) + 1)
            .take(usize::from(bottom - top - 1))
            .map(|row| row.trim_end().to_owned())
            .collect();
        Some((usize::from(width), text))
    }

    /// Waits until the whole screen, `width` columns wide, holds the service's
    /// lines as [`filled_problem`] wants them. Otherwise says what is wrong,
    /// with the screen.
    fn screen_unfilled(&self, prefix: char, width: usize) -> Option<String> {
        let start = Instant::now();
        loop {
            let rows: Vec<String> = {
                let parser = self.screen.lock().unwrap_or_else(|e| e.into_inner());
                let columns = parser.screen().size().1.get();
                parser
                    .screen()
                    .rows(0, columns)
                    .map(|row| row.trim_end().to_owned())
                    .collect()
            };
            let problem = filled_problem(width, &rows, prefix)?;
            if start.elapsed() > SETTLE {
                return Some(format!("{problem}\n{}", self.dump()));
            }
            thread::sleep(Duration::from_millis(100));
        }
    }

    /// The pane's width once its box is whole on the screen. The TUI repaints in
    /// pieces, so the box can lack its bottom corner right after a unit's output
    /// first shows.
    fn wait_for_pane(&self) -> Result<usize> {
        let start = Instant::now();
        loop {
            if let Some((width, _)) = self.pane() {
                return Ok(width);
            }
            if start.elapsed() > SETTLE {
                return Err(Error::Unexpected(format!("no pane\n{}", self.dump())));
            }
            thread::sleep(Duration::from_millis(100));
        }
    }

    /// Says which line the pane shows more than once or out of order, with
    /// the screen; the service numbers its lines one by one.
    fn repeated(&self, stage: &str, prefix: char) -> Option<String> {
        let (_, rows) = self.pane()?;
        let numbers: Vec<u32> = rows
            .iter()
            .filter(|row| starts_line(row, prefix))
            .filter_map(|row| row.get(1..6)?.parse().ok())
            .collect();
        let pair = numbers.windows(2).find(|pair| pair[1] != pair[0] + 1)?;
        Some(format!(
            "{stage}: line {} follows line {}\n{}",
            pair[1],
            pair[0],
            self.dump()
        ))
    }

    /// Waits for `text` anywhere on the screen.
    fn wait_for_text(&self, text: &str) -> Result<()> {
        let start = Instant::now();
        while !self.dump().contains(text) {
            if start.elapsed() > Duration::from_secs(20) {
                return Err(Error::Unexpected(format!(
                    "{text} never showed\n{}",
                    self.dump()
                )));
            }
            thread::sleep(Duration::from_millis(100));
        }
        Ok(())
    }

    /// Whether `text` shows on the screen within `limit`.
    fn shows_within(&self, text: &str, limit: Duration) -> bool {
        let start = Instant::now();
        while !self.dump().contains(text) {
            if start.elapsed() > limit {
                return false;
            }
            thread::sleep(Duration::from_millis(50));
        }
        true
    }

    /// Waits until `text` is nowhere on the screen.
    fn wait_for_gone(&self, text: &str) -> Result<()> {
        let start = Instant::now();
        while self.dump().contains(text) {
            if start.elapsed() > Duration::from_secs(30) {
                return Err(Error::Unexpected(format!("{text} stayed\n{}", self.dump())));
            }
            thread::sleep(Duration::from_millis(100));
        }
        Ok(())
    }

    /// Waits until the pane's width satisfies `width` and its rows hold the
    /// service's lines whole, each wrapped at that width, filling the pane
    /// from top to bottom. Otherwise says what is wrong, with the screen.
    fn unfilled(&self, stage: &str, prefix: char, width: impl Fn(usize) -> bool) -> Option<String> {
        let start = Instant::now();
        loop {
            let problem = match self.pane() {
                None => "no pane".to_owned(),
                Some((cols, _)) if !width(cols) => format!("pane is {cols} columns wide"),
                Some((cols, rows)) => filled_problem(cols, &rows, prefix)?,
            };
            if start.elapsed() > SETTLE {
                return Some(format!("{stage}: {problem}\n{}", self.dump()));
            }
            thread::sleep(Duration::from_millis(100));
        }
    }
}

impl Drop for Tui {
    /// Kills the TUI; quitting it could ask whether to stop the lane.
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// Maps a pseudo-terminal failure into the harness error.
fn setup(error: impl std::fmt::Display) -> Error {
    Error::Setup(format!("pseudo-terminal: {error}"))
}

/// Whether `row` starts a service line: the prefix and a five-digit number.
fn starts_line(row: &str, prefix: char) -> bool {
    row.starts_with(prefix)
        && row
            .get(1..6)
            .is_some_and(|n| n.bytes().all(|b| b.is_ascii_digit()))
}

/// What is wrong with a pane of `width` columns showing `rows`, if anything:
/// every line must be whole, take `LINE / width` rows rounded up with all but
/// its last row full, and the lines must fill the pane down to the row the
/// cursor waits on after the last one.
fn filled_problem(width: usize, rows: &[String], prefix: char) -> Option<String> {
    // While a person types into the unit, the TUI draws the program's cursor
    // as a block on the row it waits on, which holds no line.
    let filled = rows
        .iter()
        .take_while(|row| !row.is_empty() && row.as_str() != "█")
        .count();
    if filled + 1 < rows.len() {
        return Some(format!("only {filled} of {} rows filled", rows.len()));
    }
    let mut lines: Vec<Vec<&str>> = Vec::new();
    for row in &rows[..filled] {
        if starts_line(row, prefix) {
            lines.push(vec![row]);
        } else if let Some(line) = lines.last_mut() {
            line.push(row);
        }
        // Rows before the first line start belong to a line cut off at the top.
    }
    if lines.is_empty() {
        return Some("no lines".to_owned());
    }
    let per_line = LINE.div_ceil(width);
    lines.iter().find_map(|parts| {
        let joined = parts.concat();
        let whole = joined.len() == LINE && joined.ends_with("END");
        let wrapped =
            parts.len() == per_line && parts[..per_line - 1].iter().all(|p| p.len() == width);
        (!whole || !wrapped).then(|| {
            format!(
                "{} is not one {LINE}-column line wrapped at {width} columns: {:?}",
                &joined[..6.min(joined.len())],
                parts.iter().map(|p| p.len()).collect::<Vec<_>>()
            )
        })
    })
}

/// Selects `unit` with the arrow keys, waiting until its output shows.
fn select(tui: &mut Tui, unit: &str, prefix: char) -> Result<()> {
    let tag = format!("{prefix}{BURST:05}");
    for _ in 0..12 {
        if tui.dump().contains(&tag) {
            return Ok(());
        }
        tui.keys(b"\x1b[B")?;
        thread::sleep(Duration::from_millis(500));
    }
    Err(Error::Unexpected(format!(
        "{unit} never showed in the pane; screen:\n{}",
        tui.dump()
    )))
}

/// Watches `unit` in the pane, zooms, unzooms and resizes the window; after
/// each step the pane holds whole lines at its width and is filled.
fn pane_fills_at_every_size(pty: bool) -> Result<()> {
    let (unit, prefix) = if pty {
        ("ttyloop", 'P')
    } else {
        ("pipeloop", 'Q')
    };
    let yaml = format!(
        "project: fixture-zoom\nservices:\n{}",
        service(unit, prefix, pty)
    );
    let lab = Lab::with_config(&yaml, BUDGET)?;
    let started = lab.json(lab.repo(), &["start"])?;
    assert_eq!(started["ready"], true, "{started}");
    let mut tui = Tui::open(&lab)?;
    tui.wait_for_text(unit)?;
    select(&mut tui, unit, prefix)?;
    let split = tui.wait_for_pane()?;
    // Every step is checked, so a failure shows all that is wrong at once.
    let mut problems = Vec::new();
    problems.extend(tui.unfilled("watching", prefix, |width| width < LINE));

    tui.keys(b"z")?;
    problems.extend(tui.unfilled("zoomed", prefix, |width| width == ZOOMED));

    tui.keys(b"z")?;
    problems.extend(tui.unfilled("unzoomed", prefix, |width| width == split));

    tui.resize(RESIZED)?;
    problems.extend(tui.unfilled("window resized", prefix, |width| width < split));
    if problems.is_empty() {
        Ok(())
    } else {
        Err(Error::Unexpected(problems.join("\n\n")))
    }
}

/// A service, and a `lane.stop` task that takes a few seconds, so each restart
/// below keeps the daemon away long enough to see the TUI wait for it.
const SLOW_STOP: &str = r#"project: fixture-tui-restart
services:
  api:
    run: [fixture-server, --log-line, api-ready]
    pty: false
    ready: { http: { path: /healthz } }
tasks:
  linger:
    run: [fixture-server, --port, "0", --exit-after, 3s]
    when: lane.stop
"#;

/// Waits until `lab`'s lane runs `api` again, on the new daemon.
fn api_ready_again(lab: &Lab) -> Result<()> {
    lab.eventually("api to be ready again", Duration::from_secs(60), || {
        let lanes = lab.lanes(lab.repo())?;
        let ready = devlanes_e2e::lane(&lanes, "fixture-tui-restart@0")
            .and_then(|lane| devlanes_e2e::unit(lane, "api"))
            .is_some_and(|api| api["state"] == "ready");
        Ok(ready.then_some(()))
    })
}

/// A restart from another terminal and one from the TUI's daemon page both
/// show the steps over the daemon log while the daemon is away, then the
/// lanes again once the new daemon answers, with the lane started again.
#[test]
fn tui_shows_the_steps_through_restarts() -> Result<()> {
    let lab = Lab::with_config(SLOW_STOP, BUDGET)?;
    let started = lab.json(lab.repo(), &["start"])?;
    assert_eq!(started["ready"], true, "{started}");
    let mut tui = Tui::open(&lab)?;
    tui.wait_for_text("api")?;

    // A separate thread: the restart command blocks while the TUI is watched.
    thread::scope(|scope| -> Result<()> {
        let cli = scope.spawn(|| lab.devlanes(lab.repo(), &["daemon", "restart", "--yes"]));
        let shown = tui
            .wait_for_text("devlanes is restarting")
            .and_then(|()| tui.wait_for_text("lane.stop task"))
            .and_then(|()| tui.wait_for_text("daemon.log"));
        let output = cli
            .join()
            .map_err(|_| setup("the restart thread panicked"))??;
        output.expect_code(0)?;
        shown
    })?;
    tui.wait_for_gone("devlanes is restarting")?;
    api_ready_again(&lab)?;

    tui.keys(b"D")?;
    tui.wait_for_text("daemon.log")?;
    tui.keys(b"R")?;
    tui.wait_for_text("Restart the daemon?")?;
    let before = lab.daemon_pid()?;
    // On Windows a question takes no answer in its first third of a second,
    // nor one within a third of a second of the key before, and drops it.
    // So `y` goes again until the restart shows. Nothing else is open, and
    // `y` in the Daemon view does nothing, so a repeat answers no other
    // question.
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        tui.keys(b"y")?;
        if tui.shows_within("devlanes is restarting", Duration::from_secs(1)) {
            break;
        }
        if Instant::now() > deadline {
            return Err(Error::Unexpected(format!(
                "y never confirmed the restart\n{}",
                tui.dump()
            )));
        }
    }
    tui.wait_for_gone("devlanes is restarting")?;
    api_ready_again(&lab)?;
    assert_ne!(lab.daemon_pid()?, before, "a new daemon answers");
    Ok(())
}

/// On a terminal `daemon restart` draws its steps as one block that ends with
/// the lanes the new daemon starts again.
#[test]
fn daemon_restart_draws_its_steps_on_a_terminal() -> Result<()> {
    let lab = Lab::with_config(SLOW_STOP, BUDGET)?;
    let started = lab.json(lab.repo(), &["start"])?;
    assert_eq!(started["ready"], true, "{started}");
    let tui = Tui::run(
        &lab,
        &["--output", "human", "daemon", "restart", "--yes"],
        (100, 20),
    )?;
    tui.wait_for_text("devlanes restarted")?;
    let screen = tui.dump();
    for expected in [
        "ran 1 lane.stop task",
        "stopped 1 process in 1 lane",
        "started devlanes",
        "starting again: fixture-tui-restart@0 (1 service)",
    ] {
        assert!(screen.contains(expected), "{expected}:\n{screen}");
    }
    // Redrawn in place: each step shows once.
    assert_eq!(screen.matches("stopped 1 process").count(), 1, "{screen}");
    Ok(())
}

/// A PTY unit: existing output is re-wrapped at every pane size.
#[test]
fn tui_pane_fills_at_every_size_for_a_pty_unit() -> Result<()> {
    pane_fills_at_every_size(true)
}

/// A pipe unit has no program to redraw; its lines are re-wrapped all the same.
#[test]
fn tui_pane_fills_at_every_size_for_a_pipe_unit() -> Result<()> {
    pane_fills_at_every_size(false)
}

/// Zooming a PTY unit's pane in and out repeatedly changes the pseudo
/// console's height each time; its repaints must never leave a blank gap or
/// a line shown twice.
#[cfg(windows)]
#[test]
fn tui_pane_survives_repeated_zooms_of_a_pty_unit() -> Result<()> {
    let yaml = format!(
        "project: fixture-zoom\nservices:\n{}",
        service("ttyloop", 'P', true)
    );
    let lab = Lab::with_config(&yaml, BUDGET)?;
    let started = lab.json(lab.repo(), &["start"])?;
    assert_eq!(started["ready"], true, "{started}");
    let mut tui = Tui::open(&lab)?;
    tui.wait_for_text("ttyloop")?;
    select(&mut tui, "ttyloop", 'P')?;
    let split = tui.wait_for_pane()?;
    let mut problems = Vec::new();
    for round in 1..=3 {
        tui.keys(b"z")?;
        let stage = format!("zoom {round}");
        problems.extend(tui.unfilled(&stage, 'P', |width| width == ZOOMED));
        problems.extend(tui.repeated(&stage, 'P'));
        tui.keys(b"z")?;
        let stage = format!("unzoom {round}");
        problems.extend(tui.unfilled(&stage, 'P', |width| width == split));
        problems.extend(tui.repeated(&stage, 'P'));
    }
    if problems.is_empty() {
        Ok(())
    } else {
        Err(Error::Unexpected(problems.join("\n\n")))
    }
}

/// Typing into a PTY unit keeps its output in the pane, zooming it in and out
/// repaints it at each size, and scrolling back moves from its screen into
/// the lines that left it and on into its log with no line repeated or
/// missing at either seam. The log then holds every line once, whatever the
/// repaints were.
#[test]
fn tui_scrollback_joins_the_screen_and_the_log() -> Result<()> {
    let yaml = format!(
        "project: fixture-zoom\nservices:\n{}",
        service("ttyloop", 'P', true)
    );
    let lab = Lab::with_config(&yaml, BUDGET)?;
    let started = lab.json(lab.repo(), &["start"])?;
    assert_eq!(started["ready"], true, "{started}");
    let mut tui = Tui::open(&lab)?;
    tui.wait_for_text("ttyloop")?;
    select(&mut tui, "ttyloop", 'P')?;
    let split = tui.wait_for_pane()?;
    let mut problems = Vec::new();
    // Typing takes the unit's size where its stream is; Ctrl+] goes back.
    tui.keys(b"\r")?;
    // Until the TUI handles the key, the pane still shows the list's view.
    tui.wait_for_text("TYPING into ttyloop")?;
    problems.extend(tui.unfilled("typing", 'P', |_| true));
    problems.extend(tui.repeated("typing", 'P'));
    tui.keys(b"\x1d")?;
    tui.wait_for_gone("TYPING into ttyloop")?;
    // Each check waits for the width the key gives, so it never samples the
    // pane from before the TUI handled the key.
    for round in 1..=2 {
        for (stage, zoomed) in [("zoom", true), ("unzoom", false)] {
            tui.keys(b"z")?;
            let stage = format!("{stage} {round}");
            problems.extend(tui.unfilled(&stage, 'P', |width| {
                if zoomed {
                    width == ZOOMED
                } else {
                    width == split
                }
            }));
            problems.extend(tui.repeated(&stage, 'P'));
        }
    }
    // PgUp until the first line shows: older lines come from the log.
    let mut top = false;
    for page in 1..=40 {
        tui.keys(b"\x1b[5~")?;
        thread::sleep(Duration::from_millis(250));
        problems.extend(tui.repeated(&format!("page {page}"), 'P'));
        if tui.dump().contains("P00001 ") {
            top = true;
            break;
        }
    }
    if !top {
        problems.push(format!("the first line never showed\n{}", tui.dump()));
    }
    // The whole log, page by page: one answer holds a bounded number of bytes.
    let mut numbers: Vec<u32> = Vec::new();
    let mut cursor: Option<String> = None;
    for _ in 0..20 {
        let mut args = vec!["logs", "ttyloop", "--head", "1000", "--json"];
        if let Some(cursor) = &cursor {
            args.extend(["--cursor", cursor.as_str()]);
        }
        let page = lab.json(lab.repo(), &args)?;
        let items = page["items"].as_array().cloned().unwrap_or_default();
        numbers.extend(
            items
                .iter()
                .filter_map(|line| line["text"].as_str())
                .filter(|text| starts_line(text, 'P'))
                .filter_map(|text| text.get(1..6)?.parse::<u32>().ok()),
        );
        let last = items.last().and_then(|line| {
            Some(format!(
                "{}#{}",
                line["unit"].as_str()?,
                line["seq"].as_u64()?
            ))
        });
        match last {
            Some(last) if page["truncated"] == true => cursor = Some(last),
            _ => break,
        }
    }
    let expected: Vec<u32> = (1..=u32::try_from(numbers.len()).unwrap_or(0)).collect();
    if numbers.len() < BURST || numbers != expected {
        problems.push(format!("the log does not hold each line once: {numbers:?}"));
    }
    if problems.is_empty() {
        Ok(())
    } else {
        Err(Error::Unexpected(problems.join("\n\n")))
    }
}

/// `devlanes attach` shows a PTY unit's earlier output re-wrapped at the
/// terminal's size, and lines typed into it reach the unit. The terminal is
/// taller than the unit's default 40 rows, so the earlier lines must fill rows
/// the unit never drew. The reader is a native program: Git for Windows' `sh`
/// ends a `read` when its terminal is resized, which attaching does.
#[test]
fn attach_draws_at_the_terminal_size_and_takes_input() -> Result<()> {
    const SIZE: (u16, u16) = (200, 45);
    let yaml = format!(
        "project: fixture-zoom\nservices:\n{}  echo:\n    run: [fixture-server, --echo-input]\n    pty: true\n",
        service("ttyloop", 'P', true)
    );
    let lab = Lab::with_config(&yaml, BUDGET)?;
    let started = lab.json(lab.repo(), &["start"])?;
    assert_eq!(started["ready"], true, "{started}");
    {
        let attached = Tui::run(&lab, &["attach", "ttyloop"], SIZE)?;
        attached.wait_for_text(&format!("P{BURST:05}"))?;
        if let Some(problem) = attached.screen_unfilled('P', usize::from(SIZE.0)) {
            return Err(Error::Unexpected(format!("attached: {problem}")));
        }
    }
    let mut attached = Tui::run(&lab, &["attach", "echo"], SIZE)?;
    // Keys typed before the stream opens wait in the terminal for the client.
    attached.keys(b"acme\r")?;
    attached.wait_for_text("got acme")
}

/// The box's entry in `lab`'s `remote ls`, or `None` when it lists none.
#[cfg(windows)]
fn listed(lab: &Lab, name: &str) -> Result<Option<serde_json::Value>> {
    let list = lab.json(lab.repo(), &["remote", "ls", "--json"])?;
    Ok(list["items"]
        .as_array()
        .and_then(|items| items.iter().find(|item| item["host"] == name))
        .cloned())
}

/// On Windows a paste reaches the TUI as key presses, which ConPTY makes
/// from the bytes written here. A pairing code pasted into the Boxes view,
/// with a connected box paired peer to peer selected, and pasted again into
/// the question its `d` opens, and `dy` written at once, must leave the box
/// connected and paired on both sides and must not make the client's daemon
/// issue a pairing code, as a pasted `p` would. What runs depends on how
/// ConPTY and the TUI split the paste into reads, so this runs by hand,
/// before a release or after a change to how the TUI reads keys.
#[cfg(windows)]
#[test]
#[ignore = "needs a Windows console; timing-dependent; see CONTRIBUTING.md, End-to-end tests"]
fn a_pasted_p2p_code_answers_no_question() -> Result<()> {
    const NO_RELAYS: &str = "remote:\n  relays: []\n  port_mapping: false\n";
    let with_no_relays = |lab: &Lab| -> Result<()> {
        let config = lab.home().join("config.yaml");
        let mut text = std::fs::read_to_string(&config)?;
        text.push_str(NO_RELAYS);
        std::fs::write(&config, text)?;
        Ok(())
    };
    let boxed = Lab::new("two-services", BUDGET)?;
    with_no_relays(&boxed)?;
    let client = Lab::new("two-services", BUDGET)?;
    with_no_relays(&client)?;
    let p2p_code = |lab: &Lab| -> Result<String> {
        let pair = lab.json(lab.repo(), &["daemon", "pair"])?;
        pair["p2p_code"]
            .as_str()
            .map(str::to_owned)
            .ok_or_else(|| Error::Unexpected(format!("no pairing code: {pair}")))
    };
    let first = p2p_code(&boxed)?;
    let connected = client.json(
        client.repo(),
        &["remote", "connect", &first, "--background"],
    )?;
    let name = connected["paired"]["name"]
        .as_str()
        .map(str::to_owned)
        .ok_or_else(|| Error::Unexpected(format!("not paired: {connected}")))?;
    // The welcome and the offer to set up HTTPS (this lab's CA is not
    // trusted) would take the keys instead.
    std::fs::write(
        client.home().join("notices.json"),
        r#"{"dismissed":["tui-first-run","setup:ca"]}"#,
    )
    .map_err(setup)?;
    let mut tui = Tui::run(&client, &["ui"], (COLUMNS, ROWS))?;
    tui.wait_for_text("api")?;
    tui.keys(b"B")?;
    // Only the Boxes view has this panel; the box's name may show before.
    tui.wait_for_text("┌ this machine")?;
    tui.wait_for_text(&name)?;
    // What a user pastes: a fresh pairing code, which the box keeps valid
    // meanwhile, as `y` copies it, with no line break.
    let pasted = p2p_code(&boxed)?;
    // A pasted `p` asks the client's daemon for a pairing code, and a `s`
    // after it for a short one. A later letter may close the modal again,
    // so the daemon's log tells, not the screen. The daemon logs "issued a
    // pairing code for peer-to-peer pairing" and "issued a short pairing
    // code".
    let daemon_log = client.home().join("logs").join("daemon.log");
    let asked_for_a_p2p_code = || {
        let log = std::fs::read_to_string(&daemon_log).unwrap_or_default();
        log.contains("issued a pairing code") || log.contains("issued a short pairing code")
    };
    // Six pastes of a pairing code, every other one into an open question, then
    // `dy` in one write: the question `d` opens and the `y` that answers it,
    // which confirms it whenever the guards are off.
    let question = format!("Disconnect {name}?");
    let told = "Pasted text goes only into a text field.";
    for round in 1..=7 {
        let bytes: &[u8] = if round == 7 { b"dy" } else { pasted.as_bytes() };
        // The notice of the last paste goes first, so the next one is new.
        tui.wait_for_gone(told)?;
        if round % 2 == 0 {
            // The question is open before the paste arrives, and past the
            // third of a second in which it takes no answer. The question
            // showed after its clock started, so this sleep is a lower
            // bound on its age, never too short.
            tui.keys(b"d")?;
            tui.wait_for_text(&question)?;
            thread::sleep(Duration::from_millis(500));
        }
        tui.keys(bytes)?;
        // What the write does on screen: a paste says where pasted text
        // goes. `dy` read as one paste closes the question its `d` opened
        // and says so too; read as two keys it leaves the question open.
        let shown = Instant::now() + Duration::from_secs(20);
        while !(tui.dump().contains(told) || round == 7 && tui.dump().contains(&question)) {
            if Instant::now() > shown {
                return Err(Error::Unexpected(format!(
                    "round {round}: the write showed nothing\n{}",
                    tui.dump()
                )));
            }
            thread::sleep(Duration::from_millis(100));
        }
        // The assertion that nothing more happens, such as a pairing code
        // made or the box disconnected: a bounded wait, then the state.
        thread::sleep(Duration::from_secs(2));
        let screen = tui.dump();
        let entry = listed(&client, &name)?
            .ok_or_else(|| Error::Unexpected(format!("round {round}: {name} is gone\n{screen}")))?;
        if entry["state"] != "connected" || entry["transport"] != "p2p" {
            return Err(Error::Unexpected(format!(
                "round {round}: {name} is {entry}\n{screen}"
            )));
        }
        let clients = boxed.json(boxed.repo(), &["daemon", "clients"])?;
        let paired = clients["items"]
            .as_array()
            .is_some_and(|items| items.iter().any(|item| item["paired"] == true));
        if !paired {
            return Err(Error::Unexpected(format!(
                "round {round}: the box has no paired client: {clients}\n{screen}"
            )));
        }
        if asked_for_a_p2p_code() {
            return Err(Error::Unexpected(format!(
                "round {round}: the paste asked the daemon for a pairing code\n{screen}"
            )));
        }
        // A question still open is declined with a typed `n`, which comes
        // seconds after the last key, past its guard. A lone Esc reaches
        // ConPTY's input parser as the start of a sequence.
        if screen.contains(&question) {
            tui.keys(b"n")?;
            tui.wait_for_gone(&question)?;
        }
    }
    Ok(())
}
