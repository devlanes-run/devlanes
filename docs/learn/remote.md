---
title: Lanes on another machine
description: The main branch of myapp runs on a box, and the browser on your machine opens it under the same hostnames.
kind: learn
---

The main branch of myapp moves onto a box: a machine that runs lanes of its own, which your machine mirrors under the same hostnames and port numbers. Here the box is my-vps, a server with more room than your laptop.

## The box runs myapp

my-vps runs devlanes as a login service. It has Docker and a clone of myapp on the main branch. [Prepare a box](../how-to/remote/prepare-a-box.md) has the steps.

```console title="on the box"
$ devlanes start --no-ui
```

Lane 0 of myapp starts on the box, with its own Postgres container, at `myapp.localhost` and `api.myapp.localhost`.

## You pair your machine once

```console title="on the box"
$ devlanes daemon pair
```

The box serves only machines it has paired with. It prints a pairing code, which pairs one machine within 10 minutes.

```console title="~/dev/myapp"
$ devlanes remote connect dlp1... --name my-vps --background
```

Your daemon pairs with the box under the name my-vps and connects to it peer to peer, encrypted end to end. It reconnects on its own after sleep or a restart. Later connects take the name alone.

## You choose the box's lane

```console title="~/dev/myapp"
$ devlanes remote use my-vps myapp@0
```

From then on, the hostnames of myapp's lane 0 lead to my-vps. A lane on your own machine with the same hostnames keeps them until you choose the box's lane this way.

## The browser opens the box's lane

You open `https://myapp.localhost` in the browser on your machine. Your daemon answers it with a certificate from the devlanes CA, a certificate authority devlanes creates on your machine, and sends the request over the connection to the web app on the box. The box's ports are mirrored on your machine under the same numbers, so a tool on your machine reaches them on `127.0.0.1` as well.

```mermaid
flowchart LR
  accTitle: The browser on your machine reaches the web service on the box through the two daemons
  subgraph you["Your machine"]
    browser["Browser<br/>https://myapp.localhost"]
    daemon["devlanes daemon"]
  end
  subgraph box["my-vps, the box"]
    boxdaemon["devlanes daemon"]
    web["myapp lane 0: web"]
  end
  browser --> daemon
  daemon -- "one peer-to-peer connection" --> boxdaemon
  boxdaemon --> web
```

You start and stop the box's lane in a shell on the box, and work with it from your machine as if it ran here.

## On your own project

- [Prepare a box](../how-to/remote/prepare-a-box.md)
- [Connect to a box](../how-to/remote/connect.md)
- [Connect to a box over SSH](../how-to/remote/connect-over-ssh.md)
- [Connect to a box through a command](../how-to/remote/connect-by-command.md)
- [Work with several boxes](../how-to/remote/several-boxes.md)
- [Remote mirroring](../concepts/remote-mirroring.md)
