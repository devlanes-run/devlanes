---
title: GUI apps
description: On Linux and Windows, devlanes shows the windows of a service with gui true on any machine, and agents can drive them.
kind: concept
---

A desktop app, an emulator or another program that opens windows can run as a service like any other. With `gui: true` on the service, devlanes also takes care of its windows: on a Linux or Windows machine you see and use them from that machine or from another one.

## Each GUI service gets a display of its own

On a Linux machine, devlanes starts a GUI host next to each replica of a service with `gui: true`. The GUI host is a small display server with no screen: the app opens its windows there, wherever it runs, and the GUI host serves them on a port of the lane named `devlanes_gui`. Nothing appears on the machine's own desktop, and it works on a box with no desktop at all.

```mermaid
flowchart LR
  accTitle: On the box the app draws into the GUI host, whose port is mirrored to your machine, where the viewer shows its windows
  subgraph box["A Linux box"]
    app["The app"] --> host["GUI host, on the devlanes_gui port"]
  end
  subgraph you["Your machine"]
    mirror["Mirrored port"] --> viewer["Viewer: one window per app window"]
  end
  host -- "the box's connection" --> mirror
```

The viewer is the program that shows those windows. It opens one window on your desktop for each window of the app, shows what the app draws and sends your mouse, keyboard and clipboard text back. The windows look as the app draws them on its host, title bar included. The viewer runs on Linux, macOS and Windows.

## On Windows the windows stay on the desktop

On a Windows machine the GUI host has no display of its own. The app opens its windows on the desktop of the user signed in at the machine, and the GUI host shows those windows to viewers one by one, title bar included. The daemon has to run in that desktop session, as `devlanes daemon install` starts it, and not as administrator. Viewers share the machine's pointer, keyboard and clipboard with the person at it: a click from a viewer moves the real pointer and brings the app's window to the front, as [Windows](../reference/windows.md#gui-apps-share-the-desktop) describes.

On macOS, devlanes has no GUI host. A service with `gui: true` runs there as any service does, with its windows on that machine's desktop, and they cannot be seen from another machine. A project can set the key for everyone, and the service keeps working for teammates on macOS.

## An app's windows open by themselves

When a GUI service runs and its windows are not already on your desktop, devlanes opens them for you. That is the case for the GUI services of the box lanes your machine mirrors, other people's lanes on a shared box included, and for the GUI services of your own Linux machine. On your own Windows machine the windows are already on your desktop, so no viewer opens. A window you close stays closed until you open it again:

```console
$ devlanes gui open desktop
```

The same command brings open windows to the front, and `w` in the TUI does it for the selected service. Set [`gui.auto_open`](/docs/reference/config/user/gui/#gui-auto_open) to false to open windows only this way; the change applies after `devlanes daemon restart`.

## Agents drive the windows without opening them

A coding agent can test the app without a screen. The `devlanes gui` commands, and the MCP tools of the same names, list a service's windows, take screenshots and send clicks, text, keys, scrolling and resizes. They work on a box's GUI service from your machine as well.

```console
$ devlanes gui screenshot desktop
$ devlanes gui click desktop 120 48
$ devlanes gui type desktop 'hello world'
```

`devlanes gui open` is for you: run by an agent, it fails and asks for a person, because its windows would take your desktop's focus and clipboard.

## Everyone shares one pointer and keyboard

Several viewers, and the agent commands, can watch the same windows at once. The app has one pointer and one keyboard, as on a real screen. Whoever holds a button or is typing has the input, and what the others send meanwhile is dropped.

A window shows its last picture with a line of text while it cannot take input: during a resize, while the app reopens it, while the connection to the box is down, and while the lane is frozen. A click in a frozen lane's window, or an agent's input, thaws the lane, as [Throttling and freezing](freezing.md) describes. Minimizing a viewer window leaves the app's window as it is.

The viewer lives as long as the service runs. When the app closes its last window, the viewer stays and shows the app's next window, and a restart of the service brings the new windows up in the same viewer. Viewers also stay open across `devlanes daemon restart` and updates, and reconnect once the service is back; `devlanes daemon stop` shows them closed.

## The pictures are sent as H.264 video

The GUI host sends each window as H.264 video when both ends have it, and as uncompressed pictures otherwise, which is slow over a network. macOS and Windows have H.264 built in; on Linux it comes from OpenH264, which you install, and [Limits](../reference/limits.md#gui-apps) says which Linux releases have a version devlanes uses.

## Related

- [Run a desktop app and open its windows](../how-to/services/desktop-apps.md)
- [Prepare a box for GUI apps](../how-to/remote/prepare-a-box-for-gui-apps.md)
- [Security](security.md#a-gui-port-is-open-like-a-debugger-port)
- [Limits](../reference/limits.md#gui-apps)
