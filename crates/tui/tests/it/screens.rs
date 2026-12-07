//! The committed screens in `crates/tui/screens/` match what the TUI draws.
//! The scenes and the file format come from the `screens` example; see
//! `crates/tui/screens/AGENTS.md`.

#[path = "../../examples/screens/data.rs"]
mod data;
#[path = "../../examples/screens/scenes.rs"]
mod scenes;

use std::{error::Error, fs, path::Path};

use devlanes_tui::{app::Msg, ui};
use ratatui::{Terminal, backend::TestBackend, buffer::Buffer};

/// Fails when a committed screen is stale, missing or no longer drawn;
/// `DEVLANES_BLESS=1` rewrites them.
#[test]
fn screens_are_current() -> Result<(), Box<dyn Error>> {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join(scenes::DIR);
    if std::env::var("DEVLANES_BLESS").as_deref() == Ok("1") {
        return scenes::bless(&dir);
    }
    let files = scenes::files()?;
    let mut stale: Vec<String> = files
        .iter()
        .filter(|(name, text)| {
            fs::read_to_string(dir.join(name)).ok().as_deref() != Some(text.as_str())
        })
        .map(|(name, _)| format!("changed: {name}"))
        .collect();
    for entry in fs::read_dir(&dir)? {
        let name = entry?.file_name().to_string_lossy().into_owned();
        if name.ends_with(".txt") && !files.contains_key(&name) {
            stale.push(format!("no longer drawn: {name}"));
        }
    }
    let shown = stale.len().min(20);
    assert!(
        stale.is_empty(),
        "{} file(s) in crates/tui/screens/ differ from what the TUI draws now:\n  {}{}\n\n\
         This is expected when a change alters what the TUI shows. Regenerate them with\n  \
         DEVLANES_BLESS=1 cargo nextest run -p devlanes-tui -E 'test(screens_are_current)'\n\
         then check `git diff crates/tui/screens` shows what you meant to change and commit \
         the files with your change. CI fails while they are stale. See \
         crates/tui/screens/AGENTS.md.",
        stale.len(),
        stale[..shown].join("\n  "),
        if stale.len() > shown { "\n  …" } else { "" },
    );
    Ok(())
}

/// The dialogs and views the remote work draws, and the quit dialog, whose
/// choice rows the sponsor notice shares: the title in the border of
/// the scene's dialog when it has one, and text that must show at every
/// size.
const SWEPT: [(&str, Option<&str>, Option<&str>); 31] = [
    ("dialog-quit", Some("quit"), None),
    // The sponsor notice's choices are in the tail, kept at every size.
    (
        "dialog-connected",
        Some("connected"),
        Some("don't show this again"),
    ),
    ("dialog-pair", Some("pairing code"), None),
    ("dialog-pair-short", Some("pairing code"), None),
    ("dialog-pair-long", Some("pairing code"), None),
    (
        "dialog-pair-paired",
        Some("paired"),
        Some("don't show this again"),
    ),
    (
        "dialog-pair-connected",
        Some("paired"),
        Some("don't show this again"),
    ),
    ("dialog-connect-empty", Some("connect a box"), None),
    ("dialog-connect-command", Some("connect a box"), None),
    ("dialog-revoke", Some("revoke"), None),
    ("dialog-disconnect", Some("disconnect"), None),
    ("dialog-forget", Some("forget"), None),
    ("dialog-disconnect-throwaway", Some("forget"), None),
    ("dialog-clean", Some("clean"), None),
    // The selected tab stays on the options page's tab row.
    ("options-remote", Some("options"), Some("3 remote")),
    ("options-editing", Some("options"), Some("5 storage")),
    ("box-lane", None, None),
    ("box-refused", None, None),
    // The rule above a box unit's log keeps saying where it comes from.
    ("box-unit-logs", None, Some("logs from")),
    ("box-unit-downloading", None, Some("logs from")),
    ("box-unit-older-box", None, None),
    ("lanes-remote-project", None, None),
    ("boxes", None, None),
    // The selected box's name shows in its row or its detail at any size.
    ("boxes-one-box", None, Some("acme-studio")),
    ("boxes-mixed", None, Some("studio")),
    ("boxes-no-path-data", None, Some("studio")),
    ("boxes-this-machine", None, Some("laptop")),
    ("boxes-this-machine-older", None, Some("laptop")),
    ("boxes-clients-no-boxes", None, Some("laptop")),
    ("boxes-port-problem", None, Some("hetzner")),
    ("boxes-revoked", None, Some("hetzner")),
];

