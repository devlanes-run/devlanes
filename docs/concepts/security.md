---
title: Security
description: The daemon answers only your own account, a lane separates ports and hostnames but not processes, the CA signs only local names, pairing decides which machines see a box's lanes, and a relay and n0's DNS see which machines connect peer to peer.
kind: concept
---

devlanes runs as your user. Its daemon answers processes of your account and no other, and each service and task runs with your permissions. Lanes keep ports, hostnames and data apart, but they do not keep code apart, and that shapes what you can trust devlanes with.

## Only your account reaches the daemon

The daemon listens on a socket, a named pipe on Windows, that only your account can open, and it turns away callers from other accounts. The daemon has no token or password: the account check is the whole of it.

```mermaid
flowchart TB
  accTitle: Any process running as you reaches the daemon and the CA key, a sandboxed process only if its sandbox lets it out, and the daemon reaches a box after the pairing check
  procs["Anything running as you"] --> daemon["devlanes daemon"]
  procs --> key["CA key"]
  sandbox["A process in a sandbox"] -. "only if the sandbox<br/>lets it out" .-> daemon
  daemon -- "pairing check" --> box["devlanes daemon on a box"]
```

Any process running as you can do what you can through the daemon: start and stop services, run commands in a lane, read logs and a lane's environment, your shell's secrets included. A dev server, or a dependency's install script, runs as you too and can do the same. A sandboxed process that is allowed to reach the daemon gets the daemon's rights, outside its sandbox; [Use devlanes from an agent sandbox](../how-to/agents/sandboxes.md) covers that case.

## A lane is not a sandbox

A lane has its own ports, hostnames, data folder and cookie site, so two lanes do not collide. Its processes still belong to the same user as every other lane's: a service in one lane can read another lane's files and connect to its ports. Code you do not trust belongs in a container or a separate account, not in a lane.

## The CA signs only local names

devlanes creates one CA for your user, with its key in `ca-key.pem` in the `ca` folder of the devlanes home, readable by your account only. Any process running as you can read that key and use it to make certificates your browsers trust. The CA is limited to local names, so a client that checks that limit refuses a certificate it signs for any name outside these:

- `localhost`
- `test`
- `internal`
- `home.arpa`
- the top-level domain in `hostnames.tld`, as set when the CA was created

In such a client, trusting the CA does not let it vouch for a real website. [Hostnames and HTTPS](hostnames-and-https.md) describes how the CA gets trusted.

## The first machine to present the secret is paired

A box is a machine whose lanes are mirrored to yours. Pairing decides which machines see its lanes. A box you connect to peer to peer needs no SSH, so pairing is the whole access check there. Each machine has its own key, kept in `p2p-key` in the devlanes home and readable by your account only. A pairing code from `devlanes daemon pair` holds the box's public key, a one-time secret, the box's relay and up to 8 of its IP addresses, local and public. The first machine that presents the secret within 10 minutes is paired. A used or expired pairing code pairs nobody. You or your coding agent can carry it from the box to your machine. Do not show it where someone else could use it first. Anyone who sees a pairing code, used or not, learns the box's IP addresses on its network and on the internet.

Pairing pins both keys. The box serves only the keys it paired with, and your machine accepts only the box's key from the pairing code, so nobody in between can pose as either. While a pairing code is valid, the box takes pairing requests from any machine that reaches it. Otherwise it turns away every key it did not pair with in the handshake, before any stream opens. Revoking a machine on the box deletes its keys and ends its connections. The machine connects again only with a new pairing code. Any process running as you on a paired machine can copy its key and connect as that machine.

## Peer-to-peer connections bring in a relay, n0's DNS and your router

Nothing is contacted for peer-to-peer connections until this machine makes a pairing code or connects with one. `devlanes daemon pair` makes a pairing code and starts the networking below. `devlanes daemon pair --short` makes only a short pairing code and contacts nothing. In the TUI, `p` in the Boxes view makes a pairing code, and `s` in its dialog makes a short one. The TUI never makes either on its own.

`devlanes doctor --p2p` also starts the networking below to check what this network allows. `devlanes mcp` asks you before an agent runs it. A plain `devlanes doctor` contacts nothing. After `devlanes doctor --p2p`, the networking runs for a few minutes.

The networking runs while this machine has a valid pairing code, a machine paired with it peer to peer, or a box it reaches peer to peer and is connected to or trying to reach. It stops within a few minutes of the last of those ending, and starts again by itself when one of them returns. On a box it stays up as long as any machine stays paired with it, until `devlanes daemon revoke` ends the last pairing. While it runs, the daemon keeps a connection to one relay, checks the network with every relay in `remote.relays`, by default `relay1.devlanes.run` and `relay2.devlanes.run`, and, with port mapping on, asks your router over UPnP, NAT-PMP or PCP to forward a port to this machine. A box that a machine is paired with peer to peer keeps the same UDP ports across restarts; any other machine gets new ones.

