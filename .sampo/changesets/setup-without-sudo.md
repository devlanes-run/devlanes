---
cargo/devlanes: patch
cargo/devlanes-cli: patch
cargo/devlanes-client: patch
cargo/devlanes-trust-linux: patch
cargo/devlanes-tui: patch
---

Fixed `devlanes setup` and the TUI's setup prompt aborting without sudo: steps that need root are skipped with what to run instead.

A failed `sudo -v` no longer stops the steps that need no root, the TUI and `devlanes start` stop offering steps setup cannot run, and `devlanes doctor` shows the system store as a warning with the commands to run as root.
