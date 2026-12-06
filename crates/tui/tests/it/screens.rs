//! The committed screens in `crates/tui/screens/` match what the TUI draws.
//! The scenes and the file format come from the `screens` example; see
//! `crates/tui/screens/AGENTS.md`.

#[path = "../../examples/screens/data.rs"]
mod data;
#[path = "../../examples/screens/scenes.rs"]
mod scenes;

use std::{error::Error, fs, path::Path};

use devlanes_tui::app::{App, Msg};
use ratatui::buffer::Buffer;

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

/// The dialogs and views the remote work draws, each with the title in the
/// border of its dialog when it has one.
const SWEPT: [(&str, Option<&str>); 17] = [
    ("dialog-pair", Some("pairing code")),
    ("dialog-pair-short", Some("pairing code")),
    ("dialog-pair-long", Some("pairing code")),
    ("dialog-pair-paired", Some("paired")),
    ("dialog-pair-connected", Some("paired")),
    ("dialog-connect-empty", Some("connect a box")),
    ("dialog-connect-command", Some("connect a box")),
    ("dialog-revoke", Some("revoke")),
    ("dialog-disconnect", Some("disconnect")),
    ("dialog-forget", Some("forget")),
    ("dialog-disconnect-throwaway", Some("forget")),
    ("dialog-clean", Some("clean")),
    ("options-remote", Some("options")),
    ("box-lane", None),
    ("box-refused", None),
    ("lanes-remote-project", None),
    ("boxes", None),
];

/// Narrow to very wide, short to tall, from the smallest size the TUI draws.
const WIDTHS: [u16; 6] = [40, 57, 80, 101, 160, 250];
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

/// What is wrong with `app` drawn on its terminal, if anything: a dialog
/// whose box is not centered on the whole terminal or not inside it, or a
/// top bar that is not the brand, then the rest, then the view buttons at
/// the right edge.
fn misplaced(app: &App, title: Option<&str>) -> Result<Option<String>, Box<dyn Error>> {
    let buffer = scenes::render(app)?;
    let (width, height) = (buffer.area.width, buffer.area.height);
    // A tall dialog on a short terminal covers the top bar.
    let top = cells(&buffer, 0).concat();
    if !top.contains('┌')
        && let Some(what) = top_bar_wrong(&buffer)
    {
        return Ok(Some(what));
    }
    let Some(title) = title else {
        return Ok(None);
    };
    let corner = format!("┌ {title} ");
    let found = (0..height).find_map(|y| {
        let row = cells(&buffer, y);
        let text = row.concat();
        let at = text.find(&corner)?;
        let left = text[..at].chars().count();
        let right = (left + 1..row.len()).find(|x| row[*x] == "┐")?;
        let bottom = (y + 1..height).find(|y| buffer[(left as u16, *y)].symbol() == "└")?;
        Some((left as u16, right as u16, y, bottom))
    });
    let Some((left, right, top_row, bottom)) = found else {
        return Ok(Some(format!("no dialog titled {title:?}")));
    };
    let (margin_left, margin_right) = (left, width - 1 - right);
    // A dialog moves up to two rows off a border under it.
    let (margin_top, margin_bottom) = (top_row, height - 1 - bottom);
    if margin_left.abs_diff(margin_right) > 1 || margin_top.abs_diff(margin_bottom) > 5 {
        return Ok(Some(format!(
            "{title:?} at columns {left}-{right}, rows {top_row}-{bottom}: not centered"
        )));
    }
    Ok(None)
}

/// Every dialog and view of the remote work is placed from the terminal's
/// size at any size, and again after a resize while it is open.
#[test]
fn remote_dialogs_and_views_fit_every_size() -> Result<(), Box<dyn Error>> {
    let mut wrong = Vec::new();
    for (scene, title) in SWEPT {
        for width in WIDTHS {
            for height in HEIGHTS {
                let app = scenes::scene_at(scene, width, height).ok_or(scene)?;
                if let Some(what) = misplaced(&app, title)? {
                    wrong.push(format!("{scene} {width}x{height}: {what}"));
                }
            }
        }
        for (width, height) in [(60, 20), (250, 80), (80, 24)] {
            let mut app = scenes::scene_at(scene, 200, 60).ok_or(scene)?;
            scenes::render(&app)?;
            app.update(Msg::Resize(width, height));
            if let Some(what) = misplaced(&app, title)? {
                wrong.push(format!(
                    "{scene} 200x60 resized to {width}x{height}: {what}"
                ));
            }
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
    Ok(())
}
