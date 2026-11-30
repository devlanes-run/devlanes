# GUI services

A service with `gui: true` opens windows: a desktop app, an emulator, a native app. Read this when a task involves such a service: adding `gui: true`, checking an app's windows, or a GUI service that fails.

## What `gui: true` does

| Host OS | Effect |
|---|---|
| Linux | devlanes runs each replica on a display of its own with no screen and serves its windows on the lane port `devlanes_gui`. Nothing opens on the machine's desktop. The user sees the windows on their machine; you see them through `devlanes gui`. |
| Windows | The windows open on the signed-in user's desktop, and devlanes serves them on the lane port `devlanes_gui`. `click`, `type`, `key` and `scroll` move that desktop's real pointer and keyboard and bring the app to the front, so on the user's own Windows machine ask the user before you drive the app. When another window comes to the front, the rest of a text is dropped while `type` still succeeds, so take a screenshot after typing a long text. |
| macOS | The service runs as without the key, its windows on that desktop; `devlanes gui` cannot reach them (`gui_no_host`). |

```yaml
services:
  desktop:
    run_script: { file: apps/desktop/package.json, name: dev }
    gui: true
```

`gui` takes a plain `true` or `false`, no expression. Port names starting with `devlanes_` are reserved: a project file that names one fails to load; rename the port. Releases without GUI services refuse the key, so everyone on the project needs a release that has it.

## Drive the windows

Coordinates are window pixels from the top-left corner, the pixels of a screenshot. Each command returns once the app has the input; take a new screenshot to see the result.

| Goal | Command |
|---|---|
| GUI services of the lane and their windows | `devlanes gui ls` |
| Look at the main window | `devlanes gui screenshot desktop`, then read the PNG path it prints |
| Click | `devlanes gui click desktop 120 48`, `--button right`, `--double` |
| Type into the focused field | `devlanes gui click` the field first, then `devlanes gui type desktop 'hello'` |
| Keys and chords | `devlanes gui key desktop enter`, `devlanes gui key desktop ctrl+s` |
| Scroll | `devlanes gui scroll desktop 0 5` (positive DY scrolls down) |
| Resize | `devlanes gui resize desktop 1280x800` |
| Another window | `--window ID` or `--window TITLE`, from `gui ls` |
| A box lane's service, from the user's machine | `devlanes gui screenshot myapp@1:desktop` |

The input commands (`click`, `type`, `key`, `scroll`, `resize`) wake a frozen lane, as a click in the window does, and wait up to 5 seconds for it to thaw before acting. `click`, `type`, `key` and `scroll` also wait up to 3 seconds for a window that is resizing, so no screenshot or pause is needed first.

After a code change, check the app this way: `devlanes restart desktop` unless the app reloads itself, then `devlanes wait desktop`, then `devlanes gui screenshot desktop`.

The MCP tools `gui_ls`, `gui_screenshot`, `gui_click`, `gui_type`, `gui_key`, `gui_scroll` and `gui_resize` do the same; `gui_screenshot` returns the image.

`devlanes gui open UNIT` shows the windows on the user's desktop and fails for an agent (`gui_open_for_people`). Ask the user to run it, or to press `w` on the service in the TUI. Windows of a box's GUI services, and of GUI services on the user's own Linux machine, open by themselves unless `gui.auto_open` is false. No viewer opens on the user's own Windows machine, where the windows are already on the desktop.

## Errors

| Code | Meaning | Next step |
|---|---|---|
| `gui_host_missing` | No `devlanes-gui` next to `devlanes`. | Run the command in the hint; `devlanes update` for a script install. |
| `gui_host_failed`, `gui_unavailable` | The display did not start. With `library` in the data, a system library on Linux is missing or too old. | The user installs the packages the hint names ([Prepare a box for GUI apps](https://devlanes.run/docs/how-to/remote/prepare-a-box-for-gui-apps.md)); otherwise `devlanes doctor`. |
| `gui_window_locked` | The window takes no input: `frozen` (the lane did not thaw within 5 seconds), `resizing` (it was still resizing 3 seconds after the command waited for it), `waiting` (the app is reopening it), or `closed`. | `frozen`: run the hint, `devlanes debug thaw LANE` for a local lane or `devlanes gui ls --lane LANE` for a box's. `resizing`: run the command again. `waiting`: take a screenshot and retry. `closed`: `devlanes gui ls --lane LANE`. |
| `gui_no_host` | The service runs without a GUI host: on macOS, or on Windows when `hostless` in the error's data is `no_desktop_session`, `elevated` or `cannot_tell` (the daemon runs outside the signed-in desktop session, as administrator, or could not tell which). | On macOS, nothing to drive; its windows are on that machine's desktop. With `hostless`, ask the user to run `devlanes doctor` and restart the daemon as it says. |
| `gui_outside_window` | The coordinates are outside the window. | Take a screenshot for the current size. |
| `gui_off_in_daemon`, or a `config_error` saying the daemon is from a release without GUI services | The daemon is of a release without GUI services. | Ask the user before `devlanes daemon restart`, which restarts the services. |

A Linux machine needs `libpixman-1-0 libxkbcommon0 xkb-data` (Debian and Ubuntu names), and `xwayland libegl1` for X11 apps; installing packages needs `sudo`, so the user runs it. Without OpenH264, windows are sent uncompressed: slower, still correct.
