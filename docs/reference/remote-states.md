---
title: Remote connection states
description: The states and warnings devlanes remote ls shows for a box, what to do about each, and the path of each connection.
kind: reference
---

`devlanes remote ls` lists each box this machine knows, with the state of its connection, what it mirrors and any warnings. [Remote mirroring](../concepts/remote-mirroring.md) explains the connection.

## States

| State | Meaning | What to do |
|---|---|---|
| `connecting` | Your machine is reaching the box. | Wait. |
| `connected` | The box's lanes are mirrored here. | Nothing. |
| `reconnecting` | The connection dropped, after sleep or a network change, and devlanes tries again on its own. The box's ports and hostnames stay in place meanwhile. | Wait, or run `devlanes remote connect BOX` to try again now. `error` says why it dropped. |
| `needs_auth` | Reconnecting needs you: SSH asks for a password, a passphrase or a host key. | Run `devlanes remote connect BOX` in a terminal. |
| `needs_pairing` | The box no longer accepts this machine, or no short pairing code was given. | Run `devlanes daemon pair --short` on the box, then `devlanes remote connect BOX --code CODE` here. |
| `failed` | Trying again cannot help, for example the two machines run releases too far apart to talk, or the box turns connections away. A single attempt made by hand in the TUI also ends here when it fails. `error` says why. | Fix the cause, then run `devlanes remote connect BOX`. |
| `failed`, box paired peer to peer | The box revoked this machine, or it stayed unreachable for 24 hours, and devlanes stopped trying. A throwaway box, paired from `devlanes daemon pair --ephemeral`, gets the time in `remote.forget_throwaway_after`, an hour by default. It is then forgotten, and the folders synced from it are deleted. | After a revoke, or for a forgotten box, run `devlanes daemon pair` on the box and `devlanes remote connect <pairing-code>` here. Otherwise run `devlanes remote connect BOX` once the box is back. |
| `disconnected` | The box is known but not connected, as after `devlanes remote disconnect`. | Run `devlanes remote connect BOX` to connect again. |

A pairing code or a short pairing code from `devlanes daemon pair` works once and expires after 10 minutes. [Connect to a box](../how-to/remote/connect.md) and [Connect to a box over SSH](../how-to/remote/connect-over-ssh.md) have the steps.

A box with no direct path to this machine stays `reconnecting` with that reason in `error`. devlanes does not keep a connection going through a relay.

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

On the box, `devlanes daemon clients --json` gives the same `path` for each connection of a machine paired peer to peer. Each connection's `address`, also shown by `devlanes daemon clients`, is the IP of a direct path.

## Warnings

| Warning | What to do |
|---|---|
| `the box runs devlanes VERSION and this machine VERSION. Install the same release on both.` | Update the machine that is behind ([Update and uninstall](../how-to/update.md)). |
| ``the box stops your processes at logout. Run `sudo loginctl enable-linger "$USER"` there.`` | Run that command on the box. |
| ``the box daemon stops when this SSH session ends. Run `devlanes daemon install` on the box`` | Run that command on the box. |
| `port PORT is not mirrored because ...` | Something on this machine already uses the port, as the message names. Stop it, or keep the service on the box ([Choose what a box shares](../how-to/remote/what-a-box-shares.md)). |
| `this machine cannot use the box's HTTPS port PORT (...). Open its hostnames on port PORT.` | Open the box's hostnames on the port the message names. |
| `box BOX's ports.range ... overlaps box OTHER ...` | Give each box its own [`ports.range`](/docs/reference/config/user/ports/). |

A lane listed under `skipped_lanes` is not mirrored because another lane serves the same hostnames; its note gives the command that switches to it ([Work with several boxes](../how-to/remote/several-boxes.md)).
