# devlanes-gui-fixture

A test app for the GUI hosts, built on winit and softbuffer: it opens a window that draws the colour grid of `devlanes_gui_host::pattern`, prints what it receives as lines on standard output and takes commands on standard input. The GUI host tests and the e2e tests run it as the app of a GUI service. It is never shipped.

## Usage

```sh
devlanes-gui-fixture --size 320x200 --title "acme fixture"
```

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
clipboard "copied text"
closed 1
```

`key` names winit's physical key code; `text` is a JSON string. Commands it reads:

- `open WIDTHxHEIGHT`: another main window.
- `popup WINDOW X Y WIDTHxHEIGHT`: a menu window at an offset from a window, on X11 only (an override-redirect window).
- `close WINDOW`: close a window as the app.
- `copy TEXT` and `paste`: set the clipboard and print it, on X11 only.
- `quit`, or the end of standard input.

The app exits when its last window closes.

## License

Apache-2.0
