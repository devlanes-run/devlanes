# devlanes-gui-host-windows

The Windows GUI backend: it shows the unit's windows, which open on the signed-in user's own desktop, to viewers, and passes viewers' clicks and keys to them through the desktop's one pointer and keyboard. It implements `devlanes_gui_host::Backend`; `devlanes-gui host --backend windows` runs it, and every call into Windows goes through `devlanes-sys-windows`.

## Usage

```rust,no_run
use devlanes_gui_host::{ServeOptions, serve, start_backend};
use devlanes_gui_host_windows::WindowsBackend;
use tokio::net::TcpListener;

async fn host(port: u16) -> Result<(), Box<dyn std::error::Error>> {
    // Fails with NoDesktopSession outside the user's desktop, Elevated as administrator.
    let running = start_backend(WindowsBackend::new()).await?;
    assert!(running.real_desktop());
    let listener = TcpListener::bind(("127.0.0.1", port)).await?;
    serve(listener, running, ServeOptions::new("acme:desktop")).await?;
    Ok(())
}
```

## Windows

The unit's processes are the members of its job, which the daemon shares with the host as a handle narrowed to queries (a guard against mistakes, not a boundary: a process of the same user can open the job with full rights); without one, the process tree under the unit's first process. A window event hook reports their windows as they appear, and a scan every second catches what it missed. Viewers get main windows and dialogs that are shown and not cloaked; helper windows, menus, dropdowns and tooltips are not windows of their own. Windows of any other process are never captured and never get input.

A picture is the whole visible window, title bar included, in physical pixels: the host thread is per-monitor DPI aware, so sizes, pictures and pointer positions agree on a scaled monitor. Every window keeps the viewer's own frame around that picture. Menus over the window are in its picture, cut at its edge. `Windows.Graphics.Capture` sends a picture only when the window changes, so the last one answers frame requests. A minimized window keeps its last picture and size; a resize asked of it is answered without a change, and a press on it restores it instead of reaching the app. A maximized window is restored before a resize.

## Input

The pointer and the keyboard are the machine's own, shared with the person at it. Before a press the host checks which window is on top at that point, before a key or text which window is in front; when it is not the unit's, the host brings the unit's window to the front, for presses as well as keys and text. It asks Windows for the foreground up to five times, reading the answer again after a few milliseconds each time, and from the second time on first sends a release of Alt to the window in front, which Windows takes as leave to switch; the release is skipped while Alt is held. When Windows keeps refusing (another program locked the foreground, or a menu is open), the input is dropped with one warning, and further input for that window is dropped without asking again for a second. A drag that leaves the window stops at its edge, measured against the window's place when the button went down, so dragging the title bar in the picture moves the window by the pointer's way and no further. A point on no monitor gets no press, wheel or motion. Keys go by scan code and Windows translates them with the layout of the window in front, which is the person's: a letter or US punctuation key, which a viewer sends for a shortcut, goes as the key that types the same character in that layout without a modifier, so Ctrl+Z is Ctrl+Z on a German or AZERTY host; digits, keys the layout types only with a modifier and every other key go by position. A key press, and each of its repeats, gets exactly the modifiers the viewer holds: modifiers the person holds are lifted around it. Keys and text sent right after a click are held, since some toolkits focus a field a frame after the click: until a captured picture of the clicked window composed a display refresh after the click, or 150 ms. Windows has no sign that the app read the click, and an animation or a blinking caret can present such a picture too, so a slow app can still lose keys sent within 150 ms of a click it was not ready for. Text goes as Unicode input, in chunks that each lift the modifiers held at that moment and press them again, so it arrives as given; the release of Alt or the Windows key is masked so it opens no menu, and when the unit's window leaves the front between chunks the rest is dropped. Nobody is told, since the protocol has no answer for dropped input: the viewer shows nothing, and `devlanes gui type` reports success. A held key repeats at the delay and speed set in Windows. Windows drops input to an elevated program from a host that is not elevated; the host logs it once per window.

## Clipboard

The clipboard is the machine's too. Text from a viewer replaces what the person at the machine copied. The unit's clipboard changes reach viewers: when the clipboard's owner is one of the unit's processes, or, for a program that copies without naming an owner window, when one of the unit's windows is in front. What the person copies elsewhere stays on the machine, and text marked private (`ExcludeClipboardContentFromMonitorProcessing`, or `CanIncludeInClipboardHistory` set to 0) never leaves it. A clipboard owner that is hung, or the unit's while the lane is frozen, is not read.

## Requires

The signed-in user's interactive session (not a service, not an SSH session) and a process that is not elevated; otherwise the backend does not start and says which.

## Measuring

The examples `frame_rate` (the frames a viewer gets from a window that redraws all the time) and `encoder_timing` (each H.264 encoder on captured pictures at 1080p, 1440p and 4K) open a fixture window without the focus and send no input; their doc comments have the commands.

## License

Apache-2.0