/// Narrow to very wide, short to tall, from the smallest size the TUI draws.
const WIDTHS: [u16; 7] = [40, 50, 57, 80, 101, 160, 250];
const HEIGHTS: [u16; 5] = [8, 15, 24, 41, 80];

/// Row `y` as one symbol per cell.
fn cells(buffer: &Buffer, y: u16) -> Vec<&str> {
    (0..buffer.area.width)
        .map(|x| buffer[(x, y)].symbol())
        .collect()
}

/// What is wrong with the top bar, if anything: it must be the brand first
/// and the view buttons last, in cells of one column each, so nothing was
/// drawn past or over another part.
fn top_bar_wrong(buffer: &Buffer) -> Option<String> {
    let row = cells(buffer, 0);
    let top = row.concat();
    if !top.starts_with(" devlanes") {
        return Some(format!("the top bar starts elsewhere: {top:?}"));
    }
    let end = top.trim_end();
    if !["B", "Boxes", "issue", "issues"]
        .iter()
        .any(|last| end.ends_with(last))
    {
        return Some(format!("the view buttons are not last: {top:?}"));
    }
    if row
        .iter()
        .any(|symbol| unicode_width::UnicodeWidthStr::width(*symbol) != 1)
    {
        return Some(format!("a top bar cell is not one column: {top:?}"));
    }
    None
}

/// What is wrong with a drawn screen, if anything: a dialog whose box is not
/// centered on the whole terminal, text in `shows` missing, or a top bar
/// that is not the brand, then the rest, then the view buttons at the right
/// edge.
fn misplaced(buffer: &Buffer, title: Option<&str>, shows: Option<&str>) -> Option<String> {
    let (width, height) = (buffer.area.width, buffer.area.height);
    // A tall dialog on a short terminal covers the top bar.
    let top = cells(buffer, 0).concat();
    if !top.contains('┌')
        && let Some(what) = top_bar_wrong(buffer)
    {
        return Some(what);
    }
    if let Some(shows) = shows
        && !(0..height).any(|y| cells(buffer, y).concat().contains(shows))
    {
        return Some(format!("{shows:?} does not show"));
    }
    let title = title?;
    let corner = format!("┌ {title} ");
    let found = (0..height).find_map(|y| {
        let row = cells(buffer, y);
        let text = row.concat();
        let at = text.find(&corner)?;
        let left = text[..at].chars().count();
        let right = (left + 1..row.len()).find(|x| row[*x] == "┐")?;
        let bottom = (y + 1..height).find(|y| buffer[(left as u16, *y)].symbol() == "└")?;
        Some((left as u16, right as u16, y, bottom))
    });
    let Some((left, right, top_row, bottom)) = found else {
        return Some(format!("no dialog titled {title:?}"));
    };
    let (margin_left, margin_right) = (left, width - 1 - right);
    // A dialog moves up to two rows off a border under it.
    let (margin_top, margin_bottom) = (top_row, height - 1 - bottom);
    if margin_left.abs_diff(margin_right) > 1 || margin_top.abs_diff(margin_bottom) > 5 {
        return Some(format!(
            "{title:?} at columns {left}-{right}, rows {top_row}-{bottom}: not centered"
        ));
    }
    None
}

