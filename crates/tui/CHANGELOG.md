# devlanes-tui

## 0.18.0 — 2026-12-07

### Minor changes

- [a75ba95b](https://github.com/devlanes-run/devlanes/commit/a75ba95bdd421c3a374f3bdf8425dbe67af6013e) Added `devlanes remote connect <pairing-code>`, which pairs with a box and connects to it peer to peer, without SSH.
  
  Run `devlanes daemon pair` on the box, then `devlanes remote connect <pairing-code>` here. The box needs `devlanes daemon install` to stay reachable. [Connect to a box](https://devlanes.run/docs/how-to/remote/connect/) has the steps.
  
  `devlanes daemon pair` now prints a pairing code in every output mode. For a box reached over SSH or through a command, `devlanes daemon pair --short` prints the short pairing code that `--code` takes. A script that read the code from `devlanes daemon pair --output plain` needs `--short` added.
  
  `devlanes daemon pair --ephemeral` pairs a throwaway box. Your machine forgets it when you disconnect it, or after `remote.forget_throwaway_after` without an answer (1 hour by default). Forgetting it deletes the folders synced from it.
  
  A `remote.boxes` name longer than 63 characters now fails the config. An older devlanes cannot open the state database once this release has run.
  
  <!-- highlight
  title: Connect to a box without SSH
  body: On the box, run `devlanes daemon pair` or press p in the Boxes view. Here, run `devlanes remote connect <pairing-code>`, or press n in the Boxes view and paste the code. The two machines connect peer to peer, with no SSH account on the box.
  -->

### Patch changes

- [4730426f](https://github.com/devlanes-run/devlanes/commit/4730426fce66fcf5d868fd00d21793f3928aeaab) Changed the TUI to mark box-only projects with `⇄` and box lanes as `read-only`.
- [c3135f2d](https://github.com/devlanes-run/devlanes/commit/c3135f2dff8ff4382ec0b48256b9c7e0eefbaafe) Changed the TUI's Boxes view to one row per box, with the path its connection takes and its latency.
- [c1136828](https://github.com/devlanes-run/devlanes/commit/c1136828a87dc67d1e7b3daf13a0025d6d4407a1) Added `devlanes logs --box BOX project@lane:unit` to read or follow a box service's or task's log here.
  
  The TUI shows a box service's or task's log in its pane, under its details. A box shares the logs of its services and tasks with every machine it serves. Hidden services and containers keep theirs. Both machines need this release.
  
  <!-- highlight
  title: Read a box's logs from your machine
  body: Select a box service or task in the TUI to see its log, or run `devlanes logs --box my-vps myapp@1:api -f`. Both machines need this release.
  -->
- [99e7c094](https://github.com/devlanes-run/devlanes/commit/99e7c0941f499af47d0df22ecd0d2f888a3bc573) Fixed a box paired peer to peer that revoked this machine showing as unreachable after a restart or a reconnect.
  
  An older devlanes cannot open the state database afterwards.
- [c18620fe](https://github.com/devlanes-run/devlanes/commit/c18620febcc91690c3de08c088c0f0a2af069bad) Changed boxes that revoke this machine to drop their lanes, ports and hostnames here and say they revoked it.
- [0cd61152](https://github.com/devlanes-run/devlanes/commit/0cd61152990699d911068bcb0d1ccd19e6df5384) Changed the TUI's Boxes view to give this machine's clients the room when no box is connected.
- [0cd61152](https://github.com/devlanes-run/devlanes/commit/0cd61152990699d911068bcb0d1ccd19e6df5384) Changed the TUI's copy notice to say copied, or why the copy failed.
- [3d0df955](https://github.com/devlanes-run/devlanes/commit/3d0df95597bfb8fc4c07640ab3350a24b7aa0325) Fixed `devlanes setup` and the TUI's setup prompt aborting without sudo: steps that need root are skipped with what to run instead.
  
  A failed `sudo -v` no longer stops the steps that need no root, the TUI and `devlanes start` stop offering steps setup cannot run, and `devlanes doctor` shows the system store as a warning with the commands to run as root.
- [4730426f](https://github.com/devlanes-run/devlanes/commit/4730426fce66fcf5d868fd00d21793f3928aeaab) Changed the TUI's pairing code dialog to show only the code and to say when the other machine paired.
  
  Every confirm names its action in its border. The lane clean confirm (`C`) takes `y`, and `enter` no longer confirms it.
- [0cd61152](https://github.com/devlanes-run/devlanes/commit/0cd61152990699d911068bcb0d1ccd19e6df5384) Changed the TUI's pairing code dialog to close once the other machine pairs.
- [4730426f](https://github.com/devlanes-run/devlanes/commit/4730426fce66fcf5d868fd00d21793f3928aeaab) Changed the TUI's options page to show the `remote.*` keys on a tab of their own.

## 0.17.0 — 2026-11-28

### Patch changes

- [e66f222c](https://github.com/devlanes-run/devlanes/commit/e66f222cbe02dffb5379d23348eb5e605aff5ed7) Changed a box that stays unreachable to be retried every 2 minutes instead of every 30 seconds.
  
  `devlanes remote connect BOX`, or Enter on the box in the TUI's Boxes view, tries again at once.

## 0.16.0 — 2026-11-23

### Minor changes

- [7cd831d1](https://github.com/devlanes-run/devlanes/commit/7cd831d172b11c471bbeba1c4816178a97bfbf37) Changed variable names on Windows to keep the case they are written in, so Gradle's `ORG_GRADLE_PROJECT_` properties work.
  
  Names in `env show`, `--explain` and `env export` output keep their spelling (for example `Path`), so look them up case-insensitively. Restart the daemon after updating so `${{ env.X }}` in infra fields finds any spelling.

## 0.13.1 ... 0.15.0 — 2026-11-20

Version bump only, to follow other packages.

## 0.13.0 — 2026-11-09

### Patch changes

- [8b189bf9](https://github.com/devlanes-run/devlanes/commit/8b189bf9d017fcee53ad9215c26123b2270d210e) Fixed the TUI not notifying a crashed service while other services of its lane were still starting.
- [94511d28](https://github.com/devlanes-run/devlanes/commit/94511d280c3a565085c90e60b3bbfbffe938d359) Fixed `devlanes remote use` right after `devlanes remote connect` saying the lane is chosen but not mirrored yet.
  
  A choice that applies later, once its box connects or its lane is mirrored, now sends the same `lane_switched` notice as one that applies at once, and `remote use` and the TUI say which of the two it waits for. Choosing a box lane with nothing to mirror now says so, instead of pointing to `remote ls`.
- [36cbe7b4](https://github.com/devlanes-run/devlanes/commit/36cbe7b497f773aac89902cb65a42ecfc8ec28fe) Changed `devlanes status` to report a running exec command, task or infra command as `running`, JSON included.
  
  Scripts and MCP consumers that matched `ready` for exec units or `starting` for running tasks should match `running`. A task stopped by its own `timeout:` now reads `failed` with reason `task_timeout` everywhere. `run` answers, `task` events and the last run in `run --list` use the same words as `status`: `exited`, `failed` or `stopped` (they said `done`, a stopped task `failed` in events and `interrupted` in the list).
- [40afbabe](https://github.com/devlanes-run/devlanes/commit/40afbabe21bbc5431a65a080085d9e023dfbe5ce) Fixed the unit picker and the TUI choosing a `lane new` lane instead of the folder's own lane.
- [a3adedfa](https://github.com/devlanes-run/devlanes/commit/a3adedfab7e0226e781dbfbd0d96cd5d3fd4421a) Changed the error for a config value with no value in the lane, such as an unset `${{ env.X }}`, to stop calling `devlanes.yaml` invalid.
  
  Its JSON code is `unresolved_value` instead of `config_error` or `lane_env_unresolved`, for services, tasks, `exec` and `env show` alike. Older clients show the code and message without the variable's name.
- [4158a194](https://github.com/devlanes-run/devlanes/commit/4158a1943384987241920e909beed7bb111b584d) Fixed `devlanes restart <unit>` through `devlanes mcp` keeping an `--env` value from an earlier command.
- [e4cf749b](https://github.com/devlanes-run/devlanes/commit/e4cf749b66c80f3ce28a67fb338ad73e1698a03d) Fixed `devlanes with` leaving units running when Ctrl-C interrupted its start.
  
  `with` needs a daemon of this release: run `devlanes daemon restart` when it says the daemon is outdated.
- [a4108390](https://github.com/devlanes-run/devlanes/commit/a4108390ab5093951c1075317bc93a2000030196) Fixed Windows units ended by a stop showing exit codes such as -1073741510, 255 or 1 instead of a signal, as on macOS and Linux.
  
  just recipes and Git's `bin\bash.exe` now show the code they return, `512` when their shell ended on Ctrl-C.

## 0.12.0 — 2026-11-07

### Patch changes

- [00d1870](https://github.com/devlanes-run/devlanes/commit/00d1870829ef88ec951452efd6d0fbde4af9069b) Fixed the TUI opening on another project's lane in a folder shared by several projects.
  
  It also opens on the project `-p` names.
- [8c98423](https://github.com/devlanes-run/devlanes/commit/8c98423b5737190e5c480826fac0d0d4bc4b84a3) Fixed the TUI top bar cutting its message short on wide terminals when the project tabs do not fit.

## 0.11.3 — 2026-11-06

Version bump only, to follow other packages.

## 0.11.2 — 2026-11-02

### Patch changes

- [fef7c86](https://github.com/devlanes-run/devlanes/commit/fef7c863cf1a266174c8bed86a23767e0a30dee4) Changed `daemon.exit_when_idle` to stop the daemon about 15 seconds after the last TUI closes instead of 30.
  
  The summary printed when the TUI closes now says `stopping in 15s` instead of `running` when nothing keeps the daemon up.

## 0.11.1 — 2026-11-01

### Patch changes

- [22d6f20](https://github.com/devlanes-run/devlanes/commit/22d6f2063df1696a4511831d010c63b4a5a0fa6a) Changed the TUI's 16-color palette, which Windows Terminal gets, to draw dialog borders, the focused panel and inline code in the terminal's yellow.
- [22d6f20](https://github.com/devlanes-run/devlanes/commit/22d6f2063df1696a4511831d010c63b4a5a0fa6a) Changed the dialog after an update to show breaking changes and up to five highlights.
  
  Press `o` in it to open the release notes. `devlanes update` and the install scripts now end with a link to them instead of the full text. Set `updates.highlights: false` in the user config to stop the dialog from opening by itself.

## 0.11.0 — 2026-11-01

Version bump only, to follow other packages.

## 0.10.0 — 2026-11-01

### Patch changes

- [b620780](https://github.com/devlanes-run/devlanes/commit/b62078026d18be567d5e1d238f89840a8aa2778b) Changed `devlanes daemon restart` to return as soon as the new daemon answers, listing the lanes that start again.
- [b620780](https://github.com/devlanes-run/devlanes/commit/b62078026d18be567d5e1d238f89840a8aa2778b) Changed release checks to run every 4 hours and when the TUI opens, reading the version from the registry devlanes was installed from.
- [b620780](https://github.com/devlanes-run/devlanes/commit/b62078026d18be567d5e1d238f89840a8aa2778b) Added each box's and each connected client's devlanes version to the TUI's Boxes view, `devlanes remote ls` and `devlanes daemon clients`.
- [b620780](https://github.com/devlanes-run/devlanes/commit/b62078026d18be567d5e1d238f89840a8aa2778b) Removed `devlanes certs trust` and `certs untrust`; use `devlanes setup`, which works out what this machine needs and asks once.
  
  Run `devlanes setup` instead of `certs trust --hosts --resolver`, and `devlanes setup --remove` instead of `certs untrust --hosts --resolver`.
  The TUI offers to run it when HTTPS or hostnames need it.
- [b620780](https://github.com/devlanes-run/devlanes/commit/b62078026d18be567d5e1d238f89840a8aa2778b) Added `devlanes update` and the TUI's `U` key, which install the latest release the way devlanes was installed, restart the daemon and bring its lanes back.
  
  `u` no longer hides the release notice.
- [b620780](https://github.com/devlanes-run/devlanes/commit/b62078026d18be567d5e1d238f89840a8aa2778b) Added a What's new dialog the first time the TUI opens after an update, and `devlanes update --notes`.

## 0.9.0 — 2026-10-29

### Patch changes

- [31c5a3f](https://github.com/devlanes-run/devlanes/commit/31c5a3f75f97742e5b5f96d22567608c9929e1b3) Added `devlanes remote use` and the TUI's `m` key to choose which box serves a lane that several boxes run.
  
  A switch moves the lane's hostnames and ports to the other box at once and closes open connections to the old box. The same lane on two boxes is now mirrored from one of them, even when their hostnames differ. To work with both at once, run the lane under another lane number or project on one box. In the TUI, box lanes now join the lanes row of the local project with the same name, and lanes this machine does not mirror are grey. See [several boxes with the same project](https://github.com/devlanes-run/devlanes/blob/main/docs/guides/remote-multiple-boxes.md).

## 0.8.1 — 2026-10-28

### Patch changes

- [effb343](https://github.com/devlanes-run/devlanes/commit/effb343649781d8c516285391605f27d192c66c0) Fixed `pty: true` units on Windows whose output leaves a color active stopping to follow the TUI pane's size, which left a gap of empty rows above the cursor and blank lines in the log, and a scrolled-back pane jumping up when the unit's screen got shorter.

## 0.8.0 — 2026-10-28

### Patch changes

- [0befd1d](https://github.com/devlanes-run/devlanes/commit/0befd1d1c48705308b4dbd6c9759f8ee6d71d05c) Added `devlanes reload`, which applies project file and `.env` edits to a running lane: it stops removed services, restarts changed ones and starts added ones.
  
  `devlanes status` and the TUI show what each edit changed, `r` on a changed lane in the TUI reloads it, and `devlanes restart` without services restarts the whole lane instead of asking which to restart.

## 0.7.1 — 2026-10-28

Version bump only, to follow other packages.

## 0.7.0 — 2026-10-28

### Minor changes

- [0e02c1b](https://github.com/devlanes-run/devlanes/commit/0e02c1b8e218bb470869e1e98c0631a5586ebf85) Changed how devlanes keeps a unit's output: `devlanes logs` holds each line once, as the unit's terminal showed it, also after a Windows console repaints its window on a resize, and the TUI's unit pane scrolls from the screen into older output and on into the log as one view, without flickering or switching to a separate stored-logs view.
  
  Typing into a unit or zooming its pane keeps its output on screen instead of reopening the stream. Lines a program rewrites in place (progress lines) are logged again with their new text, and output a program draws on the alternate screen (editors, pagers) is not logged.

### Patch changes

- [9c1090e](https://github.com/devlanes-run/devlanes/commit/9c1090e6d6e5bc7557453415dc9732bcab1dfe84) Added `remote.start_daemon` to the user config of a box: set to `false`, `devlanes remote connect` no longer starts the box's daemon, and the client reports the stopped daemon and retries until it runs.
- [01fb93f](https://github.com/devlanes-run/devlanes/commit/01fb93f56d3265cfe7756d4742dba08c93cc1fd0) Changed `s` in the TUI to mark the service queued at once, say what it waits for (`waiting for migrate-db`, `3rd in line`), ignore a second `s` on a queued service, and name start steps in the header as `containers` or the running task instead of raw phase names.
- [2af244b](https://github.com/devlanes-run/devlanes/commit/2af244b6c8eec77b6612f01f916b06d8d21e0638) Fixed the TUI daemon page (`D`) scrolling its log seconds behind the mouse wheel.
- [9c1090e](https://github.com/devlanes-run/devlanes/commit/9c1090e6d6e5bc7557453415dc9732bcab1dfe84) Added `infra.external.<name>` for a server devlanes does not run: every lane lists it as a unit of kind `external`, the proxy routes its `hosts` to its loopback `address`, and machines connected with `devlanes remote connect` mirror it while a lane of the project runs.
  
  A server only you run goes in `devlanes.local.yaml`; see `docs/guides/infra.md#external-ports`:
  
  ```yaml
  infra:
    external:
      pgadmin:
        address: 127.0.0.1:5050
        hosts: "pgadmin.${{ lane.domain }}"
  ```
- [9c1090e](https://github.com/devlanes-run/devlanes/commit/9c1090e6d6e5bc7557453415dc9732bcab1dfe84) Added a boxes view to the TUI (`B`) that connects, resumes and disconnects boxes and asks ssh's prompts and the pairing code there.
  
  Connected boxes' projects get tabs after the local ones (`acme @hetzner`), read-only, and a box unit's pane shows its ports, mirror state and the URLs that open it here. The view also lists this machine's clients: `x` revokes one after asking and `p` shows a pairing code for another machine. `devlanes remote ls --json` entries also carry the box's `registry`, each port's `state` and each route's `url`.
- [9c1090e](https://github.com/devlanes-run/devlanes/commit/9c1090e6d6e5bc7557453415dc9732bcab1dfe84) Changed `devlanes remote connect` so a box serves only machines it paired with, and added `devlanes daemon pair`, `devlanes daemon clients`, `devlanes daemon revoke`, `remote.require_pairing` and `remote.allow_connections`.
  
  A machine's first connection to a box needs a one-time code: run `devlanes daemon pair` on the box, then `devlanes remote connect <box> --code <code>` here, or enter the code when `devlanes remote connect <box>` asks. Later connections, including those after a daemon restart, need none. To let every machine that gets in over SSH connect without a code, as before, set `remote.require_pairing: false` in the box's user config. To turn every machine away, set `remote.allow_connections: false`. See "Pairing" in `docs/remote.md`.
- [45730f6](https://github.com/devlanes-run/devlanes/commit/45730f6934a93a72ef532c225ec8eff85422004b) Changed the TUI monitor to sort units by name by default and switch the sort with the left and right arrows (`h` and `l` still fold lanes), and to draw each row's CPU history as dotted braille with two seconds per cell.
  
  The kind, peak and uptime headers now show their sort arrow instead of `…`, and uptimes of 10 hours or more no longer push the rest of the row out of line.
- [9c1090e](https://github.com/devlanes-run/devlanes/commit/9c1090e6d6e5bc7557453415dc9732bcab1dfe84) Added `remote.boxes.<name>.command` to the user config, so `devlanes remote connect <name>` reaches a container, pod, WSL distribution or codespace by running a command such as `docker exec` instead of SSH.
  
  ```yaml
  remote:
    boxes:
      acme:
        command: [docker, exec, -i, acme, devlanes, tunnel, --stdio]
  ```
  
  See `docs/guides/remote-command.md`.
- [9c1090e](https://github.com/devlanes-run/devlanes/commit/9c1090e6d6e5bc7557453415dc9732bcab1dfe84) Changed the TUI's view buttons to `Monitor`, `Daemon` and `Boxes`, always shown, with the first letter as the key. When the top bar is too narrow, Monitor, then Daemon, then Boxes shrink to their letter.
- [76f6716](https://github.com/devlanes-run/devlanes/commit/76f67163f90f6857092f8e42e44f1cbdc1acaf6d) Changed the TUI while the daemon restarts, stops or does not answer: every view shows what is happening above the live daemon log, the `devlanes` logo turns grey or red, and the view comes back once the daemon answers. Confirm dialogs no longer repeat their question as a title.

## 0.6.1 — 2026-10-27

Version bump only, to follow other packages.

## 0.6.0 — 2026-10-26

### Minor changes

- [8015a60](https://github.com/devlanes-run/devlanes/commit/8015a60fe48fae958e0fd0c22e0aa260c7c3acbc) Added idle lanes: after `lanes.freeze_after` (default 15m) without activity, devlanes freezes a lane's processes and its own containers, and the next request, connection or command resumes them.
  
  On macOS and Windows, `lanes.throttle_after` (default 5m) first runs an idle lane at background priority. Set `services.<name>.keep_awake: true` on workers that must keep running. `0s` turns either setting off. See `docs/guides/lifecycle.md`.

### Patch changes

- [ccb763b](https://github.com/devlanes-run/devlanes/commit/ccb763b1808ffaa61af47dd781c70cca0644aa88) Fixed `devlanes` and `devlanes ui` showing "No projects yet" when opened in a repository with a devlanes.yaml that no other command had run in; the project now opens as a tab.
- [94453b9](https://github.com/devlanes-run/devlanes/commit/94453b9363165ffe038e4e55ef40287ba4e35e1e) Fixed the monitor (`M`) erasing the graph history of units, lanes and containers once they stopped or were cleaned.
  
  They stay in the table as stopped until their samples leave the graph. A stopped lane no longer counts toward the monitor's current CPU and memory, and `status` no longer shows the last reading of a unit that failed.
- [a7472f6](https://github.com/devlanes-run/devlanes/commit/a7472f6affae0e0d4e86ccfd7a26bb614a6c40b0) Fixed the first `devlanes` command on a busy machine, or one run while another started the daemon, failing with "daemon is unreachable" while the daemon was still starting.
  
  The command now waits as long as the daemon makes progress. When one startup step hangs for 30 seconds it fails with "the daemon has not finished starting", names the step and hints `devlanes daemon logs`.

## 0.5.0 — 2026-10-26

### Minor changes

- [edc8274](https://github.com/devlanes-run/devlanes/commit/edc8274b1423f7370cbaaae258f617037857edf3) Changed a plain `devlanes start` (and `s` on a lane in the TUI) to bring back the services the lane ran before, after a reboot, a daemon crash or `daemon stop`, including ones started by name.
  
  `devlanes stop` without units now also forgets the lane's profiles, so the next plain start uses the `default` profile. A plain start names the other lanes that ran so `devlanes lane resume` can bring them back, and `devlanes with` no longer changes what a lane brings back. Set `start.restore: false` in `~/.devlanes/config.yaml` to always start the `default` profile.

### Patch changes

- [488f5be](https://github.com/devlanes-run/devlanes/commit/488f5bee3ef717386e6ea4ece47870af144ce613) Changed http readiness timeouts to name the request that failed, such as `GET /-/health (Host: 127.0.0.1:20008) answered 404`, and to suggest `ready.http.host` alongside `path` and `status`.
- [9358913](https://github.com/devlanes-run/devlanes/commit/9358913dc7705cf14ec78ae44f957aad388bca01) Added a summary printed when the TUI closes: the devlanes banner, the lane shown last with its state, whether the daemon still runs, and the command that stops the lane while it runs.
- [8e3a939](https://github.com/devlanes-run/devlanes/commit/8e3a9396b46ed150536bff85c2fd77575162cf26) Fixed the TUI pane losing its colors, cutting long lines and jumping back to the newest line when scrolling up past a service's or task's screen into its stored logs.

## 0.4.4 — 2026-10-26

### Patch changes

- [b3a2ee0](https://github.com/devlanes-run/devlanes/commit/b3a2ee03f66aa8c7515008f37031468fbc92c2ae) Added `devlanes run infra.setup.<name>` and `devlanes run infra.teardown.<name>` to run one setup or teardown entry. In the TUI, `s` and `r` on a setup step now run that entry instead of failing with "no lane or unit named setup.<name>" (a teardown step asks first), and steps are listed by their entry name, such as `databases` under `setup`.
- [9a6e93f](https://github.com/devlanes-run/devlanes/commit/9a6e93f88aa5ab73e833c4d16a7e5a654d448a88) Added scrolling and text selection to the checks box on the TUI's daemon page; there `Tab` moves between the checks and the log instead of switching projects.
- [057966d](https://github.com/devlanes-run/devlanes/commit/057966d225932708635cc616c5e38afd80dce095) Changed the TUI monitor (`M`) to keep each project's shared infra on top and its lanes in lane order, and fixed its devlanes graphs showing less memory and CPU than used while shared containers run and drawing separate stripes for the time before it was open.
- [9a6e93f](https://github.com/devlanes-run/devlanes/commit/9a6e93f88aa5ab73e833c4d16a7e5a654d448a88) Changed the stop timeout warning in `devlanes doctor` and the TUI's daemon page to a shorter line, with its units listed on a separate line.
- [b3a2ee0](https://github.com/devlanes-run/devlanes/commit/b3a2ee03f66aa8c7515008f37031468fbc92c2ae) Added the TUI error list: `e`, or a click on the error in the header, shows the whole error the header cuts, steps back through earlier ones and copies them; a failed run of a task that has not run yet now shows on the task's row instead of the lane.
- [057966d](https://github.com/devlanes-run/devlanes/commit/057966d225932708635cc616c5e38afd80dce095) Added the daemon's own CPU and memory to the TUI: a row pinned under the monitor's table (`M`) with its graphs, and a `usage` line on the daemon page (`D`).
- [057966d](https://github.com/devlanes-run/devlanes/commit/057966d225932708635cc616c5e38afd80dce095) Changed the memory graph on the TUI monitor (`M`) to scale to the host's memory, draw the machine's used memory as a line and color only the seconds that were under memory pressure.
- [b3a2ee0](https://github.com/devlanes-run/devlanes/commit/b3a2ee03f66aa8c7515008f37031468fbc92c2ae) Added `devlanes infra logs <container> [-f]` and Docker logs in the TUI pane when an infra container is selected, read from Docker and followed across container restarts.

## 0.4.2 ... 0.4.3 — 2026-10-26

Version bump only, to follow other packages.

## 0.4.1 — 2026-10-26

### Patch changes

- [e7fccbd](https://github.com/devlanes-run/devlanes/commit/e7fccbd548210a7d6a802badcaad39c8c8d47043) Added mouse selection to the daemon log in the TUI: dragging over it copies the text on release.
- [e7fccbd](https://github.com/devlanes-run/devlanes/commit/e7fccbd548210a7d6a802badcaad39c8c8d47043) Fixed the TUI reporting `started` when a service it started could not run, for example a command missing from PATH; the service now shows `start failed` with the reason.
- [b8ce96e](https://github.com/devlanes-run/devlanes/commit/b8ce96e40a27becff2afdb4f4c934e7bb358375d) Changed the TUI's first-run hint row into a welcome popup with the main features, the first keys and a link to the docs, so the footer is always a single row of keys.

## 0.4.0 — 2026-10-25

### Minor changes

- [771b030](https://github.com/devlanes-run/devlanes/commit/771b030878fefcde77a4d3b35bd007c17c9b9b30) Removed the fnox integration: the `fnox` config key and `devlanes secrets unlock`.
  
  Configs with a `fnox:` key fail to load. Run the tool in the command instead, for example `fnox exec -- npm run dev`. `${{ env.X }}` now reads the client environment, then `.env`.

### Patch changes

- [771b030](https://github.com/devlanes-run/devlanes/commit/771b030878fefcde77a4d3b35bd007c17c9b9b30) Changed the TUI daemon log's copy mode to work like a unit pane: move the cursor with `h j k l`, mark with `v`, copy the text as shown with `y` or the whole entries it touches with `Y`.
- [771b030](https://github.com/devlanes-run/devlanes/commit/771b030878fefcde77a4d3b35bd007c17c9b9b30) Changed the TUI to show the lanes beside the project name when there is only one project, which removes the separate lane row.
- [771b030](https://github.com/devlanes-run/devlanes/commit/771b030878fefcde77a4d3b35bd007c17c9b9b30) Added colors to the level tags in the TUI daemon log.
- [771b030](https://github.com/devlanes-run/devlanes/commit/771b030878fefcde77a4d3b35bd007c17c9b9b30) Fixed the TUI monitor not showing the history recorded while the TUI was closed.
- [771b030](https://github.com/devlanes-run/devlanes/commit/771b030878fefcde77a4d3b35bd007c17c9b9b30) Changed TUI lane chips to show the lane's branch, with `@N` only when two lanes share a name. An extra lane on the same folder shows its own name.
- [771b030](https://github.com/devlanes-run/devlanes/commit/771b030878fefcde77a4d3b35bd007c17c9b9b30) Changed the mouse wheel in the TUI monitor to scroll the unit table without moving the selection.
- [771b030](https://github.com/devlanes-run/devlanes/commit/771b030878fefcde77a4d3b35bd007c17c9b9b30) Fixed the TUI daemon log scrolling into blank space when the log is short.
- [771b030](https://github.com/devlanes-run/devlanes/commit/771b030878fefcde77a4d3b35bd007c17c9b9b30) Changed the TUI to color project and lane names by state (green running, yellow starting or needing attention, red failed, dim idle) instead of showing state dots. The dots stay with `NO_COLOR` and the plain theme.
- [771b030](https://github.com/devlanes-run/devlanes/commit/771b030878fefcde77a4d3b35bd007c17c9b9b30) Added a per-core CPU view to the TUI monitor. `m` puts memory in the large graph box and CPU in a small box with a square per core, and `c` switches back.
- [771b030](https://github.com/devlanes-run/devlanes/commit/771b030878fefcde77a4d3b35bd007c17c9b9b30) Added the `infra.hosts` URLs of a container to `devlanes status` and the TUI container pane.
- [771b030](https://github.com/devlanes-run/devlanes/commit/771b030878fefcde77a4d3b35bd007c17c9b9b30) Added `t` and `i` in the TUI lane tree to jump to the tasks and infra sections.
- [771b030](https://github.com/devlanes-run/devlanes/commit/771b030878fefcde77a4d3b35bd007c17c9b9b30) Added WSL support: devlanes detects WSL and adapts to it.
  
  `devlanes url open` and `o` in the TUI open URLs in the Windows browser. A new `windows` target for `tls.trust` adds the CA to the Windows user store. Starting in a worktree under `/mnt/<drive>` warns, `doctor` gets a `wsl` group, and `daemon install` without systemd fails with the `wsl.conf` fix. See `docs/guides/wsl.md`.

