# devlanes-state

## 0.14.0 — 2026-12-07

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
- [99e7c094](https://github.com/devlanes-run/devlanes/commit/99e7c0941f499af47d0df22ecd0d2f888a3bc573) Fixed a box paired peer to peer that revoked this machine showing as unreachable after a restart or a reconnect.
  
  An older devlanes cannot open the state database afterwards.

## 0.12.0 ... 0.13.0 — 2026-11-23

Version bump only, to follow other packages.

## 0.11.0 — 2026-11-09

### Minor changes

- [4e8e5636](https://github.com/devlanes-run/devlanes/commit/4e8e56369ab3a49b4bbd993b7af345a10abcbcad) Changed `devlanes lane clean` so a lane that comes back starts empty, without the old `--env` or history.
  
  The primary and worktree lanes get a new data folder path, and `lane clean --dry-run` lists the run history. The daemon migrates its database on the next start and deletes the history of lanes cleaned before. `devlanes lane gc` deletes lane data folders a clean could not delete.
- [36cbe7b4](https://github.com/devlanes-run/devlanes/commit/36cbe7b497f773aac89902cb65a42ecfc8ec28fe) Changed `devlanes status` to report a running exec command, task or infra command as `running`, JSON included.
  
  Scripts and MCP consumers that matched `ready` for exec units or `starting` for running tasks should match `running`. A task stopped by its own `timeout:` now reads `failed` with reason `task_timeout` everywhere. `run` answers, `task` events and the last run in `run --list` use the same words as `status`: `exited`, `failed` or `stopped` (they said `done`, a stopped task `failed` in events and `interrupted` in the list).
- [2ec16a0a](https://github.com/devlanes-run/devlanes/commit/2ec16a0a221370a4d826dd9b32a835c15e46a6cf) Changed `devlanes debug errors` to never count a requested stop as a crash, and to count deaths by signal and task timeouts.
  
  The state database gains a column, so an older devlanes cannot open it. Runs recorded before the upgrade are not counted.

## 0.10.0 — 2026-11-07

Version bump only, to follow other packages.

## 0.9.0 — 2026-10-29

### Minor changes

- [31c5a3f](https://github.com/devlanes-run/devlanes/commit/31c5a3f75f97742e5b5f96d22567608c9929e1b3) Added `devlanes remote use` and the TUI's `m` key to choose which box serves a lane that several boxes run.
  
  A switch moves the lane's hostnames and ports to the other box at once and closes open connections to the old box. The same lane on two boxes is now mirrored from one of them, even when their hostnames differ. To work with both at once, run the lane under another lane number or project on one box. In the TUI, box lanes now join the lanes row of the local project with the same name, and lanes this machine does not mirror are grey. See [several boxes with the same project](https://github.com/devlanes-run/devlanes/blob/main/docs/guides/remote-multiple-boxes.md).

## 0.8.0 — 2026-10-28

### Minor changes

- [0befd1d](https://github.com/devlanes-run/devlanes/commit/0befd1d1c48705308b4dbd6c9759f8ee6d71d05c) Changed projects to be identified by their `project:` name, so one repository can hold several projects: a `devlanes.yaml` in a subdirectory, or another file such as `devlanes.prod.yaml` named once with the new `--file` flag and then with `-p`/`--project` (which also reads `DEVLANES_PROJECT`).
  
  Renaming `project:` now makes a new project; the old one's lanes stay until `devlanes lane gc --yes` cleans them. Another repository can no longer use a name already taken. In a project file below the worktree root, relative `cwd`, `run_script.file` and `sync` paths now start at that file's directory. `lanes.max` comes from the primary worktree's file, and a worktree whose file sets it, `lanes.primary` or shared infra differently gets a warning. Commands run inside a process devlanes started now default to that lane's project; pass `-p` to choose another. See [several projects in one repository](https://github.com/devlanes-run/devlanes/blob/main/docs/guides/services.md).

## 0.7.0 — 2026-10-28

### Minor changes

- [9c1090e](https://github.com/devlanes-run/devlanes/commit/9c1090e6d6e5bc7557453415dc9732bcab1dfe84) Changed `devlanes remote connect` to reconnect boxes after a daemon restart until `devlanes remote disconnect`, and to wait for another `devlanes remote connect` instead of failing when a reconnect needs a password or new credentials.
  
  While a box waits, `devlanes remote ls` and `devlanes status --json` show `needs_auth` with the command to run, and its hostnames show a sign-in page (DL205). Boxes connected before this release are not reconnected on their own; run `devlanes remote connect <box>` once.
- [9c1090e](https://github.com/devlanes-run/devlanes/commit/9c1090e6d6e5bc7557453415dc9732bcab1dfe84) Changed `devlanes remote connect` so a box serves only machines it paired with, and added `devlanes daemon pair`, `devlanes daemon clients`, `devlanes daemon revoke`, `remote.require_pairing` and `remote.allow_connections`.
  
  A machine's first connection to a box needs a one-time code: run `devlanes daemon pair` on the box, then `devlanes remote connect <box> --code <code>` here, or enter the code when `devlanes remote connect <box>` asks. Later connections, including those after a daemon restart, need none. To let every machine that gets in over SSH connect without a code, as before, set `remote.require_pairing: false` in the box's user config. To turn every machine away, set `remote.allow_connections: false`. See "Pairing" in `docs/remote.md`.

### Patch changes

- [9c1090e](https://github.com/devlanes-run/devlanes/commit/9c1090e6d6e5bc7557453415dc9732bcab1dfe84) Added `infra.external.<name>` for a server devlanes does not run: every lane lists it as a unit of kind `external`, the proxy routes its `hosts` to its loopback `address`, and machines connected with `devlanes remote connect` mirror it while a lane of the project runs.
  
  A server only you run goes in `devlanes.local.yaml`; see `docs/guides/infra.md#external-ports`:
  
  ```yaml
  infra:
    external:
      pgadmin:
        address: 127.0.0.1:5050
        hosts: "pgadmin.${{ lane.domain }}"
  ```

## 0.6.0 — 2026-10-26

Version bump only, to follow other packages.

## 0.5.0 — 2026-10-26

### Minor changes

- [edc8274](https://github.com/devlanes-run/devlanes/commit/edc8274b1423f7370cbaaae258f617037857edf3) Changed a plain `devlanes start` (and `s` on a lane in the TUI) to bring back the services the lane ran before, after a reboot, a daemon crash or `daemon stop`, including ones started by name.
  
  `devlanes stop` without units now also forgets the lane's profiles, so the next plain start uses the `default` profile. A plain start names the other lanes that ran so `devlanes lane resume` can bring them back, and `devlanes with` no longer changes what a lane brings back. Set `start.restore: false` in `~/.devlanes/config.yaml` to always start the `default` profile.

## 0.4.0 — 2026-10-25

Version bump only, to follow other packages.

