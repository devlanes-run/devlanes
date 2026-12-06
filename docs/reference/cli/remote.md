---
title: devlanes remote
description: Connect to boxes and mirror their lanes here.
kind: reference
---

<!-- Generated from the clap definitions in crates/cli by crates/cli/tests/it/reference_docs.rs. Edit the help text in crates/cli, then run DEVLANES_BLESS=1 cargo nextest run -p devlanes-cli -E 'test(cli_reference_is_current)'. -->

```text
devlanes remote [OPTIONS] <COMMAND>
```

## devlanes remote connect

Connect to a box and mirror its lanes, ports and hostnames here.

With a pairing code from `devlanes daemon pair` on the box, this machine pairs with the box and connects to it peer to peer, encrypted end to end, without SSH. It keeps the box under a name and prints it. Later, `devlanes remote connect NAME` connects again. A box reached over SSH or through a remote.boxes command is named by its SSH destination or remote.boxes name. It pairs once with --code and a short pairing code from `devlanes daemon pair --short` on the box.

```text
devlanes remote connect [OPTIONS] <BOX>
```

- `<BOX>`: A pairing code from devlanes daemon pair on the box, the name of a box this machine paired with or one from remote.boxes in the user config, or an SSH destination.
- `--background`: Return once connected instead of staying attached for prompts.
- `--code <CODE>`: Short pairing code from devlanes daemon pair --short on the box, for a box reached over SSH or through a command from remote.boxes.
- `--name <NAME>`: Name to keep the box under when the argument is a pairing code [default: the box's own host name].

## devlanes remote disconnect

Disconnect from a box and remove its mirrored ports and hostnames.

A throwaway box, paired from devlanes daemon pair --ephemeral, is forgotten when you disconnect it. The folders synced from it are deleted. This also holds when no box is named and every box is disconnected.

```text
devlanes remote disconnect [OPTIONS] [BOX]
```

- `[BOX]`: Box to disconnect [default: every box].
- `--forget`: Also delete this machine's pairing with a box it reaches peer to peer, so connecting it again needs a new pairing code. The box keeps accepting this machine until devlanes daemon revoke there. Folders synced from a box that is not throwaway stay on disk.

## devlanes remote ls

List known boxes and their connection state.

Prints a table with one line per box. Problems that need you follow the table, each with the command that fixes it. With a box name, it prints that box's mirrored ports, URLs and synced folders.

```text
devlanes remote ls [OPTIONS] [BOX]
```

- `[BOX]`: Box to show in detail [default: every box, one line each].

## devlanes remote sync

List the synced folders of running lanes.

```text
devlanes remote sync [OPTIONS]
```

## devlanes remote use

Choose which box serves a lane that clashes with others.

Lanes clash when their hostnames overlap. The same lane on two boxes always clashes, as on forks of one box image. This machine mirrors one of them. A lane running here comes first, then the chosen box lane, then a stopped lane here, then the box connected first. The latest choice wins and deletes the choices it clashes with. A choice stays until another one replaces it, `devlanes remote disconnect` forgets the box, or a lane here that clashes with it starts. A box that is not connected can be chosen too.

--local gives the hostnames back to this machine's lane.

```text
devlanes remote use <BOX> <LANE>
devlanes remote use --local <LANE>
```

- `<BOX>`: Box whose lane serves the hostnames.
- `<LANE>`: Lane reference, such as acme@0.
- `--local <LANE>`: Give the lane's hostnames back to this machine.

```text
Examples:
  devlanes remote use fork-b acme@0
  devlanes remote use --local acme@0
```

Every command also takes the [global options](README.md#global-options).
