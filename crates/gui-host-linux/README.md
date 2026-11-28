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

The compositor offers `wl_compositor`, `wl_shm`, a seat with a pointer and a keyboard, the data device for clipboard text, `wl_output` with xdg-output, xdg-shell with popups, the cursor-shape protocol and xwayland-shell. It does not offer xdg-decoration, so every Wayland toolkit draws its own frame and asks to be moved, which the host forwards to viewers; X11 windows keep the viewer's frame unless their Motif hints turn the frame off. Each window and each popup is its own stream, cropped to the window geometry, and is drawn only when something in it committed and someone watches it.

The unit gets `WAYLAND_DISPLAY` (the socket `devlanes-gui-PORT` in `XDG_RUNTIME_DIR`, or in `devlanes-gui-UID` under the temporary directory when that is unset or not private), `XDG_SESSION_TYPE=wayland`, `WEBKIT_DISABLE_DMABUF_RENDERER=1`, and `DISPLAY` for the host's own Xwayland. It loses an inherited `WAYLAND_SOCKET`, `GDK_BACKEND`, `QT_QPA_PLATFORM`, `XDG_CURRENT_DESKTOP` and `XDG_SESSION_DESKTOP`, and `DISPLAY` when Xwayland does not run.

## Typing

The keyboard has a US layout the host owns. `Text` is typed with it as if no modifier were held: around each character the app is told only the modifiers that character needs, and characters the layout lacks get spare keys 203 to 255 through a keymap sent before them. Keys typed right after a click wait until the clicked app drew once, at most 150 ms, because some toolkits move focus one frame after the click.

## Requires

`libpixman-1` and `libxkbcommon` at run time, with the US layout of `xkb-data` (`xkeyboard-config`), and the `Xwayland` binary for X11 apps. Without Xwayland, or where `/tmp/.X11-unix` is read-only (WSLg), the host runs without X11 and says so in its notes. A frozen lane gets no events or frame callbacks until it thaws.

## License

Apache-2.0
