//! A GUI service on this OS's host as a release runs it: the fixture app
//! under the real `devlanes` and `devlanes-gui`, with no switch set, so the
//! daemon picks the backend the machine has: the headless compositor on
//! Linux, the user's desktop on Windows. Driven by the `devlanes gui`
//! commands. The fixture prints what it receives, which ends up in the
//! unit's logs.

use std::time::Duration;

use devlanes_e2e::{Error, Lab, Output, Result, bin_dir};
use devlanes_gui_host::pattern;
use devlanes_gui_proto::Size;

use crate::{BUDGET, need};

/// `devlanes <args>` in `lab`'s repository; the lab clears the environment,
/// so no `DEVLANES_GUI_BACKEND` reaches the daemon.
fn devlanes(lab: &Lab, args: &[&str]) -> Result<Output> {
    let command = lab.command(lab.repo(), args)?;
    lab.run(command, Duration::from_secs(60))
}

/// The text the fixture's lines in the unit's logs say it received so far.
fn logged(lab: &Lab) -> Result<Vec<String>> {
    let logs = devlanes(lab, &["logs", "desktop", "--tail", "400", "--json"])?
        .expect_code(0)?
        .json()?;
    Ok(logs["items"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|line| line["text"].as_str().map(str::to_owned))
        .collect())
}

/// What the fixture typed, from its `text 1 "..."` lines.
fn typed(lines: &[String]) -> String {
    lines
        .iter()
        .filter_map(|line| line.strip_prefix("text 1 "))
        .filter_map(|text| serde_json::from_str::<String>(text).ok())
        .collect()
}

/// On the Linux host: see [`drive_the_fixture`].
#[cfg(target_os = "linux")]
#[test]
fn gui_commands_drive_an_app_on_the_linux_host() -> Result<()> {
    drive_the_fixture("devlanes-gui-fixture", false)
}

/// On the Windows host, the fixture's window on this desktop: see
/// [`drive_the_fixture`]. Its status says the display is the real desktop.
#[cfg(windows)]
#[test]
#[ignore = "needs a desktop session; moves the real pointer and types"]
fn gui_commands_drive_an_app_on_the_windows_host() -> Result<()> {
    drive_the_fixture("devlanes-gui-fixture.exe", true)
}

