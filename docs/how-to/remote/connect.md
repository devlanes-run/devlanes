---
title: Connect to a box
description: Pair your machine with a box once, connect to it directly and open its lanes in your own browser.
kind: how-to
---

Connecting to a box puts its lanes on your machine, under the hostnames and ports the box gave them. The two machines connect directly, peer to peer, encrypted end to end. The box needs no SSH account for you and no port forwarded on its router.

On some networks no direct path forms. Connect [over SSH](connect-over-ssh.md) or [over Tailscale](tailscale.md) there.

Prepare the box first, as [Prepare a box](prepare-a-box.md) describes.

## Pair and connect

On the box, print a ticket:

```console title="on the box"
$ devlanes daemon pair
```

If it prints only a code, run it again a few seconds later.

On your machine, connect with the whole ticket and a name for the box:

```console title="on your machine"
$ devlanes remote connect dlp1... --name my-vps
```

The command stays in the terminal until you end it, and the connection carries on after that. `--background` returns once connected.

The ticket works once, within 10 minutes. You or your coding agent can carry it from the box to your machine. Do not post it where someone else could use it first. [Security](../../concepts/security.md#the-first-machine-to-present-the-secret-is-paired) says what it reveals.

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

A lane on your machine with the same hostnames keeps them, even when it is stopped. `devlanes remote ls` then lists the box's lane as skipped. Give the hostnames to the box's lane, and take them back with `--local`:

```console title="on your machine"
$ devlanes remote use my-vps myapp@0
$ devlanes remote use --local myapp@0
```

## Disconnect or forget a box

`devlanes remote disconnect` keeps the pairing. `--forget` deletes it, so the next connect needs a new ticket. Folders synced from the box stay in the devlanes home.

```console title="on your machine"
$ devlanes remote disconnect my-vps
$ devlanes remote disconnect my-vps --forget
```

## Pair a throwaway box

Use `--ephemeral` for a box you create and delete often, such as a cloud workstation or a preview machine. You set it on the box. The connect command does not change.

```console title="on the box"
$ devlanes daemon pair --ephemeral
```

With `--output plain` it prints only the ticket, so a script that reaches the box over SSH pairs in one line:

```console title="on your machine"
$ devlanes remote connect "$(ssh my-vps '~/.devlanes/bin/devlanes daemon pair --ephemeral --output plain')" --background
```

Your machine forgets a throwaway box when you disconnect it, or when the box has not answered for [`remote.forget_throwaway_after`](/docs/reference/config/user/remote/#remote-forget_throwaway_after), an hour by default. If your daemon was off when the box went away, that happens about 10 minutes after the daemon starts again. Forgetting deletes the folders synced from the box, so copy out what you need before you delete the environment. Any other box stays, with its folders, until you forget it.

The box keeps its pairing with your machine until `devlanes daemon revoke` there.

## Turn a machine away

On the box, list the paired machines and revoke one. It needs a new ticket to connect again.

```console title="on the box"
$ devlanes daemon clients
$ devlanes daemon revoke laptop
```

To turn every machine away, set [`remote.allow_connections`](/docs/reference/config/user/remote/#remote-allow_connections) to false in the box's user config.

## If the connection does not form

The connect fails with `no direct connection to the box formed`. Connect [over SSH](connect-over-ssh.md) or [over Tailscale](tailscale.md) instead. [Troubleshooting](../../troubleshooting.md#remote-boxes) lists the other messages.

## If both machines are on one network

Set [`remote.relays`](/docs/reference/config/user/remote/#remote-relays) to an empty list on both machines, then restart both daemons. They reach each other without a relay.

```yaml devlanes-user
remote:
  relays: []
```

```console title="on each machine"
$ devlanes daemon restart
```

Your machine then finds the box only at the addresses in its ticket. Pair again when the box's IP address changes, or when another program took the box's port. The box's log (`devlanes daemon logs`) says when that happens. On a Windows box, allow devlanes through the firewall.

## Related

- [Prepare a box](prepare-a-box.md)
- [Connect to a box over SSH](connect-over-ssh.md)
- [Connect to a box through a command](connect-by-command.md)
- [Remote mirroring](../../concepts/remote-mirroring.md)
- [Remote connection states](../../reference/remote-states.md)
- [Security](../../concepts/security.md)
