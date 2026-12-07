# devlanes-transport

## 0.7.0 — 2026-12-07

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

- [c1136828](https://github.com/devlanes-run/devlanes/commit/c1136828a87dc67d1e7b3daf13a0025d6d4407a1) Added `devlanes logs --box BOX project@lane:unit` to read or follow a box service's or task's log here.
  
  The TUI shows a box service's or task's log in its pane, under its details. A box shares the logs of its services and tasks with every machine it serves. Hidden services and containers keep theirs. Both machines need this release.
  
  <!-- highlight
  title: Read a box's logs from your machine
  body: Select a box service or task in the TUI to see its log, or run `devlanes logs --box my-vps myapp@1:api -f`. Both machines need this release.
  -->
- [c18620fe](https://github.com/devlanes-run/devlanes/commit/c18620febcc91690c3de08c088c0f0a2af069bad) Changed boxes that revoke this machine to drop their lanes, ports and hostnames here and say they revoked it.
- [a8c340f3](https://github.com/devlanes-run/devlanes/commit/a8c340f3e6c2a6c4b507858794e036a3cbd7970f) Fixed a revoked box showing as needing pairing again, and reopening its HTTPS port, after a wrong pairing code.
- [e38987ec](https://github.com/devlanes-run/devlanes/commit/e38987ecc3b1f698c76ac71f873720a640d279e5) Added the connection's path and latency to `devlanes remote ls` and to `devlanes daemon clients --json`.

## 0.6.0 — 2026-11-28

### Patch changes

- [e66f222c](https://github.com/devlanes-run/devlanes/commit/e66f222cbe02dffb5379d23348eb5e605aff5ed7) Changed a box that stays unreachable to be retried every 2 minutes instead of every 30 seconds.
  
  `devlanes remote connect BOX`, or Enter on the box in the TUI's Boxes view, tries again at once.
- [e66f222c](https://github.com/devlanes-run/devlanes/commit/e66f222cbe02dffb5379d23348eb5e605aff5ed7) Fixed `devlanes remote connect` sometimes retrying a box that refused its pairing code or devlanes version.

## 0.5.2 — 2026-11-23

Version bump only, to follow other packages.

## 0.5.1 — 2026-11-16

### Patch changes

- [3ea80b58](https://github.com/devlanes-run/devlanes/commit/3ea80b58cb9bbe020952302ae55c18051763991c) Added a `Server-Timing` header to proxied responses that splits each request's time between devlanes and the service, turned off with `proxy.server_timing: false`.

## 0.5.0 — 2026-11-09

### Patch changes

- [a5309033](https://github.com/devlanes-run/devlanes/commit/a5309033e8d296987a2dd797dc81c0be182ae5b0) Fixed the proxy on Windows taking 2 seconds per connection to services that listen only on `::1`, such as Vite on `localhost`.
  
  Readiness checks of such services, port checks of infra containers that are not listening yet and connections a Windows box makes to its own services no longer wait either.

## 0.4.0 — 2026-10-28

### Minor changes

- [9c1090e](https://github.com/devlanes-run/devlanes/commit/9c1090e6d6e5bc7557453415dc9732bcab1dfe84) Changed `devlanes remote connect` to reconnect boxes after a daemon restart until `devlanes remote disconnect`, and to wait for another `devlanes remote connect` instead of failing when a reconnect needs a password or new credentials.
  
  While a box waits, `devlanes remote ls` and `devlanes status --json` show `needs_auth` with the command to run, and its hostnames show a sign-in page (DL205). Boxes connected before this release are not reconnected on their own; run `devlanes remote connect <box>` once.
- [9c1090e](https://github.com/devlanes-run/devlanes/commit/9c1090e6d6e5bc7557453415dc9732bcab1dfe84) Changed the remote protocol to version 4, so `devlanes remote connect` works with boxes whose login shell or profile prints to stdout; the client and the box both need this release.
  
  To upgrade, install this release on the box yourself (devlanes no longer installs it there) and on this machine, then run `devlanes daemon restart` on both. Each daemon upgrades its state database on that first start, and earlier releases cannot open it afterwards. Then connect each box once with a pairing code: `devlanes daemon pair` on the box, `devlanes remote connect <box> --code <code>` here.
- [9c1090e](https://github.com/devlanes-run/devlanes/commit/9c1090e6d6e5bc7557453415dc9732bcab1dfe84) Changed `devlanes remote connect` so a box serves only machines it paired with, and added `devlanes daemon pair`, `devlanes daemon clients`, `devlanes daemon revoke`, `remote.require_pairing` and `remote.allow_connections`.
  
  A machine's first connection to a box needs a one-time code: run `devlanes daemon pair` on the box, then `devlanes remote connect <box> --code <code>` here, or enter the code when `devlanes remote connect <box>` asks. Later connections, including those after a daemon restart, need none. To let every machine that gets in over SSH connect without a code, as before, set `remote.require_pairing: false` in the box's user config. To turn every machine away, set `remote.allow_connections: false`. See "Pairing" in `docs/remote.md`.

### Patch changes

- [9c1090e](https://github.com/devlanes-run/devlanes/commit/9c1090e6d6e5bc7557453415dc9732bcab1dfe84) Added `remote.start_daemon` to the user config of a box: set to `false`, `devlanes remote connect` no longer starts the box's daemon, and the client reports the stopped daemon and retries until it runs.
- [9c1090e](https://github.com/devlanes-run/devlanes/commit/9c1090e6d6e5bc7557453415dc9732bcab1dfe84) Added `infra.external.<name>` for a server devlanes does not run: every lane lists it as a unit of kind `external`, the proxy routes its `hosts` to its loopback `address`, and machines connected with `devlanes remote connect` mirror it while a lane of the project runs.
  
  A server only you run goes in `devlanes.local.yaml`; see `docs/guides/infra.md#external-ports`:
  
  ```yaml
  infra:
    external:
      pgadmin:
        address: 127.0.0.1:5050
        hosts: "pgadmin.${{ lane.domain }}"
  ```
- [9c1090e](https://github.com/devlanes-run/devlanes/commit/9c1090e6d6e5bc7557453415dc9732bcab1dfe84) Changed `devlanes remote connect` file syncs to compress file contents and file lists, so synced folders copy faster over slow links.
- [9c1090e](https://github.com/devlanes-run/devlanes/commit/9c1090e6d6e5bc7557453415dc9732bcab1dfe84) Fixed `devlanes remote connect` mirroring more than it should: boxes no longer send the names of `hidden` units or sync a hidden service's `sync` folders, a port a local program holds on one loopback address (on Windows, also the wildcard address) is no longer mirrored, and a box can no longer claim `localhost`, `*.localhost` or names under a local wildcard.
- [9c1090e](https://github.com/devlanes-run/devlanes/commit/9c1090e6d6e5bc7557453415dc9732bcab1dfe84) Added the URLs connected clients open to `devlanes url print` on a box: in a terminal it prints `on <client>: <url>` for each machine connected with `devlanes remote connect`, or why the unit does not open there, and `--json` lists them under `clients`.
  
  `devlanes url ls` counts the hostnames each client reaches, and `devlanes status --json` lists each connected client with a stable `id`, its host `name` and what it mirrors (`clients[].mirror`).

