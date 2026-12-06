---
title: Set up devlanes on a cloud sandbox provider
description: Where each cloud sandbox provider installs devlanes in new sandboxes, runs a command in one, and stops a sandbox or blocks its network.
kind: how-to
---

Use this to find, on your provider, what [Connect to a cloud sandbox](cloud-sandbox.md) needs: an image with devlanes in it, the command that runs the pair line in place of `ssh my-vps`, and the settings that stop the sandbox or block its network. Each step links the provider's page that shows how. Nobody has run devlanes on these providers, so treat the steps as directions to check against your provider.

## boat

Last checked: 2026-12-06

:::steps
1. Install devlanes in a sandbox, save it as a [saved snapshot](https://docs.boat.dev/snapshots/templates) with `boat snapshot`, and start each new sandbox with `boat new --from`.
2. Run the pair command with [`boat exec`](https://docs.boat.dev/ssh-access#run-commands), which stops a command after 30 seconds by default.
3. A sandbox stops 1 hour after it is created or resumed, even while your commands run, unless you change [Auto-stop](https://docs.boat.dev/long-running-tasks/auto-stop). The default [outbound](https://docs.boat.dev/network-policy/outbound) mode, `open`, lets the sandbox connect to everything.
:::

## Fly.io Sprites

Last checked: 2026-12-06

:::steps
1. Install devlanes in the Sprite once. Its filesystem stays across pauses, and [Checkpoints](https://docs.fly.io/sprites/concepts/checkpoints) save it with `sprite checkpoint create`.
2. Run the pair command with [`sprite exec`](https://docs.fly.io/sprites/working-with-sprites#running-commands-and-sessions).
3. A Sprite pauses about 30 seconds after activity stops, and open TCP connections drop when it does ([Lifecycle and persistence](https://docs.fly.io/sprites/concepts/lifecycle), [Idle detection](https://docs.fly.io/sprites/working-with-sprites#idle-detection)). Outbound is unrestricted by default; the [network policy](https://docs.fly.io/sprites/concepts/networking) is a DNS allowlist, and the page does not mention UDP.
4. A process started with `sprite exec` stops when the Sprite sleeps, the devlanes daemon included. [Services](https://docs.fly.io/sprites/concepts/services), created with `sprite-env services create`, start again when it wakes.
:::

## E2B

Last checked: 2026-12-06

:::steps
1. Install devlanes in a [template](https://docs.e2b.dev/template/quickstart) and start sandboxes from it.
2. Run the pair command with [`e2b sandbox exec`](https://docs.e2b.dev/cli/exec-command).
3. A sandbox is killed after 5 minutes unless you set a longer timeout or call `setTimeout`, and runs at most 1 hour on Hobby and 24 hours on Pro ([sandbox lifetime](https://docs.e2b.dev/faq/sandbox-lifetime)). [Internet access](https://docs.e2b.dev/network/internet-access) is on by default; the page does not say whether UDP is allowed.
:::

## Daytona

Last checked: 2026-12-06

:::steps
1. Install devlanes in a [snapshot](https://www.daytona.io/docs/en/snapshots) (`daytona-v0 snapshot create`) and create sandboxes from it.
2. Run the pair command with [`daytona-v0 exec`](https://www.daytona.io/docs/en/process-code-execution).
3. A sandbox stops after 15 minutes by default, even with processes running, unless you change the [auto-stop interval](https://www.daytona.io/docs/en/sandboxes#auto-stop-interval). On Tier 1 and Tier 2 the [network](https://www.daytona.io/docs/en/network-limits) is restricted and a sandbox cannot override it; Tier 3 and Tier 4 have full internet access by default. The page does not mention UDP.
:::

## Railway

Last checked: 2026-12-06

:::steps
1. Install devlanes with `railway sandbox template build -c`, then create sandboxes with `--template`, as [`railway sandbox`](https://docs.railway.com/cli/sandbox) shows. A checkpoint (`railway sandbox checkpoint create`) works too.
2. Run the pair command with [`railway sandbox exec`](https://docs.railway.com/cli/sandbox#run-a-command).
3. Railway destroys an idle sandbox after 30 minutes on Hobby and Pro, and 5 minutes on Trial and Free. A background process outside an active session does not keep it alive ([idle timeout](https://docs.railway.com/sandboxes#idle-timeout)). Outbound traffic goes through a NAT gateway ([networking](https://docs.railway.com/sandboxes#networking)); the page does not mention UDP.
:::

## Vercel Sandbox

Last checked: 2026-12-06

:::steps
1. Install devlanes in a sandbox, take a [snapshot](https://vercel.com/docs/sandbox/concepts/snapshots), and create sandboxes with `sandbox create --snapshot`.
2. Run the pair command with [`sandbox exec`](https://vercel.com/docs/sandbox/cli-reference#sandbox-exec).
3. A sandbox stops after 5 minutes by default; `--timeout` and `sandbox extend` raise it to at most 45 minutes on Hobby and 24 hours on Pro ([runtime limits](https://vercel.com/docs/sandbox/pricing#runtime-limits)). The default [firewall](https://vercel.com/docs/sandbox/concepts/firewall) policy, `allow-all`, gives unrestricted access to the public internet.
:::

## Modal Sandboxes

Last checked: 2026-12-06

:::steps
1. Install devlanes in an image, publish it, and create sandboxes with `Image.from_name`, as [Named images](https://modal.com/docs/guide/named-images) shows.
2. Run the pair command from your code with [`exec`](https://modal.com/docs/guide/sandbox-spawn) and read what it prints from `stdout`. [`modal shell`](https://modal.com/docs/cli/latest/shell) with a sandbox ID opens a shell in a running sandbox.
3. A sandbox lives 5 minutes by default; pass a `timeout` of up to 24 hours, and an `idle_timeout` if you want one ([Sandboxes](https://modal.com/docs/guide/sandboxes)). By default a sandbox can connect to any public IP address ([Sandbox networking](https://modal.com/docs/guide/sandbox-networking)).
:::

## Docker Sandboxes

Last checked: 2026-12-06

A local sandbox runs on your machine, so it is a box you connect to [through a command](connect-by-command.md), not peer to peer.

:::steps
1. Install devlanes in a sandbox, save it with `sbx template save`, and start new ones with `sbx run -t`, as [Save and reuse](https://docs.docker.com/ai/sandboxes/usage/#save-and-reuse) shows.
2. Use [`sbx exec`](https://docs.docker.com/reference/cli/sbx/exec/) as the box's command, where [Connect to a box through a command](connect-by-command.md) uses `docker exec`.
3. A local sandbox stops when no session keeps it running, unless you start it with [`sbx run --detach`](https://docs.docker.com/ai/sandboxes/usage/#keep-a-sandbox-running-in-the-background). Outbound TCP is blocked unless a rule allows the destination, and outbound UDP is off by default ([default security posture](https://docs.docker.com/ai/sandboxes/security/defaults/)).
:::

## Report a step that changed

Providers change their commands, defaults and pages without notice. When a step here no longer matches the provider's docs, [open an issue](https://github.com/devlanes-run/devlanes/issues/new) or a pull request with the provider and the page that changed.

## Related

- [Connect to a cloud sandbox](cloud-sandbox.md)
- [Prepare a box](prepare-a-box.md)
- [Connect to a box through a command](connect-by-command.md)
