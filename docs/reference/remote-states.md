---
title: Remote connection states
description: The states and warnings devlanes remote ls shows for a box, what to do about each, and the path of each connection.
kind: reference
---

`devlanes remote ls` prints one line per box this machine knows, with the state of its connection and what it mirrors. Problems follow the table, one line each. A problem with a fix names the command. `devlanes remote ls BOX` lists that box's ports, URLs and synced folders. [Remote mirroring](../concepts/remote-mirroring.md) explains the connection.

## States

The second column is the state as `--json` and agent output name it.

| State | In `--json` | Meaning | What to do |
|---|---|---|---|
| connecting | `connecting` | Your machine is reaching the box. | Wait. |
| connected | `connected` | The box's lanes are mirrored here. | Nothing. |
| reconnecting | `reconnecting` | The connection dropped, after sleep or a network change, and devlanes tries again on its own. The box's ports and hostnames stay in place meanwhile. | Wait, or run `devlanes remote connect BOX` to try again now. The line under the table says why it dropped. |
| needs sign-in | `needs_auth` | Reconnecting needs you: SSH asks for a password, a passphrase or a host key. | Run `devlanes remote connect BOX` in a terminal. |
| needs pairing, or revoked | `needs_pairing` | The box no longer accepts this machine, or no short pairing code was given. When the box revoked this machine, the state reads revoked and `--json` adds `"revoked": true`. | Run `devlanes daemon pair --short` on the box, then `devlanes remote connect BOX --code CODE` here. |
| failed | `failed` | Trying again cannot help, for example the two machines run releases too far apart to talk, or the box turns connections away. A single attempt made by hand in the TUI also ends here when it fails. The line under the table says why. | Fix the cause, then run `devlanes remote connect BOX`. |
| failed or revoked, box paired peer to peer | `failed` | The box revoked this machine, or it stayed unreachable for 24 hours, and devlanes stopped trying. After a revoke the state reads revoked and `--json` adds `"revoked": true`, also after a restart, until you pair again. A throwaway box, paired from `devlanes daemon pair --ephemeral`, that stays unreachable gets the time in `remote.forget_throwaway_after`, an hour by default. It is then forgotten, and the folders synced from it are deleted. A throwaway box that revoked this machine stays listed until you disconnect it, which forgets it. | After a revoke, or for a forgotten box, run `devlanes daemon pair` on the box and `devlanes remote connect <pairing-code>` here. Otherwise run `devlanes remote connect BOX` once the box is back. |
| disconnected | `disconnected` | The box is known but not connected, as after `devlanes remote disconnect`. | Run `devlanes remote connect BOX` to connect again. |

When a box that was connected is connecting again, reconnecting, needs sign-in, or needs pairing because no short pairing code was given, its ports stay bound on your machine. The `PORTS` column then counts them as kept. A box that no longer accepts this machine's pairing, as after `devlanes daemon revoke` or `devlanes daemon reset-state` there, keeps nothing: its lanes, ports and hostnames leave your machine until you pair again. The folders synced from it stay.

A pairing code or a short pairing code from `devlanes daemon pair` works once and expires after 10 minutes. [Connect to a box](../how-to/remote/connect.md) and [Connect to a box over SSH](../how-to/remote/connect-over-ssh.md) have the steps.

A box with no direct path to this machine stays reconnecting, and the line under the table gives that reason. devlanes does not keep a connection going through a relay.

## Path and latency

For a connected box, `devlanes remote ls --json` gives `ping_ms`, the connection's latest round trip in milliseconds.

A box paired peer to peer also gives `path`, the way its connection runs now:

| `path.kind` | Meaning |
|---|---|
| `direct` | Packets go straight between the two machines. `address` is the box's IP address and port, and `rtt_ms` the round trip on that path in milliseconds. |
| `relay` | Packets go through the relay in `relay`. This happens for a few seconds after a network change, until devlanes connects again on a direct path. |

`scope` says where a direct address is:

| `scope` | The box is |
|---|---|
| `same_machine` | on this machine |
| `local_network` | on your local network |
| `cgnat` | behind a carrier's NAT, or on a VPN such as Tailscale |
| `public` | on the public internet |

While a connection has no path, `path` is absent. `ping_ms` is null until the first round trip. Times are whole milliseconds rounded down, so `0` means under 1 ms.

On the box, `devlanes daemon clients --json` gives the same `path` for each connection of a machine paired peer to peer. Each connection's `address`, also shown by `devlanes daemon clients`, is the IP of a direct path. Each connection's `transport` is `p2p`, `ssh` or `command`.

## Warnings

| Warning | What to do |
|---|---|
| `the box runs devlanes VERSION and this machine VERSION. Install the same release on both.` | Update the machine that is behind ([Update and uninstall](../how-to/update.md)). |
| `the box stops your processes at logout. Run sudo loginctl enable-linger "$USER" there.` | Run that command on the box. |
| `the box daemon stops when this SSH session ends. Run devlanes daemon install on the box` | Run that command on the box. |
| `port PORT is not mirrored because ...`, `N ports are not mirrored because ...` | The line names the cause. `devlanes remote ls BOX` gives each port's cause. Free the port, or keep the service on the box ([Choose what a box shares](../how-to/remote/what-a-box-shares.md)). |
| `hostname HOSTNAME is not mirrored because ...` | The box serves a hostname that is not valid or does not end in a suffix this machine routes. On the box, give the service a hostname that ends in one of the suffixes `devlanes remote ls` lists. |
| `this machine cannot use the box's HTTPS port PORT (...). Open its hostnames on port PORT.` | Open the box's hostnames on the port the message names. |
| `box BOX's ports.range ... overlaps box OTHER ...` | Give each box its own [`ports.range`](/docs/reference/config/user/ports/). |
| `lane LANE is not mirrored because ...` | Another lane serves the same hostnames. The line ends with the command that switches to this one ([Work with several boxes](../how-to/remote/several-boxes.md)). |
