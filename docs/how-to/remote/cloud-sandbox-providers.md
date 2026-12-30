---
title: Set up devlanes on a cloud sandbox provider
description: Links to each cloud sandbox provider's pages for an image with devlanes, the command that runs commands in a sandbox, and the timers and network settings that stop or block it.
kind: how-to
---

Use this to find, on your provider, what [Connect to a cloud sandbox](cloud-sandbox.md) needs: an image with devlanes in it, the command that runs commands in the sandbox in place of `ssh my-vps`, and the settings that stop the sandbox or limit its network. A direct connection needs outbound UDP from the sandbox to any address. The steps come from each provider's documentation on the date under its name and were not run with devlanes.

## boat

Last checked: 2026-12-06

:::steps
1. Install devlanes in a sandbox, save it as a [saved snapshot](https://docs.boat.dev/snapshots/templates) with `boat snapshot`, and start each new sandbox with `boat new --from`.
2. Use [`boat exec`](https://docs.boat.dev/ssh-access#run-commands) in place of `ssh my-vps`.
3. A sandbox stops 1 hour after it is created or resumed, even while your commands run, unless you change [Auto-stop](https://docs.boat.dev/long-running-tasks/auto-stop). By default, outbound traffic is open to everything ([Outbound](https://docs.boat.dev/network-policy/outbound)); the page does not mention UDP.
:::

## Fly.io Sprites

Last checked: 2026-12-06

:::steps
1. Install devlanes in the Sprite once. Its filesystem stays across pauses, and [Checkpoints](https://docs.fly.io/sprites/concepts/checkpoints) save it with `sprite checkpoint create`.
2. Use [`sprite exec`](https://docs.fly.io/sprites/working-with-sprites#running-commands-and-sessions) in place of `ssh my-vps`.
3. A Sprite pauses about 30 seconds after the last activity that [Idle detection](https://docs.fly.io/sprites/working-with-sprites#idle-detection) lists ([Lifecycle and persistence](https://docs.fly.io/sprites/concepts/lifecycle)). The [Tasks API](https://docs.fly.io/sprites/keeping-sprites-running) holds it awake. By default, outbound traffic is unrestricted ([Networking](https://docs.fly.io/sprites/concepts/networking)); the page does not mention UDP.
4. A Sprite that stays paused long enough goes cold and drops its running processes, the devlanes daemon included ([Lifecycle and persistence](https://docs.fly.io/sprites/concepts/lifecycle)). The next devlanes command that needs the daemon starts it again.
:::

## E2B

Last checked: 2026-12-06

:::steps
1. Install devlanes in a [template](https://docs.e2b.dev/template/quickstart) and start sandboxes from it.
2. Use [`e2b sandbox exec`](https://docs.e2b.dev/cli/exec-command) in place of `ssh my-vps`.
3. A sandbox is killed after 5 minutes unless you set a longer timeout or call `setTimeout`, and runs at most 1 hour on Hobby and 24 hours on Pro without a pause ([sandbox lifetime](https://docs.e2b.dev/faq/sandbox-lifetime)). By default, outbound internet access is on ([Internet access](https://docs.e2b.dev/network/internet-access)); the page mentions UDP only for domain filtering.
:::

## Daytona

Last checked: 2026-12-06

:::steps
1. Install devlanes in a [snapshot](https://www.daytona.io/docs/en/snapshots) (`daytona-v0 snapshot create`) and create sandboxes from it.
2. Use [`daytona-v0 exec`](https://www.daytona.io/docs/en/process-code-execution) in place of `ssh my-vps`.
3. A sandbox stops after 15 minutes without activity by default, and a running process, the devlanes daemon included, does not count as activity. Set the [auto-stop interval](https://www.daytona.io/docs/en/sandboxes#auto-stop-interval) to `0` to turn it off. By default, outbound traffic is restricted on Tier 1 and Tier 2, where a sandbox cannot override it, and open to the internet on Tier 3 and Tier 4 ([Network limits](https://www.daytona.io/docs/en/network-limits)); the page does not mention UDP.
:::

## Railway

Last checked: 2026-12-06

:::steps
1. Install devlanes with `railway sandbox template build -c`, then create sandboxes with `--template`, as [`railway sandbox`](https://docs.railway.com/cli/sandbox) shows.
2. Use [`railway sandbox exec`](https://docs.railway.com/cli/sandbox#run-a-command) in place of `ssh my-vps`.
3. Railway destroys an idle sandbox after 30 minutes on Hobby and Pro, and 5 minutes on Trial and Free. A background process outside an active session does not keep it alive ([idle timeout](https://docs.railway.com/sandboxes#idle-timeout)). On Hobby and Pro, `railway sandbox create --idle-timeout-minutes 0` turns the timeout off. By default, outbound traffic goes through a NAT gateway ([Networking](https://docs.railway.com/sandboxes#networking)); the page does not mention UDP.
:::

## Vercel Sandbox

Last checked: 2026-12-06

:::steps
1. Install devlanes in a sandbox, take a [snapshot](https://vercel.com/docs/sandbox/concepts/snapshots), and create sandboxes with `sandbox create --snapshot`.
2. Use [`sandbox exec`](https://vercel.com/docs/sandbox/sdk/cli#sandbox-exec) in place of `ssh my-vps`.
3. A sandbox stops after 5 minutes by default; `--timeout` and `sandbox extend` raise it to at most 45 minutes on Hobby and 24 hours on Pro ([runtime limits](https://vercel.com/docs/sandbox/pricing#runtime-limits)). By default, the `allow-all` policy gives unrestricted access to the public internet ([Firewall](https://vercel.com/docs/sandbox/concepts/firewall)); the page does not mention UDP.
:::

## Modal Sandboxes

Last checked: 2026-12-06

:::steps
1. Install devlanes in an image, publish it, and create sandboxes with `Image.from_name`, as [Named images](https://modal.com/docs/guide/named-images) shows.
2. Run `devlanes daemon pair --ephemeral --output plain` from your code with [`exec`](https://modal.com/docs/guide/sandbox-spawn) and read the pairing code from `stdout`.
3. A sandbox lives 5 minutes by default; pass a `timeout` of up to 24 hours ([Sandboxes](https://modal.com/docs/guide/sandboxes)). Leave `idle_timeout` unset: it counts only `exec` commands, stdin writes and TCP connections over Tunnels as activity. By default, outbound traffic can reach any public IP address ([Sandbox networking](https://modal.com/docs/guide/sandbox-networking)); the page does not mention UDP.
:::

## Docker Sandboxes

Last checked: 2026-12-06

A local sandbox runs on your machine, so it is a box you connect to [through a command](connect-by-command.md), not peer to peer.

:::steps
1. Install devlanes in a sandbox, save it with `sbx template save`, and start new ones with `sbx run -t`, as [Save and reuse](https://docs.docker.com/ai/sandboxes/usage/#save-and-reuse) shows.
2. Use [`sbx exec -i`](https://docs.docker.com/reference/cli/sbx/exec/), without `-t`, as the box's command, in place of `docker exec -i` on [Connect to a box through a command](connect-by-command.md).
3. A local sandbox stops when no session keeps it running, unless you start it with [`sbx run --detach`](https://docs.docker.com/ai/sandboxes/usage/#keep-a-sandbox-running-in-the-background).
:::

## Agent37

Last checked: 2026-12-30

:::steps
1. Install devlanes in the instance once. Its disk stays across stops and restarts ([Instance lifecycle](https://www.agent37.com/docs/agents-api/instance-lifecycle)). In a [custom image](https://www.agent37.com/docs/agents-api/custom-image), install into `/usr/local/bin` and run it from there, because the instance's disk hides the image's home folder ([`mount_path`](https://www.agent37.com/docs/agents-api/instances/create#request-body)).
2. Run `npx agent37 ssh setup` once, then use [`ssh node@<instance-id>.agent37.app`](https://www.agent37.com/docs/agents-api/ssh#rules-and-limits) in place of `ssh my-vps`.
3. An instance does not sleep by default. With `auto_sleep` on, it sleeps after 15 minutes without traffic on its URLs or an exec API command, and a running process, the devlanes daemon included, does not count as activity ([Auto-sleep](https://www.agent37.com/docs/agents-api/instance-auto-sleep)).
4. For a project with containers, create the instance with `"type": "vm"`. The default type cannot run Docker ([VM instances](https://www.agent37.com/docs/agents-api/vm-instances)).
:::

## Report a step that changed

When a step here no longer matches the provider's docs, [open an issue](https://github.com/devlanes-run/devlanes/issues/new) or [a pull request](https://github.com/devlanes-run/devlanes/edit/main/docs/how-to/remote/cloud-sandbox-providers.md) that names the provider and the page that changed.

## Related

- [Connect to a cloud sandbox](cloud-sandbox.md)
- [Prepare a box](prepare-a-box.md)
- [Connect to a box through a command](connect-by-command.md)
