---
title: Run a desktop app and open its windows
description: Run an app that opens windows as a service on a Linux or Windows machine or box, and see and use its windows on your machine.
kind: how-to
---

Use this when a lane runs an app that opens windows, and you want to see it from your machine while it runs on a Linux or Windows machine or box. [GUI apps](../../concepts/gui-apps.md) explains what devlanes does with the windows.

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

On a Linux machine with a desktop, the app's windows open on it once the app shows them. On a Windows machine the app opens its windows on your desktop as it would without devlanes. For a box, start the lane on the box and connect your machine to it as [Connect to a box](../remote/connect.md) shows: the windows open on your machine.

## Open the windows again

A window you closed stays closed. Open the service's windows, or bring them to the front:

```console
$ devlanes gui open desktop
```

For a box's service, name its lane, as in `devlanes gui open myapp@1:desktop`. In the TUI, select the service and press `w`. When the app has no window open at that moment, the command says so, and the app's next window opens on your machine.

## Check the app from an agent

An agent sees the windows through screenshots and drives them with the other `devlanes gui` commands, or the MCP tools of the same names:

```console
$ devlanes gui ls
$ devlanes gui screenshot desktop
```

For a box's service, name its lane, as in `devlanes gui screenshot myapp@1:desktop`.

## If the windows do not open by themselves

For a service on your own Linux machine, `devlanes status` says why on the service: the daemon has no display, or the viewer closed at once. Run `devlanes gui open desktop` from a terminal on your desktop; once that viewer runs, the note goes away.

For a box's service, open the windows from a terminal on your desktop, naming the box's lane; the command shows the error when it cannot:

```console
$ devlanes gui open myapp@1:desktop
```

When `devlanes gui open` fails too, run `devlanes doctor` on your machine.

For a Windows box, `devlanes status` on the box says when the service runs without its GUI host, because the daemon runs as administrator or was started over SSH; `devlanes doctor` on the box says what to do.

## If the app runs on macOS

devlanes has no GUI host on macOS, so the service runs with its windows on that machine's desktop, as [GUI apps](../../concepts/gui-apps.md) explains.

## Related

- [GUI apps](../../concepts/gui-apps.md)
- [Prepare a box for GUI apps](../remote/prepare-a-box-for-gui-apps.md)
- [`devlanes gui`](../../reference/cli/gui.md)
- [MCP tools](../../reference/mcp-tools.md)
