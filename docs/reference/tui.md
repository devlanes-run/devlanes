---
title: The TUI
description: The views of the devlanes terminal UI and the keys each one takes.
kind: reference
---

`devlanes` or `devlanes ui` opens the TUI on a terminal, and a start on a terminal runs inside it unless you pass `--no-ui`. Closing it leaves the lanes running. `?` lists the keys on screen.

In every list, `j` and `k` or the arrow keys move, `g` and `G` jump to the top and bottom, and `PgUp` and `PgDn` scroll.

On Windows, keys that arrive almost at once are taken as a paste. Pasted text goes only into a text field, such as the Code row of the form `n` opens in the Boxes view. A question, such as the one `d` asks, takes no answer during its first third of a second, and none from a key that comes within a third of a second of the key before.

## Everywhere

| Key | Action |
|---|---|
| `?` | Show the keys |
| `Tab`, `Shift+Tab` | Next or previous project |
| `1` to `9`, `0` | Pick a lane by its place in the bar |
| `M` | Monitor |
| `D` | Daemon view |
| `B` | Boxes view |
| `Esc` | Go back; on the project view, open the menu |
| `U` | Update, when the top bar offers a new release |
| `q`, `Ctrl+C` | Quit; asks whether to stop the running lanes, as [`tui.on_quit`](/docs/reference/config/user/tui/) sets |

## Project view

The list of a lane's units, and the terminal of the selected unit beside it.

| Key | Action |
|---|---|
| `Enter` | Type into the selected unit; `Esc` or `Ctrl+]` stops typing |
| `s` | Start the selected unit, or the lane on the lane row |
| `S` | Start every service of the lane |
| `x` | Stop the selected unit, or the lane |
| `r` | Restart the selected unit; on the lane row, reload or restart the lane |
| `p` | Start the lane with chosen profiles |
| `C` | Clean the lane, after asking |
| `o` | Open the unit's URL in the browser |
| `e` | Show the errors in full |
| `n`, `N` | Next or previous problem |
| `[`, `]` | Previous or next lane |
| `/` | Filter the units by name or `+tag` |
| `z` | Zoom the terminal pane |
| `c` | Select text in the pane; `v` marks, `y` copies |
| `m` | Use a box's lane in place of the one in use here. The popup in [Use the browser extension](../how-to/use-the-browser-extension.md#switch-which-box-serves-a-lane) does the same. |

## Monitor

CPU and memory of every unit.

| Key | Action |
|---|---|
| `<`, `>` | Sort by another column |
| `i` | Reverse the sort |
| `/` | Filter |
| `Enter` | Open the unit in the project view |
| `s`, `x`, `r` | Start, stop or restart the selected unit |

## Daemon view

The daemon's checks and its log.

| Key | Action |
|---|---|
| `R` | Restart the daemon, after asking |
| `S` | Stop the daemon, after asking |
| `X` | Clean the lanes whose worktree is gone, after asking |
| `F` | Pause or follow the log |
| `/` | Filter the log |
| `w` | Change the lowest log level shown |
| `Tab` | Move between the checks and the log |

## Boxes view

The boxes this machine connects to, and the machines connected to this one.

Each box has a row with its state and the path its connection takes, such as `direct · local network · 3 ms`. The path reads `relay · finding a direct path` while devlanes looks for a direct path again after a network change. A box reached over SSH or through a command shows its ping instead. The detail under the table shows the selected box's address. Under this machine, each machine connected peer to peer shows its path the same way. With no box, the machines connected to this one take the view, with the selected one's detail under them. [Remote connection states](remote-states.md) explains each state.

| Key | Action |
|---|---|
| `n` | Connect to a new box |
| `Enter` | Connect, sign in or pair the selected box |
| `d` | Disconnect the selected box. A throwaway box is also forgotten. |
| `f` | Forget the selected box paired peer to peer |
| `p` | Show a pairing code for another machine. In the dialog, `y` copies it, `s` adds a short pairing code and `c` copies that. |
| `x` | Revoke the selected machine |

The other machine takes the pairing code in its own Boxes view, after `n`, or in a shell as `devlanes remote connect <pairing-code>`. It reaches this machine only while this machine's daemon runs. Once it pairs, the dialog closes and the top bar names that machine. A machine that reaches this one over SSH or through a command needs the short pairing code instead. It runs `devlanes remote connect <box> --code <short-pairing-code>`, where `<box>` is this machine's SSH name there. `y` copies through the terminal. Some terminals block that copy. `devlanes daemon pair` in a shell prints a pairing code too.

After a pairing peer to peer, the dialog can end in a sponsor notice, as [Remote mirroring](../concepts/remote-mirroring.md#devlanes-runs-two-relays) says. In it, `s` opens the devlanes repository and `d` opens its sponsor page. `enter` on `close` closes the notice. `enter` on "don't show this again" also turns the notice off on this machine.

## Box lanes

A project whose lanes all run on boxes carries `⇄` after its name in the top bar, or `@` with ASCII glyphs. A box lane is read-only on your machine. Its pane says `read-only` beside the box's name. A key that would act on it names the command to run on the box.

A box service or task shows its state, ports and hostnames at the top of the pane, and its log under them. `PgUp`, `PgDn` and `c` scroll and select the log as on your machine. Scrolling up reads older lines from the box. A box running an older devlanes cannot send its logs, so the pane says so and names the command that reads them on the box.

## Options

The options page (`Esc`, then `o`) groups the user config in tabs: `general`, `network`, `remote`, `startup` and `storage`.
