# devlanes-gui-host-linux

The Linux GUI backend: a headless Wayland compositor per GUI service, built on Smithay with the Pixman renderer, that implements `devlanes_gui_host::Backend`. `devlanes-gui host --backend linux` runs it; the unit's apps connect to its socket, and X11 apps reach it through Xwayland.

## Usage

```rust,no_run
use devlanes_gui_host::{ServeOptions, serve, start_backend};
use devlanes_gui_host_linux::{LinuxBackend, LinuxOptions};
use tokio::net::TcpListener;

async fn host(port: u16) -> Result<(), Box<dyn std::error::Error>> {
    let running = start_backend(LinuxBackend::new(LinuxOptions::new(port))).await?;
    // WAYLAND_DISPLAY, DISPLAY and the rest, for the unit.
    for (name, value) in running.env() {
        println!("{name}={value:?}");
    }
    let listener = TcpListener::bind(("127.0.0.1", port)).await?;
    serve(listener, running, ServeOptions::new("acme:desktop")).await?;
    Ok(())
}
```

## The display

The compositor offers `wl_compositor`, `wl_shm`, a seat with a pointer and a keyboard, the data device for clipboard text, `wl_output` with xdg-output, xdg-shell with popups, the cursor-shape protocol and xwayland-shell. It does not offer xdg-decoration, so every Wayland toolkit draws its own frame and asks to be moved, which the host forwards to viewers; X11 windows keep the viewer's frame unless their Motif hints turn the frame off. Each window and each popup is its own stream, cropped to the window geometry, and is drawn only when something in it committed and someone watches it. A window nobody watches gets frame callbacks about once a second, and every frame again while a frame request waits or for 2 seconds after input reached it, so an animation nobody sees costs little. Frame callbacks keep a 60 Hz pace, each tick scheduled from the one before. Popups are kept inside the output or their window, whichever reaches further. Clipboard text moves as UTF-8 only (`text/plain;charset=utf-8`, `UTF8_STRING`).

The unit gets `WAYLAND_DISPLAY` (the socket `devlanes-gui-PORT` in `XDG_RUNTIME_DIR`, or in `devlanes-gui-UID` under the temporary directory when that is unset or not private), `XDG_SESSION_TYPE=wayland`, `WEBKIT_DISABLE_DMABUF_RENDERER=1`, and `DISPLAY` for the host's own Xwayland. It loses an inherited `WAYLAND_SOCKET`, `GDK_BACKEND`, `QT_QPA_PLATFORM`, `XDG_CURRENT_DESKTOP`, `XDG_SESSION_DESKTOP` and the input method choices (`GTK_IM_MODULE`, `QT_IM_MODULE`, `XMODIFIERS`, `SDL_IM_MODULE`, `CLUTTER_IM_MODULE`), and `DISPLAY` when Xwayland does not run.

## Xwayland

Xwayland starts with the host, listening on a filesystem socket only, and stays up while its window manager is connected, also when the unit's last X11 app exits. When it crashes it is started again on the same display, so `DISPLAY` stays valid; after 3 exits in a row that each came within 30 seconds of a start, the host gives X11 up. The display's number stays the unit's until the host exits, also after X11 was given up, so no other host takes it and a later X11 app of the unit gets a refused connection. Why X11 apps cannot start is a typed fact, `Started::x11`: Xwayland not installed, `/tmp/.X11-unix` read-only or missing (the system creates it at boot; the host never does, since a directory every account shares must not belong to this one), a start that took over 10 seconds, a server that kept exiting, or a window manager that failed. A host that announced a display and loses it tells its control connection with `X11Lost`.

## Typing

The keyboard has a US layout the host owns. `Text` is typed with it as if no modifier were held: around each character the app is told only the modifiers that character needs, and characters the layout lacks get spare keys 203 to 255 through a keymap sent before them. A text that needs more than one keymap sends one per turn of the compositor's loop, so it never holds up other clients. Keys typed right after a click wait until the clicked app drew once, at most 150 ms, because some toolkits move focus one frame after the click. A menu that holds the keyboard keeps it while viewers type into its window.

## Requires

`libpixman-1` and `libxkbcommon` at run time, with the US layout of `xkb-data` (`xkeyboard-config`), and the `Xwayland` binary for X11 apps with `libEGL.so.1`, which Xwayland needs even without a GPU (`libegl1` on Debian and Ubuntu); an Xwayland that dies while it starts is reported at once as `exited`, with its own first error as the detail. Without Xwayland, or where `/tmp/.X11-unix` is read-only (WSLg), the host runs without X11 and reports why. A frozen lane gets no events or frame callbacks until it thaws; it then gets the releases of what was held, the newest clipboard text and the last focus change.

## Limits

Xwayland runs without an Xauthority cookie, since passing one with Smithay 0.7 takes `unsafe` code, which this crate does not have. Who can connect to the unit's X server is then limited only by the permissions of its socket in `/tmp/.X11-unix`, not by a secret the unit holds.

A hung Xwayland is not killed at the 10 second start timeout: Smithay 0.7 gives the host no handle to the process. The host ends its Wayland connection and ignores it from then on, and it goes when the host exits.

An X11 app reads the X server's current keymap when it is told the keymap changed, not the one sent before its keys, so a spare key typed into an X11 window keeps its character for 250 ms and a long text of distinct characters waits that long every 53 of them; winit was checked from its source and xev by hand, while GTK 3, Qt's xcb backend and Java, which read keymaps their own ways, were not, and one of them lagging longer could still read a few characters of the next keymap. A text that needs several keymaps is typed over several turns of the loop; when the lane freezes in between, the rest of it is dropped, as other input to a frozen lane is.

## License

Apache-2.0
