---
title: Limits
description: What devlanes does not do, each with the issue that tracks it.
kind: reference
---

What devlanes does not do, with the issue that tracks each limit. An empty Issue cell means no issue tracks it.

## Projects and services

| Limit | Issue |
|---|---|
| A project name belongs to one repository; another repository cannot use it. | |
| A variable cannot be unset. | |
| A service has no `env_file`; `.env` values reach it only through `${{ env.NAME }}`. | [#186](https://github.com/devlanes-run/devlanes/issues/186) |
| The user config has no values or secrets shared by every project. | [#137](https://github.com/devlanes-run/devlanes/issues/137) |
| A service has no built-in debug port. | [#139](https://github.com/devlanes-run/devlanes/issues/139) |
| The services of a lane start at the same time; a start cannot bring them up one after another. | [#197](https://github.com/devlanes-run/devlanes/issues/197) |
| Resources outside Docker, such as a hosted database branch, cannot be created per lane. | [#59](https://github.com/devlanes-run/devlanes/issues/59) |
| `devlanes run` passes no extra arguments to a task's command. | |
| `devlanes wait` exits with 1 for a command that failed, not with the command's own exit code. | |
| The daemon has no public API for other programs. | [#29](https://github.com/devlanes-run/devlanes/issues/29) |

## Hostnames, HTTPS and the proxy

| Limit | Issue |
|---|---|
| A lane's bare domain, such as `myapp1.localhost`, gets no page when no service routes it. | [#100](https://github.com/devlanes-run/devlanes/issues/100) |
| gRPC over HTTP/2 does not go through a hostname. | |
| No public DNS name points at a lane. | |
| The CA is not installed in iOS simulators or Android emulators. | |
| Cookies, storage and saved passwords cannot be shared between lanes. | [#190](https://github.com/devlanes-run/devlanes/issues/190) |

## Browser extension

| Limit | Issue |
|---|---|
| The extension runs in Chromium-based browsers, not in Firefox. | [browser#1](https://github.com/devlanes-run/browser/issues/1) |
| `devlanes setup` registers only the browsers [Install devlanes](../install.md) lists. Another Chromium browser, such as Opera, is registered by hand, as [Use the browser extension](../how-to/use-the-browser-extension.md#if-setup-doesnt-register-your-browser) shows. | |
| A browser installed as a Snap or Flatpak can't start devlanes, so the extension can't reach it. | [browser#2](https://github.com/devlanes-run/browser/issues/2) |
| The extension only knows hostnames ending in `.localhost`, not a `hostnames.tld` such as `.test`. | [browser#5](https://github.com/devlanes-run/browser/issues/5) |
| Installs run with `uvx` or `pipx run` can't register the browser extension's host. Install with `uv tool install devlanes` or `pipx install devlanes`. | |
| The browser starts devlanes with its own environment, so a `DEVLANES_HOME` set only in a shell doesn't reach it and the extension uses the default home. | |
| With many lanes and hostnames, the popup can stop updating and keep showing the last view. | |
| The login fill saves a login only when the browser fires a `submit` event, so a form sent with `form.submit()` or plain `fetch` isn't saved. | |
| A sign-in split across two pages is saved only when the password page keeps the username in a hidden field marked `autocomplete="username"` or `"email"`. | |
| A sign-in the site refuses is still saved, so a wrong password replaces the right one until the next sign-in that works. | |

## Remote boxes

| Limit | Issue |
|---|---|
| Only TCP ports are mirrored, not UDP. | |
| Connections run over SSH or a command; no HTTP or WebSocket transport exists. | [#46](https://github.com/devlanes-run/devlanes/issues/46) |
| A mirrored port keeps the box's number; when the number is taken on your machine, the port is not mirrored. | [#46](https://github.com/devlanes-run/devlanes/issues/46) |
| On Windows, each connection to a box signs in to SSH again. | [#46](https://github.com/devlanes-run/devlanes/issues/46) |
| Boxes made from one image run the same lane, so your machine mirrors one of them at a time. | [#98](https://github.com/devlanes-run/devlanes/issues/98) |
| A box's unit logs are read on the box. | [#142](https://github.com/devlanes-run/devlanes/issues/142) |

## GUI apps

| Limit | Issue |
|---|---|
| macOS machines run no GUI host. There a `gui: true` service opens its windows on that machine's desktop, and no other machine can see them. | [#30](https://github.com/devlanes-run/devlanes/issues/30) |
| On a Windows GUI host, a menu or dropdown that reaches past its window's edge is cut at that edge. | [#261](https://github.com/devlanes-run/devlanes/issues/261) |
| On a Windows GUI host, a shortcut on a character that the machine's layout types only with Shift or AltGr goes by its place on the keyboard, so it can reach the app as another shortcut. | |
| On a Windows GUI host, `devlanes gui type` reports success even when another window came to the front and the rest of the text was dropped. | |
| On a Windows GUI host, only windows of the service's own processes are shown; a window another program opens for it, such as an emulator started by a separate launcher, is not. | [#273](https://github.com/devlanes-run/devlanes/issues/273) |
| A Windows GUI host needs a user signed in at the machine. Viewers cannot use an app that runs as administrator. | [#30](https://github.com/devlanes-run/devlanes/issues/30) |
| A Windows GUI host shows a minimized window, or one entirely off the screen, with its last picture; a viewer's click restores a minimized window. A window on another virtual desktop is not shown until it is on the current one. | |
| On a Windows GUI host, a window wider than 4096 or taller than 2304 pixels, title bar included, is sent uncompressed instead of as H.264, which is slow over a network. A machine whose graphics card encodes H.264 sends windows up to 4096 pixels a side as H.264, as long as they have no more pixels than 4096x2304. | |
| On Linux, H.264 video comes from OpenH264: sending windows needs version 2.2 to 2.7 and showing them needs 2.6 or 2.7. Ubuntu 22.04, Debian 12 and Ubuntu 24.04 can send but show a box's windows uncompressed; Debian 13 and Ubuntu 26.04 do both; Arch and Fedora do both while their OpenH264 is 2.6 or 2.7. OpenH264 2.8 or later is not used at all. | |
| H.264 keeps colour at half resolution, so fine coloured detail one pixel wide, where two colours meet, stays blurred at any quality. Brightness sharpens once the picture is still. | |
| The viewer does not scale windows: one pixel of the app is one pixel of your screen, so an app looks small on a high-resolution screen. A viewer window is at most 8192 pixels a side. | |
| A Linux GUI service's display is 1920x1080, so a maximized or fullscreen app gets that size whatever the size of your screen. | |
| A key that types a character reaches the app as text, so an app sees a held key as the character repeated, not as a key held down. No input method is used: text being composed, as for Chinese or Japanese, does not show in the app until it is committed. With a shortcut modifier held, a dead key composes nothing and reaches the app as its key. | |
| The Linux GUI host has a US keyboard layout. Text you type follows your own layout. A shortcut goes by what its key types, so Ctrl+Z on an AZERTY or German keyboard and Ctrl+V on Dvorak reach the app as Ctrl+Z and Ctrl+V; digit keys, and keys whose character a US keyboard types only with Shift or lacks, go by their position. A character the US layout lacks reaches the app as text with an unusual key code, so an app that reads key codes instead of text, such as some games, may not see it correctly. | |
| X11 apps need Xwayland on the GUI host's machine, and do not run under WSLg. An X11 window gets your system's frame unless the app draws its own; Wayland apps draw their own. | |
| Text with many characters outside the US layout is typed slowly into an X11 app; a Wayland app gets it at once. An X11 app reads the clipboard a moment after the viewer sets it. | |
| A GUI service uses the D-Bus session of the user on its machine when one exists. An app that allows one copy may hand its start over to a copy already running on that machine's desktop and exit, and file dialogs that go through the desktop portal may open on that desktop. | |
| On a Linux desktop that runs Wayland, the viewer cannot place an app's menus and popups, so they open where the desktop puts them. | |
| Sound, tray icons and notifications stay on the machine that runs the app, and files cannot be dragged into a window. | [#30](https://github.com/devlanes-run/devlanes/issues/30) |
