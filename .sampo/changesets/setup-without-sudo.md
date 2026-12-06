---
cargo/devlanes: patch
cargo/devlanes-cli: patch
cargo/devlanes-trust-linux: patch
---

Fixed `devlanes setup` and the TUI's setup prompt aborting without sudo: steps that need root are skipped with what to run instead.

A failed `sudo -v` no longer stops the steps that need no root, and `devlanes doctor` shows the system store as a warning with the commands to run as root.
