---
cargo/devlanes: patch
cargo/devlanes-cli: patch
cargo/devlanes-config: patch
cargo/devlanes-daemon: patch
cargo/devlanes-gui: patch
cargo/devlanes-gui-host-windows: patch
cargo/devlanes-mcp: patch
cargo/devlanes-tui: patch
cargo/devlanes-update: patch
---

Added `services.<name>.gui` to see and drive a Linux or Windows service's windows from any machine.

A box's windows open on your machine once it is connected, and `devlanes gui open` reopens them. On Windows the windows stay on the box's own desktop, where the person at it shares the pointer and keyboard with viewers. On macOS the service runs with its windows on that machine's desktop only. Everyone who works on a project with `gui: true` needs this release, because older releases refuse the key. [Run a desktop app and open its windows](https://devlanes.run/docs/how-to/services/desktop-apps/) has the steps.

```yaml
services:
  desktop:
    run: npm run dev
    gui: true
```

<!-- highlight
title: See and drive desktop apps on a box
body: Add `gui: true` to a service on a Linux or Windows box and its windows open on your machine. Agents use `devlanes gui screenshot`, `click` and `type` to try the app.
-->
