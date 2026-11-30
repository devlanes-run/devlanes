---
title: Troubleshooting
description: Common problems with devlanes, each with its cause and fix.
kind: reference
---

`devlanes debug why UNIT` explains a unit that is not running or not ready, and `devlanes doctor` checks the machine. Text in capitals, such as `UNIT`, stands for the name devlanes prints there.

## Services

| What you see | Cause | Fix |
|---|---|---|
| `UNIT couldn't start: PROGRAM: command not found on PATH` | The program is not on the `PATH` of the shell that started the lane | Start the lane from a shell that finds it ([Bring lanes back after a reboot](how-to/lanes/after-a-reboot.md#if-the-daemon-is-still-running)) |
| `UNIT wasn't ready in time` | The ready check never passed | [Wait until a service is ready](how-to/services/ready-checks.md) |
| `nothing accepts connections on port PORT` | The service listens on another port than the one devlanes gave it | [Give a service several ports and hostnames](how-to/services/ports-and-hostnames.md#if-the-program-insists-on-a-fixed-port) |
| A service crashed, and `status` still shows it `ready` | A watcher such as `node --watch` keeps the process alive | Read `devlanes logs` for the service and run `devlanes restart` on it ([When a service fails](learn/failures.md)) |
| `port PORT is taken by pid N` | Another program holds a port of the lane | Stop that program, then start again |
| `PATH has no value in LANE` | An expression such as `${{ env.API_KEY }}` has no value, often a missing `.env` | [Read .env values and pin tool versions](how-to/projects/env-files-and-tools.md) |
| `global_env.NAME has no value in LANE` on each service, under a profile with `infra: false` | The value reads a container the profile did not start | [Share settings and choose which services start](how-to/projects/templates-and-profiles.md#if-a-profile-should-skip-the-containers) |
| `Docker isn't running or can't be reached` | The project has containers and Docker is down | Start Docker |
| `devlanes-gui, which runs its GUI host, is not installed at PATH` | The service has `gui: true`, and the install has no `devlanes-gui` next to `devlanes` | Run the command devlanes prints, then restart the service ([Install devlanes](install.md)) |
| `its GUI host needs the system library LIBRARY, which is missing` | This Linux machine lacks a library that `devlanes-gui` needs | Install the packages the hint names ([Prepare a box for GUI apps](how-to/remote/prepare-a-box-for-gui-apps.md)) |
| `its GUI host needs a newer LIBRARY than the system's` | This Linux release's library is older than the one `devlanes-gui` was built against | Upgrade the system's packages, or run GUI services on a newer release |
| `the daemon runs outside the signed-in desktop session (as a service or over SSH), so it runs without its GUI host` | On Windows, the daemon was started over SSH or as a service | Run `devlanes daemon restart` from a terminal on the machine's desktop ([Prepare a box for GUI apps](how-to/remote/prepare-a-box-for-gui-apps.md)) |
| `the daemon runs as administrator, so it runs without its GUI host` | On Windows, the daemon runs as administrator | Run `devlanes daemon restart` from a terminal that is not elevated |
| `the daemon could not tell whether it runs as administrator or in the desktop session` | On Windows, the daemon could not read either; `devlanes doctor` shows the error | Run `devlanes daemon restart` from a terminal on the machine's desktop that is not elevated; if the same error comes back, the GUI host cannot run here until it is fixed |
| A GUI service's windows update slowly | The box has no OpenH264, or the viewer on a Linux machine has one older than 2.6 | Run `devlanes doctor` on the box, and on your machine with the box connected ([Prepare a box for GUI apps](how-to/remote/prepare-a-box-for-gui-apps.md)) |
| ``KEY: port `NAME`: names starting with `devlanes_` are reserved for devlanes; rename the port`` | The project file names a port that starts with `devlanes_` | Rename that port |
| `the running daemon is from a release without GUI services` | The project has `gui: true`, and the daemon runs an older release | `devlanes daemon restart`; everyone on the project needs a release with GUI services |
| A GUI service's windows do not open on your machine | The daemon was started without your desktop, or the window was closed | Run `devlanes gui open UNIT` from a terminal on your desktop ([Run a desktop app and open its windows](how-to/services/desktop-apps.md)) |

## Lanes and the daemon

| What you see | Cause | Fix |
|---|---|---|
| Lanes are `idle` with `needs start from a shell` | The daemon restarted, or ended with the terminal | [Bring lanes back after a reboot](how-to/lanes/after-a-reboot.md) |
| The daemon stops when you close a terminal on Windows | That terminal ends the processes it started | [Windows](reference/windows.md) |
| `devlanes: command not found` in a project whose `package.json` lists devlanes | The project pins devlanes, so the command is not on your `PATH` | Run it as `npx devlanes` ([Install devlanes](install.md#if-a-project-pins-devlanes)) |
| `no devlanes.yaml in DIR or its parents` | The command ran outside a project | [Add devlanes to a project](how-to/projects/add-devlanes.md) |
| `the running daemon is devlanes VERSION ... and cannot serve this CLI` | The daemon runs another release than the CLI | `devlanes daemon restart` ([Update and uninstall](how-to/update.md)) |
| `the port pool has no free block of N ports for another lane` | Old lanes hold every port block | [Remove lanes](how-to/lanes/clean-up.md) |
| `auto-spawn refused in sandbox` | The command runs inside an agent's sandbox | [Use devlanes from an agent sandbox](how-to/agents/sandboxes.md) |

## Hostnames and HTTPS

| What you see | Cause | Fix |
|---|---|---|
| A certificate error, such as `ERR_CERT_AUTHORITY_INVALID` | This browser or tool does not trust the devlanes CA | [Trust the devlanes CA](how-to/hostnames/trust-the-ca.md) |
| HTTPS fails with no page for a hostname | No lane routes that hostname | Check the name with `devlanes url ls` ([Give a service several ports and hostnames](how-to/services/ports-and-hostnames.md#name-the-ports-and-route-hostnames-to-them)) |
| A program cannot resolve a `*.localhost` name | Its resolver does not send `*.localhost` to your machine | [Fix programs that cannot resolve *.localhost](how-to/hostnames/resolve-localhost.md) |
| URLs end in `:8443` or `:8080` | Another program holds port 443 or 80 | [Choose the proxy's ports](how-to/hostnames/proxy-ports.md) |
| [DL201 Service not running](errors/service-idle.md) | The service or its lane is stopped | Start it with the command the page shows |
| [DL203 Service failed](errors/service-failed.md) | The service exited or failed its ready check | `devlanes debug why UNIT` |

## Remote boxes

| What you see | Cause | Fix |
|---|---|---|
| `needs_auth` in `devlanes remote ls` | Reconnecting needs your SSH password, passphrase or host key | `devlanes remote connect BOX` in a terminal |
| `needs_pairing` in `devlanes remote ls` | The box no longer accepts this machine | [Connect to a box](how-to/remote/connect.md) |
| Other states and warnings of `devlanes remote ls` | | [Remote connection states](reference/remote-states.md) |
