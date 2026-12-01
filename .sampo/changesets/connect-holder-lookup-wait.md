---
cargo/devlanes: patch
cargo/devlanes-daemon: patch
cargo/devlanes-cli: patch
---

Fixed `remote connect` and other commands that name a port's holder sometimes hanging on macOS.

`doctor`, `debug why` and `debug errors` say when they could not find out in time which process holds a port.
