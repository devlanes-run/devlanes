# devlanes-gui-host

The GUI host core: the `Backend` trait an OS backend implements, and `serve`, which serves a backend's windows to viewers, tools and the daemon over the devlanes GUI protocol. The test pattern in this crate is its one backend; the crate builds on `devlanes-gui-proto` for the messages and state machines and `devlanes-gui-codec` for encoding, and its tests drive it with `devlanes-gui-client`.

## Usage

```rust
use devlanes_gui_host::{ServeOptions, TestPattern, TestPatternOptions, serve, start_backend};
use devlanes_gui_proto::Token;
use tokio::net::TcpListener;

async fn host_test_pattern(port: u16, token: String) -> Result<(), Box<dyn std::error::Error>> {
    let (backend, _pattern) = TestPattern::new(TestPatternOptions::default());
    let backend = start_backend(backend).await?;
    let listener = TcpListener::bind(("127.0.0.1", port)).await?;
    // The display is up and the port listens: report what the unit needs.
    for (name, value) in backend.env() {
        println!("{name}={value:?}");
    }
    let mut options = ServeOptions::new("acme:desktop");
    options.control_token = Some(Token::new(token));
    // Runs until `options.shutdown` is cancelled or the backend stops.
    serve(listener, backend, options).await?;
    Ok(())
}
```

A backend runs on threads of its own and never blocks the host:

```rust
use std::sync::mpsc;

use devlanes_gui_host::{Backend, BackendControl, BackendError, Command, EventSink, Started};

struct Acme;

struct AcmeControl(mpsc::Sender<Command>);

impl BackendControl for AcmeControl {
    fn send(&mut self, command: Command) {
        // Queue it for the backend's thread; never block here.
        let _ = self.0.send(command);
    }
}

impl Backend for Acme {
    fn start(self: Box<Self>, events: EventSink) -> Result<Started, BackendError> {
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            for command in rx {
                // Apply the command, then report windows, frames and resizes.
                let _ = (&events, command);
            }
        });
        Ok(Started {
            control: Box::new(AcmeControl(tx)),
            env: vec![("WAYLAND_DISPLAY".into(), Some("devlanes-acme".into()))],
            real_desktop: false,
            x11: None,
        })
    }
}
```

## API

- `Backend`, `Started`, `BackendControl`, `EventSink`: how a backend starts, what it hands back (its control, the unit's variables, the real-desktop flag, and in `x11` why X11 apps cannot start, which goes into the ready line), takes commands and reports.
- `Event`, `Command`: what a backend reports (windows, frames with damage, cursor, moves, clipboard, applied resizes, X11 lost after the start, which goes to control connections that list the `x11` feature) and what it is asked to do (input, resize, close, focus, clipboard, a frame, whether a window is watched, the unit's identity, exit, freeze, thaw).
- `start_backend`, `RunningBackend`, `serve`, `ServeOptions`, `Listener`: start the backend, then serve it over a `TcpListener` or a channel of accepted streams.
- `TestPattern`, `TestPatternHandle`: a backend that draws a colour grid and a counter and records what it received.
- `pattern`: the grid, for test apps and checks.
- `conformance` (feature `test-support`): the checks every backend runs against itself. `run` covers a window, the grid, a click, text and a resize through any `Probe`; the `check_*` functions (keys, text as given whatever the viewer holds, text right after a click, a second window, a popup, closing, restart, freeze and thaw, the clipboard, the move notice) need an `AppDriver`, which opens windows, restarts, copies and pastes. `conformance::fixture::FixtureApp` is the `AppDriver` of the `devlanes-gui-fixture` app.

## Threads and timing

A host stops when `ServeOptions::shutdown` is cancelled, closing its connections without marking windows Closed (a restarted unit's viewers reconnect to the next host), and after a control connection's `UnitExited`, which shows every window Closed first. `ServeOptions::daemon` (a `DaemonWatch`) makes a host the daemon started end by itself once its daemon is gone: `ServeError::NoUnitIdentity` without the unit's identity, or once the unit is gone after the control connection closed.

`Backend::start` runs on the blocking pool and `BackendControl::send` must return at once, so a compositor's event loop or a capture thread stays on its own thread. Encoding and screenshots run on the blocking pool, one frame at a time per window and codec. Everything else runs on one task, driven by the clock of `tokio::time`, so tests on a paused clock are deterministic. A backend whose OS wakes that clock coarsely gives the task's waits a timer of its own (`BackendControl::wait_until`). In the host core's simulation of Windows' default 15.6 ms tick (`a_coarse_timer_costs_frames_of_a_window_at_60`), a window redrawing at 60 frames a second loses about one frame in five. On GitHub's Windows runner the frame rate was the same with and without the Windows backend's high-resolution timer, and no machine whose tick stays at 15.6 ms has been measured. The test pattern draws inside `send`, which is why its windows are at most 2048 pixels on a side. A resize locks its window (Resizing) until the first frame after it is queued, so a click aimed at the old layout is dropped; a size the app chose itself while no viewer streams the window locks nothing, since nobody sees the old picture and no frame would come. The log has an info line for each viewer that connects and for each window it streams, naming the codec and whether a hardware or software encoder makes it, again when a window moves to another codec.

## Limits

At most 64 welcomed connections at once; one more is refused with "too many GUI connections". At most 16 may wait for their hello; a new connection past that closes the one that waited longest. A connection that does not read is closed past its write queue cap, and one with more than 4 screenshots or 16 syncs unanswered is closed too. Past 16 screenshots encoding across the host, a request is answered as failed, and clipboard text reaches the app at most every 200 ms, the newest text winning.

## License

Apache-2.0
