---
cargo/devlanes: patch
cargo/devlanes-cli: patch
cargo/devlanes-config: patch
cargo/devlanes-daemon: patch
cargo/devlanes-gui: patch
cargo/devlanes-mcp: patch
cargo/devlanes-tui: patch
---

Added `services.<name>.gui` to show a Linux service's windows on any machine and drive them with `devlanes gui`.

A box's windows open on your machine once it is connected, and `devlanes gui open` reopens them. On macOS and Windows the service runs with its windows on that machine's desktop. Everyone who works on a project with `gui: true` needs this release, because older releases refuse the key. [Run a desktop app and open its windows](https://devlanes.run/docs/how-to/services/desktop-apps/) has the steps.

```yaml
services:
  desktop:
    run: npm run dev
    gui: true
```

<!-- highlight
title: See and drive desktop apps on a box
body: Add `gui: true` to a service on a Linux box and its windows open on your machine. Agents use `devlanes gui screenshot`, `click` and `type` to try the app.
-->
