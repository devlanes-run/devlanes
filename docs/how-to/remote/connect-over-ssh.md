---
title: Connect to a box over SSH
description: Reach a box over SSH, pair your machine with a short pairing code and keep everything devlanes mirrors inside one SSH connection.
kind: how-to
---

Connect over SSH when you already reach the box that way, when no direct path forms between the two machines, or when the box sits behind a jump host. Everything devlanes mirrors is then sent inside one SSH connection.

::example{slug="remote-ssh-box"}

Prepare the box first, as [Prepare a box](prepare-a-box.md) describes. Opening the box's lanes and disconnecting work as in [Connect to a box](connect.md).

## Reach the box over SSH

Your daemon runs the system `ssh`. Give the box an entry in your SSH config, and keep its key in an SSH agent so reconnects need no prompt. For a box behind a jump host, add `ProxyJump` to the entry.

```ssh-config title="~/.ssh/config"
Host my-vps
  HostName 203.0.113.10
  User you
```

## Pair and connect

The box serves only machines it has paired with. Get a short pairing code on the box:

```console title="on the box"
$ devlanes daemon pair --short
```

Connect with it under the name your SSH config gives the box:

```console title="on your machine"
$ devlanes remote connect my-vps --code K7QM-3XWD --background
```

Your machine keeps a token, so you need the code once.

## Reconnect

Your daemon reconnects after sleep, a network change or a restart. When a reconnect needs you, such as for a passphrase, run the connect in a terminal. When the box asks for a new pairing, get a new code and connect with it as above.

```console title="on your machine"
$ devlanes remote connect my-vps
```

## Revoke a machine

Revoke the machine on the box as in [Connect to a box](connect.md#turn-a-machine-away). Remove its SSH key from the box as well; [Security](../../concepts/security.md#pairing-decides-which-machines-see-a-box) explains why.

## If the box should serve without pairing

Set [`remote.require_pairing`](/docs/reference/config/user/remote/#remote-require_pairing) to false in the box's user config. Each machine that SSH lets in then connects without a code. [Security](../../concepts/security.md) covers what that gives up.

## Related

- [Connect to a box](connect.md)
- [Connect over Tailscale](tailscale.md)
- [Connect through Cloudflare](cloudflare.md)
- [Connect to a box through a command](connect-by-command.md)
- [Work with several boxes](several-boxes.md)
