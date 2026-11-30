# devlanes-daemon

The per-user daemon behind every `devlanes` command and the TUI. It owns lanes, processes, containers, the proxy routes and `state.db`, and answers `devlanes-proto` requests over a Unix socket (a named pipe on Windows, through `devlanes_ipc::local`); concrete integrations (PTY runner, Compose, Docker, proxy, metrics) are injected by `bins/devlanes`.

## Usage

```rust
use std::{path::PathBuf, sync::Arc};

use devlanes_daemon::{
    Engine, EngineOptions, Handler, Options, Server,
    integrations::{CoreRunner, Integrations},
};
use devlanes_runner_pty::PtyRunner;
use devlanes_state::Store;

async fn serve(home: PathBuf) -> Result<(), Box<dyn std::error::Error>> {
    let socket = home.join("run/daemon.sock");
    let server = Server::bind(Options { home: home.clone(), socket: socket.clone() }).await?;
    let store = Store::open(home.join("state.db")).await?;
    let integrations = Integrations::with_runner(Arc::new(CoreRunner(PtyRunner::default())));
    let engine = Engine::new(EngineOptions::new(&home, &socket), store, integrations, server.shutdown_token());
    let handler: Arc<dyn Handler> = Arc::new(engine);
    server.run(handler, || Ok(())).await?;
    Ok(())
}
```

`Server::bind` takes the singleton lock first and fails with `Error::AlreadyRunning` when another daemon holds it. `run` reconciles before calling the readiness callback, then serves until the shutdown token is cancelled.

On Windows `Options::socket` is a pipe name (`\\.\pipe\...`). The home and `run` get an access list for the user, SYSTEM and Administrators (an empty directory others can reach is tightened, a non-empty one refused), junctions are refused, the lock is `LockFileEx` on `run\daemon.lock`, and a pipe name another process created first fails with `Error::EndpointTaken`.

## API

- `Server` / `Options`: socket, lock, peer check, framing and per-connection sessions.
- `Handler` / `Session`: the request, input and shutdown contract a server drives; `Session::local` serves in-process clients and tests.
- `Engine` / `EngineOptions`: the `Handler` that runs projects, lanes, tasks, units, logs, attach and metrics.
- `integrations::Integrations`: everything injected. Its traits are `UnitRunner`/`ManagedUnit`, `InfraProvider`, `RouteSink`, `PortInspector`, `ProcessTable`, `LaunchCheck`, `RemoteConnector` and `RemotePrompter`; `Integrations::with_runner` fills the rest with no-op providers. `start_gate` and `pressure` take the core `StartGate` and `PressureSource`; without a gate every service spawns at once.
- `units::UnitHost`: one running unit with its output pump, screen snapshot, log writer and state watch.
- `process::install_panic_hook`: routes panics into `daemon.log`.
- `shared_library::loader_failure`: the system library glibc's loader names when it cannot start a program, missing or too old; the daemon reads it from a GUI host that did not start, and `devlanes doctor` from `devlanes-gui version`.

## Config example

```yaml
# ~/.devlanes/config.yaml
ports:
  # Machine-wide pool that every lane's port block is allocated from; the default
  # stays below Linux's usual ephemeral range.
  range: 20000-32767
```

## Behaviour

