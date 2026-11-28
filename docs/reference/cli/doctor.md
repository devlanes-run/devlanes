---
title: devlanes doctor
description: Check the daemon, Docker, proxy, CA, hosts file, peer-to-peer connections and output mode, each with a fix; never starts the daemon.
kind: reference
---

<!-- Generated from the clap definitions in crates/cli by crates/cli/tests/it/reference_docs.rs. Edit the help text in crates/cli, then run DEVLANES_BLESS=1 cargo nextest run -p devlanes-cli -E 'test(cli_reference_is_current)'. -->

```text
devlanes doctor [OPTIONS]
```

- `--p2p`: Also check whether this network allows direct connections to boxes paired by ticket. This contacts the relays in remote.relays and, with remote.port_mapping on, the router, creates this machine's peer-to-peer key the first time, and takes up to 10 seconds. On a machine already using peer-to-peer connections, it shows the latest check, which runs again by itself about every half minute and in full every 5 minutes. Without --p2p, doctor contacts nothing.

Every command also takes the [global options](README.md#global-options).
