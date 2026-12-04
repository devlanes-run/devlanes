---
cargo/devlanes: minor
cargo/devlanes-daemon: minor
cargo/devlanes-cli: minor
cargo/devlanes-config: minor
cargo/devlanes-core: minor
cargo/devlanes-proto: minor
cargo/devlanes-transport: minor
cargo/devlanes-transport-iroh: minor
cargo/devlanes-state: minor
cargo/devlanes-mcp: minor
cargo/devlanes-tui: minor
---

Added `devlanes remote connect <pairing-code>`, which pairs with a box and connects to it peer to peer, without SSH.

Run `devlanes daemon pair` on the box, then `devlanes remote connect <pairing-code>` here. The box needs `devlanes daemon install` to stay reachable. [Connect to a box](https://devlanes.run/docs/how-to/remote/connect/) has the steps.

`devlanes daemon pair` now prints a pairing code in every output mode. For a box reached over SSH or through a command, `devlanes daemon pair --short` prints the short pairing code that `--code` takes. A script that read the code from `devlanes daemon pair --output plain` needs `--short` added.

`devlanes daemon pair --ephemeral` pairs a throwaway box. Your machine forgets it when you disconnect it, or after `remote.forget_throwaway_after` without an answer (1 hour by default). Forgetting it deletes the folders synced from it.

A `remote.boxes` name longer than 63 characters now fails the config. An older devlanes cannot open the state database once this release has run.

<!-- highlight
title: Connect to a box without SSH
body: On the box, run `devlanes daemon pair` or press p in the Boxes view. Here, run `devlanes remote connect <pairing-code>`, or press n in the Boxes view and paste the code. The two machines connect peer to peer, with no SSH account on the box.
-->
