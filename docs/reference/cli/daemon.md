---
title: devlanes daemon
description: Run, stop and install the background daemon, and pair other machines with it.
kind: reference
---

<!-- Generated from the clap definitions in crates/cli by crates/cli/tests/it/reference_docs.rs. Edit the help text in crates/cli, then run DEVLANES_BLESS=1 cargo nextest run -p devlanes-cli -E 'test(cli_reference_is_current)'. -->

```text
devlanes daemon [OPTIONS] <COMMAND>
```

## devlanes daemon start

Start the daemon in the background unless it already runs, then show its status.

```text
devlanes daemon start [OPTIONS]
```

## devlanes daemon status

Show the daemon's version, pid, uptime and managed process count; never starts it.

```text
devlanes daemon status [OPTIONS]
```

## devlanes daemon stop

Stop the daemon and every process it manages.

```text
devlanes daemon stop [OPTIONS]
```

## devlanes daemon restart

Restart the daemon and start again, with this shell's environment, the services that ran; asks first when processes are running.

```text
devlanes daemon restart [OPTIONS]
```

## devlanes daemon logs

Print the daemon's own log file.

```text
devlanes daemon logs [OPTIONS]
```

- `-f, --follow`: Keep printing new lines.
- `--tail <N>`: Lines to show [default: 100].

## devlanes daemon install

Install a login service so the daemon starts at login and outside agent sandboxes.

```text
devlanes daemon install [OPTIONS]
```

## devlanes daemon uninstall

Remove the login service; a running daemon keeps running, except on macOS, where launchd stops the one it started.

```text
devlanes daemon uninstall [OPTIONS]
```

## devlanes daemon reset-state

Stop everything and empty the state database; lanes get new numbers and ports (needs --yes).

```text
devlanes daemon reset-state [OPTIONS]
```

## devlanes daemon pair

Print a one-time pairing code that pairs another machine with this one.

The other machine runs `devlanes remote connect <pairing-code>` to reach this one peer to peer, without SSH. The pairing code works once, within 10 minutes. Every output mode prints it.

While the pairing code is valid, this machine's daemon listens for the other machine. Afterwards it listens only for the machines it paired with, and only while it runs, so install it with `devlanes daemon install`.

A machine that reaches this one over SSH or through a command from remote.boxes needs the short pairing code from `--short` instead. It runs `devlanes remote connect <box> --code CODE`.

```text
devlanes daemon pair [OPTIONS]
```

- `--short`: Print the short pairing code, for a machine that reaches this one over SSH or through a command.
- `--ephemeral`: Make a pairing code for a throwaway box. The other machine forgets the box, with the folders synced from it, once it is unreachable for remote.forget_throwaway_after there (an hour by default), or at once on devlanes remote disconnect.

## devlanes daemon clients

List the machines paired or connected to this one.

```text
devlanes daemon clients [OPTIONS]
```

## devlanes daemon revoke

Disconnect a client and delete its pairing.

```text
devlanes daemon revoke [OPTIONS] <CLIENT>
```

- `<CLIENT>`: Client name, id, or a unique start of an id, as devlanes daemon clients shows them.

Every command also takes the [global options](README.md#global-options).
