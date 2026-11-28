---
title: devlanes doctor
description: Check the daemon, Docker, proxy, CA, hosts file and output mode, each with a fix; never starts the daemon.
kind: reference
---

<!-- Generated from the clap definitions in crates/cli by crates/cli/tests/it/reference_docs.rs. Edit the help text in crates/cli, then run DEVLANES_BLESS=1 cargo nextest run -p devlanes-cli -E 'test(cli_reference_is_current)'. -->

```text
devlanes doctor [OPTIONS]
```

- `--p2p`: Also check whether this network allows direct peer-to-peer connections to boxes paired by ticket. This starts the daemon's peer-to-peer networking if it is off (creating its key on first use), which contacts the relays in remote.relays and asks the router for a port mapping when remote.port_mapping is on, and waits up to 10 seconds. Without it, doctor shows only what an earlier check found and contacts nothing.

Every command also takes the [global options](README.md#global-options).
