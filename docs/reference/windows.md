---
title: Windows
description: What you need to know or do differently when you run devlanes on Windows.
kind: reference
---

devlanes runs natively on Windows 11 24H2 or later. [Install devlanes](../install.md) covers installing, and [Run devlanes in WSL](../how-to/wsl.md) the Linux build inside WSL.

| Subject | On Windows |
|---|---|
| Git for Windows | Required. Its `sh.exe` runs `run:` strings and `ready.cmd` checks, so `run:` strings stay POSIX shell on every OS. Install it before the daemon starts, or run `devlanes daemon restart` afterwards. A `run:` list needs no shell. |
| Terminals | Some terminals end every process they started when they close, the daemon included. `devlanes doctor` warns about such a terminal. Start the daemon from another one, or run `devlanes daemon install` so it starts at each logon. |
| Elevated terminals | A daemon started from an elevated terminal runs every unit as administrator. `devlanes doctor` warns, and `devlanes daemon restart` from a normal terminal fixes it. |
| Stop signals | `SIGTERM` and `SIGINT` send Ctrl-C. `SIGHUP`, `SIGQUIT`, `SIGUSR1` and `SIGUSR2` send Ctrl-Break. `SIGKILL` ends the unit's processes at once. |
| Units in a terminal | A unit with `pty: true`, the default, ends when the daemon ends. |
| Variable names | Not case-sensitive: Path and PATH are one variable. A process gets each name spelled as the setting that gives its value, so Gradle's `ORG_GRADLE_PROJECT_` properties keep their case. |
| `HOME` | PowerShell and cmd do not set it. A [`services.<name>.sync`](/docs/reference/config/project/services/) entry without `to`, or with a `to` under `~/`, then fails; give `to` a full path, or start the lane from Git Bash. |
| Folders in use | Windows cannot delete a folder a program holds open. Stop the lane before you remove or move its worktree. `devlanes lane clean` leaves a data folder still in use, and `devlanes lane gc` deletes it later. |
| Reserved ports | Hyper-V, WSL and Docker reserve port ranges. New lanes skip them, and `devlanes doctor` warns when a lane's ports fall into one later. |
| `curl.exe` | Needs `--ssl-revoke-best-effort` for lane hostnames, since the devlanes CA publishes no revocation list. |
| Antivirus | An antivirus or application control may block `devlanes.exe`. When the daemon fails to start with a message that says so, mark it as trusted there. |
| Completions | `devlanes completions powershell` prints PowerShell completions. |

## GUI apps share the desktop

A service with `gui: true` opens its windows on your own desktop, and viewers on other machines see them through its GUI host ([GUI apps](../concepts/gui-apps.md)).

| Subject | On Windows |
|---|---|
| Desktop session | The daemon has to run in the desktop session of the user signed in at the machine, not as a service and not from an SSH session, and not as administrator; an administrator account with UAC turned off counts as administrator. Otherwise a GUI service runs without its GUI host: its windows open on the machine's desktop, other machines cannot see them, and `devlanes status` and `devlanes doctor` say why. `devlanes daemon install` starts the daemon at sign-in, in that session. |
| Pointer and keyboard | A viewer's clicks and keys go through the machine's one pointer and keyboard. Before a viewer's click, key or text, the app's window comes to the front and takes the focus from the window you are using; a full-screen app you had in front can leave full screen. A click also moves the real pointer. When Windows keeps another window in front, the input is dropped. A drag stops at the window's edge. |
| Keys you hold | Keys the person at the machine holds do not change what a viewer types: text arrives as the viewer typed it, and a viewer's shortcut gets only the viewer's modifiers. If you switch to another window while a long text is typed, the rest is dropped. |
| Keyboard layout | The app gets keys in the layout of the machine. A shortcut on a letter or punctuation key arrives as the same character, so Ctrl+Z is Ctrl+Z whatever the two layouts are; digit keys go by their place on the keyboard, and so do some other shortcuts ([Limits](limits.md#gui-apps)). |
| Clipboard | The clipboard is the machine's. Text a viewer copies replaces what the person at the machine copied. Text the app copies goes to viewers; what the person copies in other programs does not, and neither does text a program marks private, as password managers do. Text a script copies with `clip.exe` while the app is in front goes to viewers too. |
