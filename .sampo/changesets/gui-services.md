---
cargo/devlanes: minor
cargo/devlanes-cli: patch
cargo/devlanes-config: minor
cargo/devlanes-daemon: minor
cargo/devlanes-gui: patch
cargo/devlanes-mcp: minor
cargo/devlanes-tui: minor
---

Added `gui: true` for services that open windows, so you can see and drive them from another machine.

On a Linux machine the service runs on a display of its own, and `devlanes gui open` shows its windows on Linux, macOS or Windows; a box's windows open on your machine by themselves. On macOS and Windows a `gui: true` service runs as before.

```yaml
services:
  desktop:
    run: npm run dev
    gui: true
```

Port names starting with `devlanes_` are reserved now, so a project file that names one stops loading: rename that port. On Linux, building `devlanes-gui` with `cargo install` needs `libpixman-1-dev`, `libxkbcommon-dev` and `pkg-config`.

<!-- highlight
title: See and drive desktop apps on a box
body: Add `gui: true` to a service on a Linux box and its windows open on your machine. Agents use `devlanes gui screenshot`, `click` and `type` to try the app.
-->
