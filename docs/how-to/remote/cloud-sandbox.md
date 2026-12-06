---
title: Connect to a cloud sandbox
description: Open the dev servers a coding agent runs in a cloud sandbox on your own machine, under the same hostnames and ports.
kind: how-to
---

Use this when a coding agent works in a cloud sandbox, a machine a provider creates for it and deletes afterwards, and you want the dev servers it starts there to open in your browser. Your machine pairs with the sandbox as a throwaway box.

An agent host that sandboxes the agent's shell on your own machine is covered in [Use devlanes from an agent sandbox](../agents/sandboxes.md). A sandbox that is a container on your machine is a box you [connect to through a command](connect-by-command.md).

## Prepare the image

Install devlanes in the sandbox's image, give it its own ports and start the project there, as [Prepare a box](prepare-a-box.md) shows. The sandbox needs no login service: the daemon that a devlanes command starts there keeps running after the command returns.

Your machine opens only the services of the sandbox's lanes, so the agent has to run its dev server under devlanes. The devlanes skill tells it to.

## Pair and connect

Run this on your machine once the sandbox runs. The provider's command that runs a command in the sandbox takes the place of `ssh my-vps`:

```console title="on your machine"
$ devlanes remote connect "$(ssh my-vps '~/.devlanes/bin/devlanes daemon pair --ephemeral --output plain')" --background
```

The command prints the name it keeps the sandbox under. A script that creates sandboxes can run the same line before the agent starts.

When the agent runs only inside the sandbox, it runs `devlanes daemon pair --ephemeral` there and gives you the pairing code. Connect with it:

```console title="on your machine"
$ devlanes remote connect dlp1... --background
```

Your machine forgets the sandbox when you disconnect it or when it stays unreachable, as [Pair a throwaway box](connect.md#pair-a-throwaway-box) describes.

## If no direct connection forms

The connect fails with `no direct connection to the box formed`. Run `devlanes doctor --p2p` in the sandbox. Its network has to allow outbound UDP, and a network that allows only listed destinations has to list your machine's public IP address. When you cannot change that, connect [over SSH](connect-over-ssh.md) or [through a command](connect-by-command.md).

## If you start several sandboxes from one image

Give each its own ports and choose which one serves a lane, as [Work with several boxes](several-boxes.md) shows. Make the image before anyone runs `devlanes daemon pair`, `devlanes doctor --p2p` or `devlanes remote connect` in it. The first of these creates the machine's key, and your machine keeps copies that share a key as one box.

## Related

- [Connect to a box](connect.md)
- [Prepare a box](prepare-a-box.md)
- [Security](../../concepts/security.md)
