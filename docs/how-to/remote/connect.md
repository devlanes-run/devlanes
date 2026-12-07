---
title: Connect to a box
description: Pair your machine with a box once, connect to it peer to peer and open its lanes in your own browser.
kind: how-to
---

Connecting to a box puts its lanes on your machine, under the hostnames and ports the box gave them. The two machines connect peer to peer, encrypted end to end. The box needs no SSH account for you and no port forwarded on its router.

Prepare the box first, as [Prepare a box](prepare-a-box.md) describes.

## Pair and connect

On the box, print a pairing code:

```console title="on the box"
$ devlanes daemon pair
```

On your machine, connect with the whole pairing code and a name for the box:

```console title="on your machine"
$ devlanes remote connect dlp1... --name my-vps
```

The command stays in the terminal until you end it, and the connection carries on after that. `--background` returns once connected.

The pairing code works once, within 10 minutes, for whoever presents it first. You or your coding agent can carry it from the box to your machine. [Security](../../concepts/security.md#the-first-machine-to-present-the-secret-is-paired) says what it reveals.

## Reconnect by name

Without `--name`, your machine keeps the box under the box's host name and prints it. Your daemon reconnects after sleep, a network change or a restart. To connect again yourself, use the name:

```console title="on your machine"
$ devlanes remote connect my-vps
```

## Open the box's lanes

Check the connection and list the box's URLs:

```console title="on your machine"
$ devlanes remote ls
$ devlanes url ls
```

A lane on your machine with the same hostnames keeps them, even when it is stopped. `devlanes remote ls` then says the box's lane is not mirrored. Give the hostnames to the box's lane, and take them back with `--local`:

```console title="on your machine"
$ devlanes remote use my-vps myapp@0
$ devlanes remote use --local myapp@0
```

## Disconnect or forget a box

`devlanes remote disconnect` keeps the pairing, except for a throwaway box. `--forget` deletes it on your machine, so the next connect needs a new pairing code. The box keeps its side until you revoke your machine there. Folders synced from the box stay in the devlanes home, unless it is a throwaway box.

```console title="on your machine"
$ devlanes remote disconnect my-vps
$ devlanes remote disconnect my-vps --forget
```

## Pair a throwaway box

Use `--ephemeral` for a box you create and delete often, such as a cloud workstation or a preview machine. You set it on the box. The connect command does not change.

```console title="on the box"
$ devlanes daemon pair --ephemeral
```

With `--output plain` it prints only the pairing code, so a script that reaches the box over SSH pairs in one line:

```console title="on your machine"
$ devlanes remote connect "$(ssh my-vps '~/.devlanes/bin/devlanes daemon pair --ephemeral --output plain')" --background
```

Your machine forgets a throwaway box at once when you disconnect it. It also forgets the box when the box has not answered for [`remote.forget_throwaway_after`](/docs/reference/config/user/remote/#remote-forget_throwaway_after), an hour by default. If your daemon was off when the box went away, that happens about 10 minutes after the daemon starts again. A throwaway box that revoked your machine stays listed as revoked until you disconnect it.

Forgetting a throwaway box deletes the folders synced from it on this machine. Copy out what you need first.

[Connect to a cloud sandbox](cloud-sandbox.md) pairs a coding agent's cloud sandbox this way.

## Turn a machine away

On the box, list the paired machines and revoke one. That machine shows the box as revoked and drops its lanes, ports and hostnames. It needs a new pairing code to connect again.

```console title="on the box"
$ devlanes daemon clients
$ devlanes daemon revoke laptop
```

To turn every machine away, set [`remote.allow_connections`](/docs/reference/config/user/remote/#remote-allow_connections) to false in the box's user config.

## If the connection does not form

The connect fails with `no direct connection to the box formed`. Run [`devlanes doctor --p2p`](../../reference/cli/doctor.md) on each machine. It contacts the relays and reports what that machine's network allows for direct connections.

```console
$ devlanes doctor --p2p
```

If a network blocks direct connections, or the connect keeps failing, connect [over SSH](connect-over-ssh.md) or [over Tailscale](tailscale.md). [Troubleshooting](../../troubleshooting.md#remote-boxes) lists the other messages.

## If both machines are on one network

Set [`remote.relays`](/docs/reference/config/user/remote/#remote-relays) to an empty list on both machines, then restart both daemons. They reach each other without a relay.

```yaml devlanes-user
remote:
  relays: []
```

```console title="on each machine"
$ devlanes daemon restart
```

Your machine then finds the box only at the addresses in its pairing code. Pair again when the box's IP address changes, or when another program took the box's port. The box's log (`devlanes daemon logs`) says when that happens. On a Windows box, allow devlanes through the firewall.

## Related

- [Prepare a box](prepare-a-box.md)
- [Connect to a box over SSH](connect-over-ssh.md)
- [Connect to a box through a command](connect-by-command.md)
- [Remote mirroring](../../concepts/remote-mirroring.md)
- [Remote connection states](../../reference/remote-states.md)
- [Security](../../concepts/security.md)
