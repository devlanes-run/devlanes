---
cargo/devlanes: patch
cargo/devlanes-cli: patch
cargo/devlanes-daemon: patch
cargo/devlanes-transport: patch
cargo/devlanes-tunnel: patch
cargo/devlanes-proto: patch
cargo/devlanes-mcp: patch
---

Added `devlanes logs --box BOX project@lane:unit`, which reads or follows a box service's or task's log from your machine.

The box shares the logs of its services and tasks with the machines it serves; hidden services keep theirs. Both machines need this release.

<!-- highlight
title: Read a box's logs from your machine
body: Run `devlanes logs --box my-vps myapp@1:api -f` to follow a service or task of a connected box without opening a shell on it.
-->