/// `gui ls` finds the fixture's window with its title and size, a
/// screenshot shows its grid, a click lands where it was aimed, typed text
/// and a chord arrive as sent, and a resize applies.
fn drive_the_fixture(program: &str, real_desktop: bool) -> Result<()> {
    let fixture = bin_dir()?.join(program);
    // Built only for this test: on Linux by the harness, on Windows by hand.
    if !fixture.is_file() {
        return Err(Error::Unexpected(format!(
            "{} is missing; build it with cargo build -p devlanes-gui-fixture",
            fixture.display()
        )));
    }
    let config = format!(
        "project: fixture-gui-host\nservices:\n  desktop:\n    run: [{}, --size, 320x200]\n    gui: true\n",
        serde_json::Value::String(fixture.to_string_lossy().into_owned())
    );
    let lab = Lab::with_config(&config, BUDGET)?;
    let started = devlanes(&lab, &["start"])?.expect_code(0)?.json()?;
    assert_eq!(started["ready"], true, "{started}");
    let status = devlanes(&lab, &["status", "--json"])?
        .expect_code(0)?
        .json()?;
    let desktop = status["items"]
        .as_array()
        .into_iter()
        .flatten()
        .flat_map(|lane| lane["units"].as_array().into_iter().flatten())
        .find(|unit| unit["name"] == "desktop")
        .cloned();
    let desktop = need(desktop, "the desktop unit")?;
    // A Windows daemon that is elevated or has no desktop session runs the
    // service without its host. This test runs only on purpose, so that
    // fails with the reason instead of passing without driving anything.
    if let Some(why) = desktop["gui"]["hostless"].as_str() {
        devlanes(&lab, &["stop"])?.expect_code(0)?;
        return Err(Error::Unexpected(format!(
            "the daemon runs the service without its GUI host ({why}); run this test from a terminal on the desktop that is not elevated"
        )));
    }
    assert_eq!(desktop["gui"]["real_desktop"], real_desktop, "{desktop}");

    let window = lab.eventually("the fixture's window", Duration::from_secs(30), || {
        let listed = devlanes(&lab, &["gui", "ls", "--json"])?
            .expect_code(0)?
            .json()?;
        Ok(listed["items"][0]["windows"]
            .as_array()
            .and_then(|windows| windows.first().cloned()))
    })?;
    assert_eq!(window["title"], "devlanes fixture 1", "{window}");
    assert_eq!(window["kind"], "toplevel", "{window}");
    let size = Size::new(
        need(window["width"].as_u64(), "the width")? as u32,
        need(window["height"].as_u64(), "the height")? as u32,
    );
    assert_eq!(size, Size::new(320, 200), "{window}");

    let shots = tempfile::tempdir()?;
    let file = shots.path().join("shot.png");
    let to = file.to_string_lossy().into_owned();
    devlanes(&lab, &["gui", "screenshot", "desktop", "--to", &to])?.expect_code(0)?;
    let picture = image(&file)?;
    assert_eq!(picture.0, size);
    assert!(
        shows_grid(&picture),
        "the screenshot shows the fixture's grid"
    );

    let at = pattern::cell_centre(1, 1, size);
    devlanes(
        &lab,
        &[
            "gui",
            "click",
            "desktop",
            &at.x.to_string(),
            &at.y.to_string(),
        ],
    )?
    .expect_code(0)?;
    devlanes(&lab, &["gui", "type", "desktop", "acme é😀"])?.expect_code(0)?;
    devlanes(&lab, &["gui", "key", "desktop", "ctrl+s"])?.expect_code(0)?;
    let pressed = format!("pressed 1 {} {} left", at.x, at.y);
    let lines = lab.eventually(
        "the input in the fixture's lines",
        Duration::from_secs(15),
        || {
            let lines = logged(&lab)?;
            let done = lines.iter().any(|line| line == &pressed)
                && typed(&lines).contains("acme é😀")
                && lines.iter().any(|line| line == "key 1 down KeyS");
            Ok(done.then_some(lines))
        },
    )?;
    assert!(
        lines.iter().any(|line| line == "key 1 down ControlLeft"),
        "{lines:?}"
    );

    let resized = devlanes(&lab, &["gui", "resize", "desktop", "240x150", "--json"])?
        .expect_code(0)?
        .json()?;
    assert_eq!(resized["size"]["width"], 240, "{resized}");
    assert_eq!(resized["size"]["height"], 150, "{resized}");
    devlanes(&lab, &["gui", "screenshot", "desktop", "--to", &to])?.expect_code(0)?;
    let smaller = image(&file)?;
    assert_eq!(smaller.0, Size::new(240, 150));
    assert!(shows_grid(&smaller), "the grid at the new size");

    devlanes(&lab, &["stop"])?.expect_code(0)?;
    Ok(())
}

/// A decoded PNG: its size and RGBA pixels.
fn image(path: &std::path::Path) -> Result<(Size, Vec<u8>)> {
    let file = std::io::BufReader::new(std::fs::File::open(path)?);
    let mut reader = png::Decoder::new(file)
        .read_info()
        .map_err(|error| devlanes_e2e::Error::Unexpected(format!("not a PNG: {error}")))?;
    let mut rgba = vec![0; reader.output_buffer_size().unwrap_or_default()];
    let info = reader
        .next_frame(&mut rgba)
        .map_err(|error| devlanes_e2e::Error::Unexpected(format!("not a PNG: {error}")))?;
    Ok((Size::new(info.width, info.height), rgba))
}

/// Whether the centre of every cell of `picture` has the grid's colour.
fn shows_grid(picture: &(Size, Vec<u8>)) -> bool {
    let (size, rgba) = picture;
    (0..pattern::GRID_ROWS).all(|row| {
        (0..pattern::GRID_COLUMNS).all(|column| {
            let centre = pattern::cell_centre(column, row, *size);
            let (x, y) = (centre.x as u32, centre.y as u32);
            let at = (y as usize * size.width as usize + x as usize) * 4;
            rgba.get(at..at + 3) == Some(&pattern::grid_colour(x, y, *size)[..])
        })
    })
}
