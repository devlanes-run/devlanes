---
title: devlanes gui
description: "Open, list, screenshot and drive the windows of GUI services: click, type, press keys, scroll and resize."
kind: reference
---

<!-- Generated from the clap definitions in crates/cli by crates/cli/tests/it/reference_docs.rs. Edit the help text in crates/cli, then run DEVLANES_BLESS=1 cargo nextest run -p devlanes-cli -E 'test(cli_reference_is_current)'. -->

A GUI service is a service with gui: true in devlanes.yaml. devlanes gui open shows its windows on this machine; the other commands work on them without opening them. Each command does one thing and returns once the app has the input. A slow app may not show the result in a screenshot taken right after. Coordinates are window pixels from the window's top-left corner, and a point outside the window is refused.

The --window option picks a window by the id or title gui ls prints; without it, the service's first main window. A box's GUI service works the same from your machine: name its lane, such as acme@2:desktop.

```text
devlanes gui [OPTIONS] <COMMAND>
```

```text
Examples:
  devlanes gui ls                               GUI services of this lane and their windows
  devlanes gui open desktop                     show its windows on this machine
  devlanes gui screenshot desktop               save a PNG and print its path
  devlanes gui click desktop 120 48             click 120 pixels right and 48 down
  devlanes gui type desktop 'hello world'       type into the focused field
  devlanes gui key desktop ctrl+s enter         save, then press enter
  devlanes gui resize desktop 1280x800          resize the main window
```

## devlanes gui ls

List the lane's GUI services, whether their windows can be reached, and the windows.

```text
devlanes gui ls [OPTIONS] [UNIT]...
```

- `[UNIT]...`: GUI services to list ([lane:]unit, such as desktop or acme@2:desktop) [default: every GUI service of the lane].

## devlanes gui open

Open a GUI service's windows on this machine's desktop, or bring them to the front.

Each window of the service gets a window here that shows it and takes your mouse and keyboard. Its windows open once on this machine: running the command again brings them to the front and reopens the ones you closed. The windows stay until the service stops. Without a unit, every running GUI service of the lane opens. A box's GUI service opens the same way through its mirrored port, such as acme@2:desktop. Agents get an error instead: the windows are for the person at this machine.

```text
devlanes gui open [OPTIONS] [UNIT]
```

- `[UNIT]`: GUI service (unit or lane:unit, such as desktop or acme@2:desktop) [default: every running GUI service of the lane].

## devlanes gui screenshot

Save a PNG of a GUI service's window and print where it went.

Without --to the file goes to the screenshots folder of the devlanes home (\~/.devlanes, or $DEVLANES_HOME), named after the lane, the service and the window id, such as acme@2-desktop-1.png, and the next screenshot of that window replaces it. JSON output names the file and the image's size.

```text
devlanes gui screenshot [OPTIONS] <UNIT>
```

- `<UNIT>`: GUI service ([lane:]unit, such as desktop, 2:desktop or desktop.2 for a replica).
- `--window <WINDOW>`: Window id or title, as gui ls prints them [default: the first main window].
- `-o, --to <FILE>`: Write the PNG here, replacing the file [default: screenshots/LANE-UNIT-WINDOW.png in the devlanes home].

## devlanes gui click

Click in a GUI service's window at X Y, in window pixels.

```text
devlanes gui click [OPTIONS] <UNIT> <X> <Y>
```

- `<UNIT>`: GUI service ([lane:]unit, such as desktop or 2:desktop).
- `<X>`: Pixels from the window's left edge.
- `<Y>`: Pixels from the window's top edge.
- `--button <BUTTON>`: Mouse button to click.
  - Values: `left` (The primary button), `right` (The secondary button, which usually opens a menu), `middle` (The wheel button).
  - Default: `left`.
- `--double`: Click twice.
- `--window <WINDOW>`: Window id or title, as gui ls prints them [default: the first main window].

## devlanes gui type

Type text into a GUI service's window, as a keyboard would.

```text
devlanes gui type [OPTIONS] <UNIT> <TEXT>
```

- `<UNIT>`: GUI service ([lane:]unit, such as desktop or 2:desktop).
- `<TEXT>`: Text to type; it goes to the field that has focus, so click it first.
- `--window <WINDOW>`: Window id or title, as gui ls prints them [default: the first main window].

## devlanes gui key

Press keys and chords in a GUI service's window, such as enter or ctrl+s.

Each KEY is a key name, or names joined by + where every name before the last is a modifier (ctrl, shift, alt, meta). Names follow the key's place on a US keyboard, such as a to z, 0 to 9, f1 to f24, enter, esc, tab, space, backspace, delete, home, end, pageup, pagedown and the arrows up, down, left and right; punctuation keys go by name, such as minus, equal and slash, and + is shift+equal. An unknown name fails with the list of every name. The keys of a chord go down in order and up in reverse; chords are pressed one after another. For text, use devlanes gui type.

```text
devlanes gui key [OPTIONS] <UNIT> <KEY>...
```

- `<UNIT>`: GUI service ([lane:]unit, such as desktop or 2:desktop).
- `<KEY>...`: Keys or chords to press in order, such as enter, ctrl+s or ctrl+shift+t.
- `--window <WINDOW>`: Window id or title, as gui ls prints them [default: the first main window].

## devlanes gui scroll

Scroll a GUI service's window by DX DY lines; positive DY scrolls down.

```text
devlanes gui scroll [OPTIONS] <UNIT> <DX> <DY>
```

- `<UNIT>`: GUI service ([lane:]unit, such as desktop or 2:desktop).
- `<DX>`: Lines to scroll right; negative scrolls left.
- `<DY>`: Lines to scroll down; negative scrolls up.
- `--at <X>...`: Where the pointer is while it scrolls, as X Y in window pixels [default: the window's middle].
- `--window <WINDOW>`: Window id or title, as gui ls prints them [default: the first main window].

## devlanes gui resize

Ask a GUI service's window for a new size, such as 1280x800; prints the size it took.

```text
devlanes gui resize [OPTIONS] <UNIT> <SIZE>
```

- `<UNIT>`: GUI service ([lane:]unit, such as desktop or 2:desktop).
- `<SIZE>`: New size as WIDTHxHEIGHT in pixels, such as 1280x800.
- `--window <WINDOW>`: Window id or title, as gui ls prints them [default: the first main window].

Every command also takes the [global options](README.md#global-options).
