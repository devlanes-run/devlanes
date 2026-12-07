---
title: Remote mirroring
description: Your machine connects to a box and serves the box's lanes on the same hostnames and ports, over one session that carries traffic and no commands.
kind: concept
---

A box is a machine that runs devlanes for its own lanes, such as a server that has more room than your laptop. When your machine connects to it, the box's lanes appear on your machine under the hostnames and port numbers the box gave them, and folders the box builds can be copied to your machine as they change. You start and stop those lanes on the box itself; the connection carries what they serve, not what controls them.

## Two daemons share one session

Each machine runs its own daemon. The daemon on your machine owns the connection. It opens one session to the box: peer to peer, or over SSH or through a command for a box reached that way. Then it listens on the box's ports, adds the box's hostnames to its proxy and writes the folders the box syncs. The daemon on the box runs the box's lanes as it would with nobody connected.

```mermaid
flowchart TB
  accTitle: A browser and a tool on your machine reach a service on the box through a mirrored port and one connection
  browser["Browser"] --> proxy["Your proxy"]
  proxy --> port["Mirrored port<br/>on your machine"]
  tool["A tool such as psql"] --> port
  port -- "one session: peer to peer,<br/>SSH or a command" --> boxdaemon["devlanes on the box"]
  boxdaemon --> svc["The lane's service<br/>on the box"]
```

A peer-to-peer session is encrypted end to end and runs on the open-source iroh library. A relay helps the two machines find each other and open a path through their routers. devlanes does not keep a session going through the relay. [Connect to a box](../how-to/remote/connect.md) says what to do when no direct path forms.

The session belongs to your daemon and not to a terminal, so it outlives the terminal that opened it and reconnects on its own after the network drops. Run the same devlanes release on both machines; [Prepare a box](../how-to/remote/prepare-a-box.md) covers installing one.

## The session carries traffic, not control

The box tells your machine which lanes and services it runs, then carries the bytes of each connection you make to them and the files of each synced folder. A synced folder goes one way, from the box to your machine, so something the box builds, such as a browser extension you load unpacked, appears on your machine as it changes.

The box also shares the logs of its lanes' services and tasks, so `devlanes logs --box my-vps myapp@1:api` on your machine reads the box's `api` in lane 1. A hidden service keeps its logs on the box, and so does a container.

Environments and commands do not cross, and secrets reach your machine only when a box service prints them in its logs. Neither machine's CA crosses either. Your machine cannot start, stop or run anything on the box through the session; to change a lane, you work on the box, over SSH or in an editor's remote terminal. A box serves only machines you paired with it, and [Security](security.md) explains what pairing protects.

## A box keeps its hostnames and ports

The box's services got their URLs when they started, and those URLs end up in their config, in CORS lists and in cookies. Your machine passes them through unchanged: each port listens on your machine's loopback under the same number, and each hostname joins your proxy, which serves it with your CA. A browser on your machine trusts the box's hostnames once your machine trusts its own CA, and nothing in the box's code has to change.

Renaming the hostnames or moving the ports on your machine would break each URL the box already handed out, so a port your machine already uses stays yours: it is reported instead of mirrored, and a client that names that number reaches your own program instead of the box. The box's hostnames still work.

## One box serves a lane at a time

Two boxes made from one image run the same lane with the same hostnames and ports, and a port number on your machine can lead to only one of them, so one box serves the lane whole, and the other is skipped rather than renamed. A lane running on your machine wins over a box's lane with the same hostnames. `devlanes remote use` chooses which box serves a lane, and [Work with several boxes](../how-to/remote/several-boxes.md) covers switching.

## devlanes runs two relays

By default, [`remote.relays`](/docs/reference/config/user/remote/#remote-relays) lists the two relays devlanes runs: `relay1.devlanes.run` in Nuremberg, Germany, and `relay2.devlanes.run` in Helsinki, Finland. Both run n0's open-source iroh relay, unmodified. [Security](security.md#a-relay-sees-who-connects) says what a relay sees.

To run your own relay, follow the [devlanes relay](https://github.com/devlanes-run/relay) repository. List it in `remote.relays` on the box and on each machine that connects to it.

The two relays devlanes runs depend on donations. After a pairing peer to peer, a machine shows a notice that links to the devlanes sponsor page. It shows only while `remote.relays` keeps its default list. Set [`remote.sponsor_notice`](/docs/reference/config/user/remote/#remote-sponsor_notice) to `false` on a machine to turn the notice off there.

## Related

- [Lanes on another machine](../learn/remote.md)
- [Connect to a box](../how-to/remote/connect.md)
- [Connect to a box over SSH](../how-to/remote/connect-over-ssh.md)
- [Choose what a box shares](../how-to/remote/what-a-box-shares.md)
- [Work with several boxes](../how-to/remote/several-boxes.md)
