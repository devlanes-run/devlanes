---
title: Run a desktop app and open its windows
description: Run an app that opens windows as a service on a Linux machine or box, and see and use its windows on your machine.
kind: how-to
---

Use this when a lane runs an app with windows, such as an Electron, Tauri or native desktop app, and you want to see it from your machine while it runs on a Linux machine or box. [GUI apps](../../concepts/gui-apps.md) explains what devlanes does with the windows.

## Mark the service

Add `gui: true` to the service that opens the windows:

```yaml devlanes
services:
  desktop:
    run_script:
      file: apps/desktop/package.json
      name: dev
    gui: true
```

A box needs a few system packages first, which [Prepare a box for GUI apps](../remote/prepare-a-box-for-gui-apps.md) lists.

## Start the lane

```console
$ devlanes start
```

On a Linux machine with a desktop, the app's windows open on it once the app shows them. For a box, start the lane on the box and connect your machine to it as [Connect to a box](../remote/connect.md) shows: the windows open on your machine.

## Open the windows again

A window you closed stays closed. Open the service's windows, or bring them to the front:

```console
$ devlanes gui open desktop
```

In the TUI, select the service and press `w`. For a box's service, name its lane, as in `devlanes gui open myapp@1:desktop`.

## Check the app from an agent

An agent sees the windows through screenshots and drives them with the other `devlanes gui` commands, or the MCP tools of the same names:

```console
$ devlanes gui ls
$ devlanes gui screenshot desktop
```

## If the windows do not open by themselves

The daemon opens windows only on a desktop it knows. On Linux it learns it from the terminal that started it, so a daemon started over SSH, or as a login service, may know none. Run `devlanes gui open desktop` from a terminal on your desktop, and run `devlanes doctor` when that fails too.

## If the app runs on macOS or Windows

The service runs as without `gui: true`, with its windows on that machine's desktop, and other machines cannot see them. [Limits](../../reference/limits.md#gui-apps) has the details.

## Related

- [GUI apps](../../concepts/gui-apps.md)
- [Prepare a box for GUI apps](../remote/prepare-a-box-for-gui-apps.md)
- [`devlanes gui`](../../reference/cli/gui.md)
- [MCP tools](../../reference/mcp-tools.md)
