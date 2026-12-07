# devlanes-mcp

## 0.6.0 — 2026-12-07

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
- [e38987ec](https://github.com/devlanes-run/devlanes/commit/e38987ecc3b1f698c76ac71f873720a640d279e5) Added the connection's path and latency to `devlanes remote ls` and to `devlanes daemon clients --json`.

## 0.5.0 — 2026-11-23

Version bump only, to follow other packages.

## 0.4.2 — 2026-11-18

### Patch changes

- [9b790ee0](https://github.com/devlanes-run/devlanes/commit/9b790ee0e9a21752edce856738b88976a0210cea) Changed the `devlanes mcp` instructions to tell agents to stop what they started when their task is done.

## 0.3.1 ... 0.4.1 — 2026-11-18

Version bump only, to follow other packages.

## 0.3.0 — 2026-11-09

### Minor changes

- [174ed796](https://github.com/devlanes-run/devlanes/commit/174ed79624c5188c6c4a94924d050d9e31641234) Changed `devlanes env show` in agent output and the MCP `env_show` tool to hide secret-looking values.
  
  `devlanes mcp` no longer runs `env export`. In a shell, `env show --output plain` and `eval "$(devlanes env export)"` still print real values, and `exec` or `with` pass them to a command. A `--read-only` MCP server can no longer read secret values.

### Patch changes

- [5ed93a92](https://github.com/devlanes-run/devlanes/commit/5ed93a9209ff9afe7e2c283d346eb8e8bec49fc7) Fixed `devlanes mcp` reporting another lane's start as the progress of a start call.
  
  Calls of `with` and `lane new --start` now report the phases of the lane they start too.
- [4158a194](https://github.com/devlanes-run/devlanes/commit/4158a1943384987241920e909beed7bb111b584d) Fixed `devlanes lane new --start` and `daemon restart` through `devlanes mcp` starting lanes without the login shell's environment.
- [4158a194](https://github.com/devlanes-run/devlanes/commit/4158a1943384987241920e909beed7bb111b584d) Fixed `devlanes restart <unit>` through `devlanes mcp` keeping an `--env` value from an earlier command.

## 0.2.0 — 2026-11-07

### Patch changes

- [5db5cde](https://github.com/devlanes-run/devlanes/commit/5db5cdec69bc61915e31237b81abf0456a061bfc) Added `devlanes mcp`, an MCP server that lets AI agents run devlanes commands as tools.
  
  Register it with your agent, such as `claude mcp add devlanes -- devlanes mcp` for Claude Code. See [coding agents](https://github.com/devlanes-run/devlanes/blob/main/docs/guides/mcp.md) for Codex, OpenCode, Cursor, VS Code, Claude Desktop and Goose.
  
  <!-- highlight
  title: Use devlanes from your agent over MCP
  body: Run `claude mcp add devlanes -- devlanes mcp` (or see `devlanes mcp --help` for other agents) and the agent starts dev servers with `exec`, reads logs and stops what it started, asking you before it deletes lane data.
  -->
- [5c084ba](https://github.com/devlanes-run/devlanes/commit/5c084baa01ace68db168c7a85a8dc594b55b0dd3) Fixed `devlanes env show <unit>` failing on a lane that has not started yet.

