# devlanes-gui-fixture

A test app for the GUI hosts, built on winit and softbuffer: it opens a window that draws the colour grid of `devlanes_gui_host::pattern`, prints what it receives as lines on standard output and takes commands on standard input. The GUI host tests and the e2e tests run it as the app of a GUI service. It is never shipped.

## Usage

```sh
devlanes-gui-fixture --size 320x200 --title "acme fixture"
devlanes-gui-fixture --focus-delay --decorations
```

`--size` and `--title` set the first window (titles end in the window's number). `--focus-delay` drops keys between a press and the window's next picture, printing `dropped` for each, as toolkits that move focus a frame after the click do. `--decorations` asks for the window manager's frame on main windows, where the default asks for none. `--animate` draws again at every frame the display allows, with a moving band, for measuring a host's cost. `--inactive` opens windows without taking the focus, for tests on a desktop someone uses.

Lines it prints, one per event, windows numbered from 1:

```text
opened 1 320 200
resized 1 320 200
focused 1 true
pressed 1 120 80 left
released 1 120 80 left
wheel 1 0 -1
key 1 down ShiftLeft
modifiers 1 shift
text 1 "A"
wm_char 1 0041 1
dropped 1
armed 1
dragging 1
copied "copied text"
clipboard "copied text"
closed 1
error no window 3
```

`key` names winit's physical key code; `text`, `copied` and `clipboard` carry JSON strings. On Windows a `wm_char` line gives each `WM_CHAR` message as Windows delivered it, with its UTF-16 unit in hex and its repeat count, and a character outside the Basic Multilingual Plane, such as an emoji, gets its `text` line from the two halves of its surrogate pair, which winit reports without text. An `error` line answers a command the app could not carry out, with the reason.

Each picture carries the window's draw count along its bottom edge: 32 bits from the left, each an 8-pixel square, white for 1 and black for 0, so every picture differs from the one before and a measurement can tell how often the app drew; the grid's checks look only at the cells' centres. Commands it reads:

- `open WIDTHxHEIGHT`: another main window.
- `popup WINDOW X Y WIDTHxHEIGHT`: a menu window at an offset from a window, on X11 only (an override-redirect window).
- `close WINDOW`: close a window as the app.
- `drag WINDOW`: the next left press in that window starts an interactive move, as a press on a title bar does; it answers `armed`, and the press `dragging`.
- `copy TEXT` and `paste`: set the clipboard (answered with `copied`) and print it (`clipboard`), on X11 only.
- `quit`, or the end of standard input.

The app exits when its last window closes.

## License

Apache-2.0