/// At 80 columns a long box name gives up its cells before a path is cut,
/// so each path keeps the latency at its end: with the longest name a box
/// can have, with a 25-character name, and with the longest name on a
/// throwaway box, whose name is cut before its mark.
#[test]
fn long_box_names_leave_the_paths_whole_at_80_columns() -> Result<(), Box<dyn Error>> {
    let paths = [
        "direct · internet · 41 ms",
        "relay · finding a direct path",
        "ping 12 ms",
    ];
    let longest = "acme-gpu-builder-eu-west-1-a-very-long-box-name-for-the-screens";
    for (name, throwaway) in [
        (longest, false),
        ("acme-studio-macbook-local", false),
        (longest, true),
    ] {
        let mut boxes = data::boxes_mixed();
        for item in boxes["items"].as_array_mut().into_iter().flatten() {
            if item["host"] == "studio" {
                item["host"] = serde_json::json!(name);
                item["ephemeral"] = serde_json::json!(throwaway);
            }
        }
        let mut app = scenes::scene_at("boxes-mixed", 80, 24).ok_or("no scene")?;
        app.update(Msg::Boxes(Ok(boxes)));
        let buffer = scenes::render(&app)?;
        let text: Vec<String> = (0..buffer.area.height)
            .map(|y| cells(&buffer, y).concat())
            .collect();
        for path in paths {
            assert!(
                text.iter().any(|row| row.contains(path)),
                "{name}: {path:?} is cut:\n{}",
                text.join("\n")
            );
        }
        // `ci-7f3a (throwaway)` fits whole; only the long name is cut.
        let marked = text
            .iter()
            .any(|row| row.contains("acme-") && row.contains("… (throwaway)"));
        assert_eq!(marked, throwaway, "{name}:\n{}", text.join("\n"));
    }
    Ok(())
}

/// Every dialog and view of the remote work is placed from the terminal's
/// size at any size. Resized while it is open, one terminal gets the frames
/// as a real one does: one drawn before the app reads the resize must be
/// placed right, and the one after it ends as a fresh draw would.
#[test]
fn remote_dialogs_and_views_fit_every_size() -> Result<(), Box<dyn Error>> {
    let mut wrong = Vec::new();
    for (scene, title, shows) in SWEPT {
        for width in WIDTHS {
            for height in HEIGHTS {
                let app = scenes::scene_at(scene, width, height).ok_or(scene)?;
                // Below 10 rows the options page has no room for its tabs.
                // At 40 columns a unit's pane is 8 columns wide, narrower
                // than the words on the rule above a box log.
                let narrow = width < 50 && scene.starts_with("box-unit");
                let shows = shows.filter(|_| height >= 10 && !narrow);
                if let Some(what) = misplaced(&scenes::render(&app)?, title, shows) {
                    wrong.push(format!("{scene} {width}x{height}: {what}"));
                }
            }
        }
        for (width, height) in [(60, 20), (250, 80), (80, 24)] {
            let mut app = scenes::scene_at(scene, 200, 60).ok_or(scene)?;
            let mut terminal = Terminal::new(TestBackend::new(200, 60))?;
            terminal.draw(|frame| ui::render(&app, frame))?;
            terminal.backend_mut().resize(width, height);
            let at = format!("{scene} 200x60 resized to {width}x{height}");
            // A frame can come due before the resize event is read, while
            // the app still holds the old size: placement must not use it.
            terminal.draw(|frame| ui::render(&app, frame))?;
            if let Some(what) = misplaced(terminal.backend().buffer(), title, shows) {
                wrong.push(format!("{at}, before the event: {what}"));
            }
            app.update(Msg::Resize(width, height));
            terminal.draw(|frame| ui::render(&app, frame))?;
            let drawn = terminal.backend().buffer();
            if *drawn != scenes::render(&app)? {
                wrong.push(format!("{at}: differs from a fresh draw"));
            }
            if let Some(what) = misplaced(drawn, title, shows) {
                wrong.push(format!("{at}: {what}"));
            }
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
    Ok(())
}