A box that listens for machines, because a pairing code is valid or a machine is paired with it, also publishes a signed record of its key and its relay to n0's DNS service, `dns.iroh.link`, and stops publishing when it stops listening. A machine that connects to a box peer to peer looks up the box's record there when it dials. It tries the addresses and the relay from the pairing code too. A box whose addresses or relay changed since the pairing is found only through the lookup, so reconnecting to it depends on n0's DNS service as well as on the relays. n0 makes the iroh library devlanes connects with, and sees the key, the relay, and the IP address each publish and each lookup comes from. devlanes sends no telemetry.

[`remote.relays`](/docs/reference/config/user/remote/#remote-relays) set to an empty list turns off the relay and n0's DNS, and [`remote.port_mapping`](/docs/reference/config/user/remote/#remote-port_mapping) set to false turns off the router request.

## A relay sees who connects

A relay sees which keys connect, from which IP address and port, when, and the sender, recipient and size of each packet it forwards. The packets are encrypted end to end, so it cannot read them. The two machines agree on their session keys with X25519MLKEM768, which combines X25519 with the post-quantum ML-KEM, so a recording of the session stays unreadable to a future quantum computer. Until a direct path forms, the relay passes the two machines' encrypted handshake between them. When a direct path breaks, devlanes closes the connection within about 3 seconds, and what the session sends in that time can cross the relay, still encrypted end to end. The [devlanes relay](https://github.com/devlanes-run/relay) repository says what a relay logs and how to host your own.

On Windows, the firewall may ask once whether devlanes may use the network. With a relay, connections usually form without that permission, because each machine sends first and the firewall lets the answers in. With `remote.relays` empty, allow devlanes on a Windows box, or the box does not answer.

## Pairing decides which machines see a box

A box reached over SSH or through a command lets in whoever SSH or the command lets in. Pairing decides which of those machines see its lanes. The first time your machine connects, you give it a short pairing code from the box. Your machine trades the code for a token it presents on each later connection. Revoking a machine on the box deletes its pairing and ends its connections.

Under ordinary SSH access, pairing is not a boundary. A machine that can open a shell on the box as you can hand itself a code, and so can an agent working there. Pairing protects the box's lanes only when a machine's SSH key on the box is restricted to running the devlanes tunnel.

The token is a bearer secret: any process running as you on the paired machine can copy it and connect as that machine. Revoking a machine leaves its SSH access as it was, so remove its key from the box as well. [Connect to a box over SSH](../how-to/remote/connect-over-ssh.md) has the steps.

## A box trusts what it serves

A box's services see your connections as coming from the box itself. A service there that trusts local connections without a password, such as an admin page or a database, trusts every machine the box serves.

Every machine the box serves can also read the logs of its services and tasks, so a secret a service prints reaches those machines. A hidden service's logs stay on the box, as [Choose what a box shares](../how-to/remote/what-a-box-shares.md) shows.

## The browser extension holds test passwords

The browser extension saves the usernames and passwords you sign in with on lanes. They are stored unencrypted in that browser. A page gets saved logins only when it is on an HTTPS lane route, and only those of that lane's project. Through devlanes, the extension can read your lanes, switch boxes and stop a lane on your machine before a switch. It never receives environments, secrets or logs. devlanes answers the devlanes extension installed from the Chrome Web Store, which has the id `konofbnhgejkgkonkleipkkpkphbfgee`. The extension's manifest carries the store's public key, so an unpacked build with that key gets the same id and the same access. Install the extension from the Chrome Web Store or build it from devlanes-run/browser.

A lane page still has some reach. In browsers that can't restrict the extension's storage to its own pages, such as Chrome 120, a compromised page process could read the saved logins. On any version, a compromised page process on a lane can get the saved password of a username it knows, for that lane's project only. Page code can't do either. A lane page can submit its own form with values it chooses, and the extension saves them. One such submit replaces the saved password of a username. Twenty push out every real login of the project. A page can also draw its own content over the login menu and line up a click on one of its options. That needs a real click, and any extension's frame on a page has the same exposure.

## The daemon looks for new releases

The daemon reads the latest version from the registry devlanes was installed from, and installs patch releases from there in the background. The request carries nothing that identifies your machine or your projects. [Update and uninstall](../how-to/update.md) says how to turn this off.

## Related

- [Use devlanes from an agent sandbox](../how-to/agents/sandboxes.md)
- [Trust the devlanes CA](../how-to/hostnames/trust-the-ca.md)
- [Connect to a box](../how-to/remote/connect.md)
- [Connect to a box over SSH](../how-to/remote/connect-over-ssh.md)
- [Remote mirroring](remote-mirroring.md)
- [Fill test logins on lanes](../how-to/fill-test-logins.md)