- The daemon is a headless API: results are structured data with machine codes and data (`not_found`, `needs_env`, `port_in_use`); wording, hints and output modes belong to the clients.
- Processes stop only on an explicit request: `stop`, `lane clean`, `daemon stop` or reset-state. A failed unit stays failed; nothing restarts it. Daemon shutdown stops units and leaves containers running; `daemon.shutdown` (`ShutdownReason::Explicit`) runs the `lane.stop` tasks of lanes with live units first and answers with what it stopped and ran, and a signal (`ShutdownReason::Signal`) skips the tasks. With `EngineOptions::idle_exit` (a daemon a client spawned), `Handler::idle` resolves once the last event subscriber left and nothing ran or was in flight for the grace period; the server then exits with `ShutdownReason::Idle` if no client is connected.
- Client environments stay in memory. After a daemon restart, lanes that should run report `needs_env` until a `start` or `lane resume` from a shell.
- Each lane saves the services it runs (`lanes.services`) and its profiles. A start without units or profiles, and `resume`, start those services again, so a client can bring back what ran before the daemon stopped; this is never done without a request. Stopping a service drops it, a whole-lane stop or clean empties the set and the profiles, and daemon shutdown leaves them as they are. `Selection.transient` (`devlanes with`) changes none of it. Saved profiles and services the config no longer has are left out with a `saved_profile_removed` or `saved_service_removed` warning. A plain start lists the other lanes of its project waiting for an environment in a `lanes_to_resume` warning, with a count of other projects' waiting lanes.
- At startup, unfinished `unit_runs` whose recorded PID still has the recorded start time stay running and show as `orphaned`; `stop`, `restart`, `lane clean` and reset-state terminate them, checking each identity first. Containers are re-adopted by label and never stopped.
- A lane without activity for `lanes.throttle_after` runs its services at background priority, and after `lanes.freeze_after` they are suspended and the lane's own containers paused (`idle.rs`). Nothing stops: units stay `ready` with `power` set, and keep their ports and PIDs. Proxy requests (through `idle::IdleBoard`, which the composition root hands to the proxy), new TCP connections to the lane's ports, CPU use and client commands thaw the lane; stops, restarts and cleans thaw it first. A daemon that starts after a crash resumes left-over processes and unpauses lane containers.
- A GUI service (`gui: true`) gets a `devlanes_gui` port per replica and a GUI host (`gui.rs`): `devlanes-gui host`, started through the runner before the unit, whose ready line's variables go into the unit's launch as the `gui` layer; its removals take out only values from the client's environment, never ones the service's config sets. The host's facts from the ready line (the codecs it lacks, why X11 apps cannot start, also when the control connection reports X11 lost later) show on the unit in `status` while the host runs. The host is recorded with the unit's run, told the unit's identity over the control role, told when the lane freezes and thaws (it is never frozen itself), and stopped after the unit; its viewers' input is lane activity (`gui`). A host that does not come up fails the unit before it runs (`gui_host_missing`, `gui_unavailable`, `gui_host_failed`); one that dies later leaves the unit running and shows in `status` (`UnitSummary.gui`) and `debug why`. Without a backend (`GuiOptions::backend`), GUI services run without a host and say so. `exec` and `with` commands never get one. A stop or a unit that exits by itself tells the host, which shows its windows Closed and ends; a restart, of the unit or of the daemon (an update's included), stops the host without telling it, so viewers reconnect to the next one. Compatibility is the GUI protocol's: a `devlanes-gui` from another release that speaks it is accepted with a note. The host's processes count as the unit's in `debug top`, the start peaks and the CPU that keeps a lane awake.
- While the user config's `gui.auto_open` is true, the daemon starts `devlanes-gui view --auto` (`gui/auto_open.rs`) for each running GUI service whose display is not this machine's desktop: every mirrored box service, and local ones on a display of their own. It reads its services as the `devlanes gui` commands do (`gui::lookup`), opens a service once per period it runs, never doubles a viewer that holds the service's lock (`devlanes-gui-client`'s `instance`), takes on the ones an earlier daemon started, and ends those once the service has not run for 30 seconds (a box that is not connected counts as running) and when the daemon stops for good; a daemon restart, an update's included, leaves them open for the next daemon. A service that runs again after a stop gets a new viewer once the old one ended. A viewer is no unit, no run member and not in `debug top`; its input counts as lane activity only through the GUI host, like any viewer's. On Linux it needs the desktop variables the CLI passed (`devlanes_proto::VIEWER_DISPLAY_ENV`), and on Windows a visible window station (not a daemon started over SSH or as a service); without them it skips. A missing display or desktop session, a viewer that could not be started, and one that ended with a failure within 10 seconds of its start show on the unit as `GuiStatus.viewer` in `status`, which the CLI words with `devlanes gui open`, and none of them is started again in the same run of the service. They are not in `debug why`, since the unit itself did not fail. A viewer of the run that runs after all, such as one the user opened, takes the reason away.
- While a service unit runs, each `services.<name>.sync` entry is mirrored into its `to` folder (`local_sync.rs`, using `devlanes-sync`); `sync.status` lists them with `kind: local`.
- The binary refuses to start the daemon when `config.yaml` has an unknown or invalid key, naming the file and line; `doctor` checks the file again on every call, so an edit that would stop the next start shows up before it.
- Every service start, replicas and restarts included, waits for a slot from the start gate (`pacing.rs`). Waiting units are `queued` in `status` and `debug why`; `stop` withdraws them, and `Selection.all_at_once` skips the gate for one request. A start whose timeout passes while units are still queued returns `timed_out`, and those units start when their slot comes. A `lane.warning` event reports when the units being started usually peak above the available memory.
- Each start and restart gets a `start_id`, on its `lane.phase` events and its `StartResult`; `services:started` lists in `units` the units it spawns. `start`, `restart`, `resume`, `lane.new` and `wait` given `"events": true` stream their lanes' `lane.phase` (own starts only), `task`, `unit.changed` and `lane.changed` events on the request (`stream.rs`), so a client needs no `subscribe` connection.
- A start's `StartCtl` on its lane is the one record of it from the request to its end: what it brought up, whether it holds the lane (the lane reads `starting` while it is in its phases) and its cancel token. `end_start` removes it, emits the lane's `lane.changed` and then `start.ended {lane, start_id}`, once per start. A start that fails puts `lane`, `started`, `ran` and `whole_lane` into its error. A request that asks for it gets `start.accepted {lane, start_id}` once the record is installed, and `start.cancel` with that id fires the record's cancel token (`devlanes with` on Ctrl-C).
- While a phase runs, `lane.phase` events with `state: progress` say what it waits on (`phase_progress.rs`): during infra, each container's state from `InfraProvider::progress`, polled once a second and sent only when it changes; during setup and tasks, the entry or task running with its index and count.
- `infra.external` entries (`external.rs`) are units of kind and state `external` in every lane, with no process: their hostnames are routed to exactly the declared address, no unit is given their ports (the allocator's `never`), and a port devlanes listens on or any lane already uses fails the declaring lane with `config_error`. `exec` refuses their names and process commands answer `external_unit`. A box mirrors them to clients listing `external_units` while a lane of the project runs a service, task, exec or container.
- On a client, lanes that clash on hostnames, local or on connected boxes, get one decision (`remote/assign.rs`): a running local lane, then the box lane chosen with `remote.use` (kept in `remote_lane_choices`), then a stopped local lane, then the box connected first. The same lane on two boxes always clashes. It is recomputed whenever a registry, a link, a local lane or a choice changes. A local lane counts as running once its start passed its checks and while its containers are up, and a box lane counts once its mirror built its routes. The mirrors and the route publisher follow it (`remote/choice.rs`, `remote/mirror.rs`). Box port listeners and relays belong to the daemon (`remote/listeners.rs`): a switch points them at the new box without unbinding them and publishes the new box's routes in one step, and connections to the old box close once their answers are through.
- On a box, each connected client's mirror report (`remote.report`, `remote/report.rs`) is kept with its `status` entry, and `url` and `hosts` add the URL each reporting client opens.
- Pairing (`remote/pairing.rs`): on a box, `remote.pair` hands out one-time codes kept in memory (an outstanding code keeps an idle daemon from exiting), `remote.pairing.verify` and `remote.pairing.claim` answer the tunnel, and `remote_pairings` keeps only each token's SHA-256. `remote.revoke` deletes a pairing and ends that client's registry feeds. On a client, each box's token is in `remote_tokens`, and a link the box does not serve waits in `needs_pairing` with its listeners and routes until `connect` brings a code.

Lane discovery and port blocks are in `registry.rs`, the start pipeline and stop/restart/clean in `lifecycle.rs`, method handlers in `control.rs` and `query.rs`, startup reconciliation in `reconcile.rs`. Integration tests with fake runner, infra and process table are in `tests/it/`.

## License

Apache-2.0
