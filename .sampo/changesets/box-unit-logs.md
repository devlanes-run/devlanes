---
cargo/devlanes: patch
cargo/devlanes-cli: patch
cargo/devlanes-daemon: patch
cargo/devlanes-transport: patch
cargo/devlanes-tunnel: patch
cargo/devlanes-proto: patch
cargo/devlanes-mcp: patch
cargo/devlanes-tui: patch
---

Added `devlanes logs --box BOX project@lane:unit` to read or follow a box service's or task's log here.

The TUI shows a box service's or task's log in its pane, under its details. A box shares the logs of its services and tasks with every machine it serves. Hidden services and containers keep theirs. Both machines need this release.

<!-- highlight
title: Read a box's logs from your machine
body: Select a box service or task in the TUI to see its log, or run `devlanes logs --box my-vps myapp@1:api -f`. Both machines need this release.
-->
