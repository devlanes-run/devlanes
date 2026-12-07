# devlanes TUI screens

Every TUI state drawn against a fake daemon by `crates/tui/examples/screens/`. Each `.txt` is the screen, then the colors and attributes of its cells. These files are committed: the `screens_are_current` test fails when one is stale, and `AGENTS.md` here says how to update them. The PNG and ANSI files linked below are drawn by `cargo run -p devlanes-tui --example screens` and are not committed.

## lanes-unit

project view, watching a running service: tabs, lane chips, sections and groups

- 200x60: [txt](lanes-unit-200x60.txt) · [png](lanes-unit-200x60.png) · [ansi](lanes-unit-200x60.ansi)
- 120x40: [txt](lanes-unit-120x40.txt) · [png](lanes-unit-120x40.png) · [ansi](lanes-unit-120x40.ansi)
- 80x24: [txt](lanes-unit-80x24.txt) · [png](lanes-unit-80x24.png) · [ansi](lanes-unit-80x24.ansi)

## lanes-typing

the same service while typing into it (Enter): the footer banner says how back

- 200x60: [txt](lanes-typing-200x60.txt) · [png](lanes-typing-200x60.png) · [ansi](lanes-typing-200x60.ansi)
- 120x40: [txt](lanes-typing-120x40.txt) · [png](lanes-typing-120x40.png) · [ansi](lanes-typing-120x40.ansi)
- 80x24: [txt](lanes-typing-80x24.txt) · [png](lanes-typing-80x24.png) · [ansi](lanes-typing-80x24.ansi)

## lanes-zoomed

the pane zoomed (z)

- 200x60: [txt](lanes-zoomed-200x60.txt) · [png](lanes-zoomed-200x60.png) · [ansi](lanes-zoomed-200x60.ansi)
- 120x40: [txt](lanes-zoomed-120x40.txt) · [png](lanes-zoomed-120x40.png) · [ansi](lanes-zoomed-120x40.ansi)
- 80x24: [txt](lanes-zoomed-80x24.txt) · [png](lanes-zoomed-80x24.png) · [ansi](lanes-zoomed-80x24.ansi)

## sections-folded

tasks and infra folded by the user (h), the lane selected through its title (g)

- 200x60: [txt](sections-folded-200x60.txt) · [png](sections-folded-200x60.png) · [ansi](sections-folded-200x60.ansi)
- 120x40: [txt](sections-folded-120x40.txt) · [png](sections-folded-120x40.png) · [ansi](sections-folded-120x40.ansi)
- 80x24: [txt](sections-folded-80x24.txt) · [png](sections-folded-80x24.png) · [ansi](sections-folded-80x24.ansi)

## section-selected

the services section selected: its units with state, url, cpu and memory

- 200x60: [txt](section-selected-200x60.txt) · [png](section-selected-200x60.png) · [ansi](section-selected-200x60.ansi)
- 120x40: [txt](section-selected-120x40.txt) · [png](section-selected-120x40.png) · [ansi](section-selected-120x40.ansi)
- 80x24: [txt](section-selected-80x24.txt) · [png](section-selected-80x24.png) · [ansi](section-selected-80x24.ansi)

## infra-shared

infra: the lane's containers, the project's shared ones (hidden pgbouncer dimmed)

- 200x60: [txt](infra-shared-200x60.txt) · [png](infra-shared-200x60.png) · [ansi](infra-shared-200x60.ansi)
- 120x40: [txt](infra-shared-120x40.txt) · [png](infra-shared-120x40.png) · [ansi](infra-shared-120x40.ansi)
- 80x24: [txt](infra-shared-80x24.txt) · [png](infra-shared-80x24.png) · [ansi](infra-shared-80x24.ansi)

## setup-open

the infra section with the setup group unfolded

- 200x60: [txt](setup-open-200x60.txt) · [png](setup-open-200x60.png) · [ansi](setup-open-200x60.ansi)
- 120x40: [txt](setup-open-120x40.txt) · [png](setup-open-120x40.png) · [ansi](setup-open-120x40.ansi)
- 80x24: [txt](setup-open-80x24.txt) · [png](setup-open-80x24.png) · [ansi](setup-open-80x24.ansi)

## lane-overview

the lane selected (its title): facts, services not up, and every lane of the project

- 200x60: [txt](lane-overview-200x60.txt) · [png](lane-overview-200x60.png) · [ansi](lane-overview-200x60.ansi)
- 120x40: [txt](lane-overview-120x40.txt) · [png](lane-overview-120x40.png) · [ansi](lane-overview-120x40.ansi)
- 80x24: [txt](lane-overview-80x24.txt) · [png](lane-overview-80x24.png) · [ansi](lane-overview-80x24.ansi)

## dialog-quit

q while lanes of the project run: close and keep them running, selected, or close and stop them, and whether to remember the choice

- 200x60: [txt](dialog-quit-200x60.txt) · [png](dialog-quit-200x60.png) · [ansi](dialog-quit-200x60.ansi)
- 120x40: [txt](dialog-quit-120x40.txt) · [png](dialog-quit-120x40.png) · [ansi](dialog-quit-120x40.ansi)
- 80x24: [txt](dialog-quit-80x24.txt) · [png](dialog-quit-80x24.png) · [ansi](dialog-quit-80x24.ansi)

## lane-starting

a lane in the middle of its start: phases in the pane, ] to reach it

- 200x60: [txt](lane-starting-200x60.txt) · [png](lane-starting-200x60.png) · [ansi](lane-starting-200x60.ansi)
- 120x40: [txt](lane-starting-120x40.txt) · [png](lane-starting-120x40.png) · [ansi](lane-starting-120x40.ansi)
- 80x24: [txt](lane-starting-80x24.txt) · [png](lane-starting-80x24.png) · [ansi](lane-starting-80x24.ansi)

## lane-stopped

a lane with nothing running: every service listed, s starts it

- 200x60: [txt](lane-stopped-200x60.txt) · [png](lane-stopped-200x60.png) · [ansi](lane-stopped-200x60.ansi)
- 120x40: [txt](lane-stopped-120x40.txt) · [png](lane-stopped-120x40.png) · [ansi](lane-stopped-120x40.ansi)
- 80x24: [txt](lane-stopped-80x24.txt) · [png](lane-stopped-80x24.png) · [ansi](lane-stopped-80x24.ansi)

## unit-external

an infra.external entry: listed under infra, the pane says devlanes routes it but runs nothing for it

- 200x60: [txt](unit-external-200x60.txt) · [png](unit-external-200x60.png) · [ansi](unit-external-200x60.ansi)
- 120x40: [txt](unit-external-120x40.txt) · [png](unit-external-120x40.png) · [ansi](unit-external-120x40.ansi)
- 80x24: [txt](unit-external-80x24.txt) · [png](unit-external-80x24.png) · [ansi](unit-external-80x24.ansi)

## lane-missing-worktree

a lane whose worktree directory is gone

- 200x60: [txt](lane-missing-worktree-200x60.txt) · [png](lane-missing-worktree-200x60.png) · [ansi](lane-missing-worktree-200x60.ansi)
- 120x40: [txt](lane-missing-worktree-120x40.txt) · [png](lane-missing-worktree-120x40.png) · [ansi](lane-missing-worktree-120x40.ansi)
- 80x24: [txt](lane-missing-worktree-80x24.txt) · [png](lane-missing-worktree-80x24.png) · [ansi](lane-missing-worktree-80x24.ansi)

## lane-frozen

a frozen lane selected: ❄ on its services and own containers, frozen after @0, when and why in the facts

- 200x60: [txt](lane-frozen-200x60.txt) · [png](lane-frozen-200x60.png) · [ansi](lane-frozen-200x60.ansi)
- 120x40: [txt](lane-frozen-120x40.txt) · [png](lane-frozen-120x40.png) · [ansi](lane-frozen-120x40.ansi)
- 80x24: [txt](lane-frozen-80x24.txt) · [png](lane-frozen-80x24.png) · [ansi](lane-frozen-80x24.ansi)

## unit-frozen

a service of the frozen lane: ❄ frozen in the pane header

- 200x60: [txt](unit-frozen-200x60.txt) · [png](unit-frozen-200x60.png) · [ansi](unit-frozen-200x60.ansi)
- 120x40: [txt](unit-frozen-120x40.txt) · [png](unit-frozen-120x40.png) · [ansi](unit-frozen-120x40.ansi)
- 80x24: [txt](unit-frozen-80x24.txt) · [png](unit-frozen-80x24.png) · [ansi](unit-frozen-80x24.ansi)

## unit-throttled

a service of a throttled lane: z throttled in the pane header

- 200x60: [txt](unit-throttled-200x60.txt) · [png](unit-throttled-200x60.png) · [ansi](unit-throttled-200x60.ansi)
- 120x40: [txt](unit-throttled-120x40.txt) · [png](unit-throttled-120x40.png) · [ansi](unit-throttled-120x40.ansi)
- 80x24: [txt](unit-throttled-80x24.txt) · [png](unit-throttled-80x24.png) · [ansi](unit-throttled-80x24.ansi)

## frozen-ascii

the frozen lane with ASCII glyphs: ~ frozen, z throttled

- 200x60: [txt](frozen-ascii-200x60.txt) · [png](frozen-ascii-200x60.png) · [ansi](frozen-ascii-200x60.ansi)
- 120x40: [txt](frozen-ascii-120x40.txt) · [png](frozen-ascii-120x40.png) · [ansi](frozen-ascii-120x40.ansi)
- 80x24: [txt](frozen-ascii-80x24.txt) · [png](frozen-ascii-80x24.png) · [ansi](frozen-ascii-80x24.ansi)

## project-shop

another project tab (Shift+3)

- 200x60: [txt](project-shop-200x60.txt) · [png](project-shop-200x60.png) · [ansi](project-shop-200x60.ansi)
- 120x40: [txt](project-shop-120x40.txt) · [png](project-shop-120x40.png) · [ansi](project-shop-120x40.ansi)
- 80x24: [txt](project-shop-80x24.txt) · [png](project-shop-80x24.png) · [ansi](project-shop-80x24.ansi)

## lane-drift

a lane whose project file changed since it started: a marker on each changed unit, one line per unit in the pane, r reloads the changes

- 200x60: [txt](lane-drift-200x60.txt) · [png](lane-drift-200x60.png) · [ansi](lane-drift-200x60.ansi)
- 120x40: [txt](lane-drift-120x40.txt) · [png](lane-drift-120x40.png) · [ansi](lane-drift-120x40.ansi)
- 80x24: [txt](lane-drift-80x24.txt) · [png](lane-drift-80x24.png) · [ansi](lane-drift-80x24.ansi)

## project-config-error

a project whose devlanes.yaml does not load (Shift+2)

- 200x60: [txt](project-config-error-200x60.txt) · [png](project-config-error-200x60.png) · [ansi](project-config-error-200x60.ansi)
- 120x40: [txt](project-config-error-120x40.txt) · [png](project-config-error-120x40.png) · [ansi](project-config-error-120x40.ansi)
- 80x24: [txt](project-config-error-80x24.txt) · [png](project-config-error-80x24.png) · [ansi](project-config-error-80x24.ansi)

## box-lane

a connected box's lane in the tab of its project (@4 hetzner), selected: read-only, the pane says what to run on the box

- 200x60: [txt](box-lane-200x60.txt) · [png](box-lane-200x60.png) · [ansi](box-lane-200x60.ansi)
- 120x40: [txt](box-lane-120x40.txt) · [png](box-lane-120x40.png) · [ansi](box-lane-120x40.ansi)
- 80x24: [txt](box-lane-80x24.txt) · [png](box-lane-80x24.png) · [ansi](box-lane-80x24.ansi)

## box-unit

a box service on a daemon that cannot read box logs: state, its port in use here (relayed), the URL that opens it here, and how to read its logs on the box

- 200x60: [txt](box-unit-200x60.txt) · [png](box-unit-200x60.png) · [ansi](box-unit-200x60.ansi)
- 120x40: [txt](box-unit-120x40.txt) · [png](box-unit-120x40.png) · [ansi](box-unit-120x40.ansi)
- 80x24: [txt](box-unit-80x24.txt) · [png](box-unit-80x24.png) · [ansi](box-unit-80x24.ansi)

## box-unit-logs

a box service with its log: state, port and URL above it, read-only in the title, where the log comes from on the rule above it

- 200x60: [txt](box-unit-logs-200x60.txt) · [png](box-unit-logs-200x60.png) · [ansi](box-unit-logs-200x60.ansi)
- 120x40: [txt](box-unit-logs-120x40.txt) · [png](box-unit-logs-120x40.png) · [ansi](box-unit-logs-120x40.ansi)
- 80x24: [txt](box-unit-logs-80x24.txt) · [png](box-unit-logs-80x24.png) · [ansi](box-unit-logs-80x24.ansi)

## box-unit-downloading

a box service while its log comes from the box: loading on the rule above the log

- 200x60: [txt](box-unit-downloading-200x60.txt) · [png](box-unit-downloading-200x60.png) · [ansi](box-unit-downloading-200x60.ansi)
- 120x40: [txt](box-unit-downloading-120x40.txt) · [png](box-unit-downloading-120x40.png) · [ansi](box-unit-downloading-120x40.ansi)
- 80x24: [txt](box-unit-downloading-80x24.txt) · [png](box-unit-downloading-80x24.png) · [ansi](box-unit-downloading-80x24.ansi)

## box-unit-older-box

a box service on a box whose devlanes cannot send logs: the daemon's words above the details, and how to read the log on the box

- 200x60: [txt](box-unit-older-box-200x60.txt) · [png](box-unit-older-box-200x60.png) · [ansi](box-unit-older-box-200x60.ansi)
- 120x40: [txt](box-unit-older-box-120x40.txt) · [png](box-unit-older-box-120x40.png) · [ansi](box-unit-older-box-120x40.ansi)
- 80x24: [txt](box-unit-older-box-80x24.txt) · [png](box-unit-older-box-80x24.png) · [ansi](box-unit-older-box-80x24.ansi)

## box-unit-sync

a box service with a synced folder and a hostname this machine does not route, above its log

- 200x60: [txt](box-unit-sync-200x60.txt) · [png](box-unit-sync-200x60.png) · [ansi](box-unit-sync-200x60.ansi)
- 120x40: [txt](box-unit-sync-120x40.txt) · [png](box-unit-sync-120x40.png) · [ansi](box-unit-sync-120x40.ansi)
- 80x24: [txt](box-unit-sync-80x24.txt) · [png](box-unit-sync-80x24.png) · [ansi](box-unit-sync-80x24.ansi)

## lanes-boxes

two forks of one box run shop@0, chosen for fork-a: the lanes row goes by number, this machine's lane first, then the boxes by name; fork-b's lane and this machine's stopped one are grey

- 200x60: [txt](lanes-boxes-200x60.txt) · [png](lanes-boxes-200x60.png) · [ansi](lanes-boxes-200x60.ansi)
- 120x40: [txt](lanes-boxes-120x40.txt) · [png](lanes-boxes-120x40.png) · [ansi](lanes-boxes-120x40.ansi)
- 80x24: [txt](lanes-boxes-80x24.txt) · [png](lanes-boxes-80x24.png) · [ansi](lanes-boxes-80x24.ansi)

## lanes-boxes-long

three forks with long names that share their start (acme-fork-a, -b, -c): the chips drop the shared start, so narrow screens still tell them apart

- 200x60: [txt](lanes-boxes-long-200x60.txt) · [png](lanes-boxes-long-200x60.png) · [ansi](lanes-boxes-long-200x60.ansi)
- 120x40: [txt](lanes-boxes-long-120x40.txt) · [png](lanes-boxes-long-120x40.png) · [ansi](lanes-boxes-long-120x40.ansi)
- 80x24: [txt](lanes-boxes-long-80x24.txt) · [png](lanes-boxes-long-80x24.png) · [ansi](lanes-boxes-long-80x24.ansi)

## lane-box-grey

fork-b's grey shop@0: which lane is in use, and m to use this one

- 200x60: [txt](lane-box-grey-200x60.txt) · [png](lane-box-grey-200x60.png) · [ansi](lane-box-grey-200x60.ansi)
- 120x40: [txt](lane-box-grey-120x40.txt) · [png](lane-box-grey-120x40.png) · [ansi](lane-box-grey-120x40.ansi)
- 80x24: [txt](lane-box-grey-80x24.txt) · [png](lane-box-grey-80x24.png) · [ansi](lane-box-grey-80x24.ansi)

## lane-box-local-running

a box lane while this machine runs shop@0: grey, and m offers to stop the local lane and switch; the unit's log still shows

- 200x60: [txt](lane-box-local-running-200x60.txt) · [png](lane-box-local-running-200x60.png) · [ansi](lane-box-local-running-200x60.ansi)
- 120x40: [txt](lane-box-local-running-120x40.txt) · [png](lane-box-local-running-120x40.png) · [ansi](lane-box-local-running-120x40.ansi)
- 80x24: [txt](lane-box-local-running-80x24.txt) · [png](lane-box-local-running-80x24.png) · [ansi](lane-box-local-running-80x24.ansi)

## lane-box-containers

a box lane while only shop@0's own containers run on this machine: the pane names the commands that stop them, and m switches after that

- 200x60: [txt](lane-box-containers-200x60.txt) · [png](lane-box-containers-200x60.png) · [ansi](lane-box-containers-200x60.ansi)
- 120x40: [txt](lane-box-containers-120x40.txt) · [png](lane-box-containers-120x40.png) · [ansi](lane-box-containers-120x40.ansi)
- 80x24: [txt](lane-box-containers-80x24.txt) · [png](lane-box-containers-80x24.png) · [ansi](lane-box-containers-80x24.ansi)

## dialog-stop-and-switch

m on fork-b's shop@0 while this machine runs shop@0: asks before stopping it, y stops it and switches

- 200x60: [txt](dialog-stop-and-switch-200x60.txt) · [png](dialog-stop-and-switch-200x60.png) · [ansi](dialog-stop-and-switch-200x60.ansi)
- 120x40: [txt](dialog-stop-and-switch-120x40.txt) · [png](dialog-stop-and-switch-120x40.png) · [ansi](dialog-stop-and-switch-120x40.ansi)
- 80x24: [txt](dialog-stop-and-switch-80x24.txt) · [png](dialog-stop-and-switch-80x24.png) · [ansi](dialog-stop-and-switch-80x24.ansi)

## dialog-stop-containers

m on fork-b's shop@0 while this machine runs shop@0 with its own containers: the stop leaves them holding the ports, so y only stops, and the dialog names their commands

- 200x60: [txt](dialog-stop-containers-200x60.txt) · [png](dialog-stop-containers-200x60.png) · [ansi](dialog-stop-containers-200x60.ansi)
- 120x40: [txt](dialog-stop-containers-120x40.txt) · [png](dialog-stop-containers-120x40.png) · [ansi](dialog-stop-containers-120x40.ansi)
- 80x24: [txt](dialog-stop-containers-80x24.txt) · [png](dialog-stop-containers-80x24.png) · [ansi](dialog-stop-containers-80x24.ansi)

## boxes-forks

the boxes view with both forks: fork-a's chosen lane, and fork-b's skipped one selected (j j), with the lane in use and m

- 200x60: [txt](boxes-forks-200x60.txt) · [png](boxes-forks-200x60.png) · [ansi](boxes-forks-200x60.ansi)
- 120x40: [txt](boxes-forks-120x40.txt) · [png](boxes-forks-120x40.png) · [ansi](boxes-forks-120x40.ansi)
- 80x24: [txt](boxes-forks-80x24.txt) · [png](boxes-forks-80x24.png) · [ansi](boxes-forks-80x24.ansi)

## lane-local-yielded

this machine's stopped shop@0 after shop@0 was chosen for fork-a: grey, and m gives its hostnames back

- 200x60: [txt](lane-local-yielded-200x60.txt) · [png](lane-local-yielded-200x60.png) · [ansi](lane-local-yielded-200x60.ansi)
- 120x40: [txt](lane-local-yielded-120x40.txt) · [png](lane-local-yielded-120x40.png) · [ansi](lane-local-yielded-120x40.ansi)
- 80x24: [txt](lane-local-yielded-80x24.txt) · [png](lane-local-yielded-80x24.png) · [ansi](lane-local-yielded-80x24.ansi)

## box-reconnecting

a box reached by a command while its link reconnects: the lane as last reported, a failed service, the log lines it sent before

- 200x60: [txt](box-reconnecting-200x60.txt) · [png](box-reconnecting-200x60.png) · [ansi](box-reconnecting-200x60.ansi)
- 120x40: [txt](box-reconnecting-120x40.txt) · [png](box-reconnecting-120x40.png) · [ansi](box-reconnecting-120x40.ansi)
- 80x24: [txt](box-reconnecting-80x24.txt) · [png](box-reconnecting-80x24.png) · [ansi](box-reconnecting-80x24.ansi)

## box-refused

r on a box service: nothing restarts; the pane's first line says why and what to run on the box

- 200x60: [txt](box-refused-200x60.txt) · [png](box-refused-200x60.png) · [ansi](box-refused-200x60.ansi)
- 120x40: [txt](box-refused-120x40.txt) · [png](box-refused-120x40.png) · [ansi](box-refused-120x40.ansi)
- 80x24: [txt](box-refused-80x24.txt) · [png](box-refused-80x24.png) · [ansi](box-refused-80x24.ansi)

## lanes-remote-project

wiki runs only on hetzner, so its tab carries the remote mark; acme has lanes here and on hetzner and carries none

- 200x60: [txt](lanes-remote-project-200x60.txt) · [png](lanes-remote-project-200x60.png) · [ansi](lanes-remote-project-200x60.ansi)
- 120x40: [txt](lanes-remote-project-120x40.txt) · [png](lanes-remote-project-120x40.png) · [ansi](lanes-remote-project-120x40.ansi)
- 80x24: [txt](lanes-remote-project-80x24.txt) · [png](lanes-remote-project-80x24.png) · [ansi](lanes-remote-project-80x24.ansi)

## boxes

the boxes view (B): link state, errors and fixes, box info, proxy port, skipped lanes and hostnames, syncs, warnings; this machine's clients below; hetzner selected, so enter disconnects

- 200x60: [txt](boxes-200x60.txt) · [png](boxes-200x60.png) · [ansi](boxes-200x60.ansi)
- 120x40: [txt](boxes-120x40.txt) · [png](boxes-120x40.png) · [ansi](boxes-120x40.ansi)
- 80x24: [txt](boxes-80x24.txt) · [png](boxes-80x24.png) · [ansi](boxes-80x24.ansi)

## boxes-clients

the boxes view with the selection on this machine's clients (j past the boxes): laptop selected, x revokes

- 200x60: [txt](boxes-clients-200x60.txt) · [png](boxes-clients-200x60.png) · [ansi](boxes-clients-200x60.ansi)
- 120x40: [txt](boxes-clients-120x40.txt) · [png](boxes-clients-120x40.png) · [ansi](boxes-clients-120x40.ansi)
- 80x24: [txt](boxes-clients-80x24.txt) · [png](boxes-clients-80x24.png) · [ansi](boxes-clients-80x24.ansi)

## boxes-clients-unpaired

this machine's clients with remote.require_pairing false: the note, and a tablet connected without pairing

- 200x60: [txt](boxes-clients-unpaired-200x60.txt) · [png](boxes-clients-unpaired-200x60.png) · [ansi](boxes-clients-unpaired-200x60.ansi)
- 120x40: [txt](boxes-clients-unpaired-120x40.txt) · [png](boxes-clients-unpaired-120x40.png) · [ansi](boxes-clients-unpaired-120x40.ansi)
- 80x24: [txt](boxes-clients-unpaired-80x24.txt) · [png](boxes-clients-unpaired-80x24.png) · [ansi](boxes-clients-unpaired-80x24.ansi)

## boxes-connections-off

the boxes view with remote.allow_connections false: this machine says connections are off

- 200x60: [txt](boxes-connections-off-200x60.txt) · [png](boxes-connections-off-200x60.png) · [ansi](boxes-connections-off-200x60.ansi)
- 120x40: [txt](boxes-connections-off-120x40.txt) · [png](boxes-connections-off-120x40.png) · [ansi](boxes-connections-off-120x40.ansi)
- 80x24: [txt](boxes-connections-off-80x24.txt) · [png](boxes-connections-off-80x24.png) · [ansi](boxes-connections-off-80x24.ansi)

## boxes-pairing

the boxes view while hetzner waits for a short code after this machine lost its token: the box's reason and both commands, its last known state kept

- 200x60: [txt](boxes-pairing-200x60.txt) · [png](boxes-pairing-200x60.png) · [ansi](boxes-pairing-200x60.ansi)
- 120x40: [txt](boxes-pairing-120x40.txt) · [png](boxes-pairing-120x40.png) · [ansi](boxes-pairing-120x40.ansi)
- 80x24: [txt](boxes-pairing-80x24.txt) · [png](boxes-pairing-80x24.png) · [ansi](boxes-pairing-80x24.ansi)

## boxes-revoked

the boxes view after hetzner revoked this machine: revoked, the box's reason and both commands, nothing of it mirrored

- 200x60: [txt](boxes-revoked-200x60.txt) · [png](boxes-revoked-200x60.png) · [ansi](boxes-revoked-200x60.ansi)
- 120x40: [txt](boxes-revoked-120x40.txt) · [png](boxes-revoked-120x40.png) · [ansi](boxes-revoked-120x40.ansi)
- 80x24: [txt](boxes-revoked-80x24.txt) · [png](boxes-revoked-80x24.png) · [ansi](boxes-revoked-80x24.ansi)

## boxes-p2p-pairing

the boxes view on studio, paired peer to peer, which revoked this machine: revoked, the daemon's reason, and n pairs with a new pairing code

- 200x60: [txt](boxes-p2p-pairing-200x60.txt) · [png](boxes-p2p-pairing-200x60.png) · [ansi](boxes-p2p-pairing-200x60.ansi)
- 120x40: [txt](boxes-p2p-pairing-120x40.txt) · [png](boxes-p2p-pairing-120x40.png) · [ansi](boxes-p2p-pairing-120x40.ansi)
- 80x24: [txt](boxes-p2p-pairing-80x24.txt) · [png](boxes-p2p-pairing-80x24.png) · [ansi](boxes-p2p-pairing-80x24.ansi)

## boxes-long-name

the boxes view with a box paired peer to peer under the longest name it can have, 63 characters

- 200x60: [txt](boxes-long-name-200x60.txt) · [png](boxes-long-name-200x60.png) · [ansi](boxes-long-name-200x60.ansi)
- 120x40: [txt](boxes-long-name-120x40.txt) · [png](boxes-long-name-120x40.png) · [ansi](boxes-long-name-120x40.ansi)
- 80x24: [txt](boxes-long-name-80x24.txt) · [png](boxes-long-name-80x24.png) · [ansi](boxes-long-name-80x24.ansi)

## boxes-one-box

the boxes view with one box paired peer to peer on the local network, selected: the path with its address, the latency and what it mirrors

- 200x60: [txt](boxes-one-box-200x60.txt) · [png](boxes-one-box-200x60.png) · [ansi](boxes-one-box-200x60.ansi)
- 120x40: [txt](boxes-one-box-120x40.txt) · [png](boxes-one-box-120x40.png) · [ansi](boxes-one-box-120x40.ansi)
- 80x24: [txt](boxes-one-box-80x24.txt) · [png](boxes-one-box-80x24.png) · [ansi](boxes-one-box-80x24.ansi)

## boxes-mixed

the boxes view with a box of each kind and state: a direct path over the internet, a relay path, a throwaway box that is away, SSH with a ping, SSH needing a sign-in, a failed command; studio selected (G)

- 200x60: [txt](boxes-mixed-200x60.txt) · [png](boxes-mixed-200x60.png) · [ansi](boxes-mixed-200x60.ansi)
- 120x40: [txt](boxes-mixed-120x40.txt) · [png](boxes-mixed-120x40.png) · [ansi](boxes-mixed-120x40.ansi)
- 80x24: [txt](boxes-mixed-80x24.txt) · [png](boxes-mixed-80x24.png) · [ansi](boxes-mixed-80x24.ansi)

## boxes-no-path-data

the boxes of boxes-mixed from a daemon that sends no path and no ping: the table has no path column

- 200x60: [txt](boxes-no-path-data-200x60.txt) · [png](boxes-no-path-data-200x60.png) · [ansi](boxes-no-path-data-200x60.ansi)
- 120x40: [txt](boxes-no-path-data-120x40.txt) · [png](boxes-no-path-data-120x40.png) · [ansi](boxes-no-path-data-120x40.ansi)
- 80x24: [txt](boxes-no-path-data-80x24.txt) · [png](boxes-no-path-data-80x24.png) · [ansi](boxes-no-path-data-80x24.ansi)

## boxes-this-machine

this machine with four clients connected: peer to peer on the local network, peer to peer on a relay path, over SSH, and through a command for a machine paired peer to peer before; laptop selected

- 200x60: [txt](boxes-this-machine-200x60.txt) · [png](boxes-this-machine-200x60.png) · [ansi](boxes-this-machine-200x60.ansi)
- 120x40: [txt](boxes-this-machine-120x40.txt) · [png](boxes-this-machine-120x40.png) · [ansi](boxes-this-machine-120x40.ansi)
- 80x24: [txt](boxes-this-machine-80x24.txt) · [png](boxes-this-machine-80x24.png) · [ansi](boxes-this-machine-80x24.ansi)

## boxes-this-machine-older

the same four clients from a daemon that does not say how each connects: the view guesses, and takes the machine paired peer to peer before as connected peer to peer

- 200x60: [txt](boxes-this-machine-older-200x60.txt) · [png](boxes-this-machine-older-200x60.png) · [ansi](boxes-this-machine-older-200x60.ansi)
- 120x40: [txt](boxes-this-machine-older-120x40.txt) · [png](boxes-this-machine-older-120x40.png) · [ansi](boxes-this-machine-older-120x40.ansi)
- 80x24: [txt](boxes-this-machine-older-80x24.txt) · [png](boxes-this-machine-older-80x24.png) · [ansi](boxes-this-machine-older-80x24.ansi)

## boxes-clients-no-boxes

this machine's four clients and no box: the boxes keep their empty state, the clients take the rest, with laptop's detail under the rows

- 200x60: [txt](boxes-clients-no-boxes-200x60.txt) · [png](boxes-clients-no-boxes-200x60.png) · [ansi](boxes-clients-no-boxes-200x60.ansi)
- 120x40: [txt](boxes-clients-no-boxes-120x40.txt) · [png](boxes-clients-no-boxes-120x40.png) · [ansi](boxes-clients-no-boxes-120x40.ansi)
- 80x24: [txt](boxes-clients-no-boxes-80x24.txt) · [png](boxes-clients-no-boxes-80x24.png) · [ansi](boxes-clients-no-boxes-80x24.ansi)

## boxes-port-problem

hetzner selected with two ports a program here uses: each port and its holder, then the box's proxy port and port range

- 200x60: [txt](boxes-port-problem-200x60.txt) · [png](boxes-port-problem-200x60.png) · [ansi](boxes-port-problem-200x60.ansi)
- 120x40: [txt](boxes-port-problem-120x40.txt) · [png](boxes-port-problem-120x40.png) · [ansi](boxes-port-problem-120x40.ansi)
- 80x24: [txt](boxes-port-problem-80x24.txt) · [png](boxes-port-problem-80x24.png) · [ansi](boxes-port-problem-80x24.ansi)

## dialog-forget

f on studio, paired peer to peer: asks before forgetting it

- 200x60: [txt](dialog-forget-200x60.txt) · [png](dialog-forget-200x60.png) · [ansi](dialog-forget-200x60.ansi)
- 120x40: [txt](dialog-forget-120x40.txt) · [png](dialog-forget-120x40.png) · [ansi](dialog-forget-120x40.ansi)
- 80x24: [txt](dialog-forget-80x24.txt) · [png](dialog-forget-80x24.png) · [ansi](dialog-forget-80x24.ansi)

## box-pairing

a service of a box that waits for pairing: the last known state, and what to run on the box and here

- 200x60: [txt](box-pairing-200x60.txt) · [png](box-pairing-200x60.png) · [ansi](box-pairing-200x60.ansi)
- 120x40: [txt](box-pairing-120x40.txt) · [png](box-pairing-120x40.png) · [ansi](box-pairing-120x40.ansi)
- 80x24: [txt](box-pairing-80x24.txt) · [png](box-pairing-80x24.png) · [ansi](box-pairing-80x24.ansi)

## boxes-empty

the boxes view before any box connected or any client paired: n connects a box, p shows a pairing code

- 200x60: [txt](boxes-empty-200x60.txt) · [png](boxes-empty-200x60.png) · [ansi](boxes-empty-200x60.ansi)
- 120x40: [txt](boxes-empty-120x40.txt) · [png](boxes-empty-120x40.png) · [ansi](boxes-empty-120x40.ansi)
- 80x24: [txt](boxes-empty-80x24.txt) · [png](boxes-empty-80x24.png) · [ansi](boxes-empty-80x24.ansi)

## dialog-connect

a new connection (n, then over SSH at Reach): a box reached by its SSH name

- 200x60: [txt](dialog-connect-200x60.txt) · [png](dialog-connect-200x60.png) · [ansi](dialog-connect-200x60.ansi)
- 120x40: [txt](dialog-connect-120x40.txt) · [png](dialog-connect-120x40.png) · [ansi](dialog-connect-120x40.ansi)
- 80x24: [txt](dialog-connect-80x24.txt) · [png](dialog-connect-80x24.png) · [ansi](dialog-connect-80x24.ansi)

## dialog-connect-p2p

a new connection (n) with a pairing code pasted, shown by its start and length only, and a name typed

- 200x60: [txt](dialog-connect-p2p-200x60.txt) · [png](dialog-connect-p2p-200x60.png) · [ansi](dialog-connect-p2p-200x60.ansi)
- 120x40: [txt](dialog-connect-p2p-120x40.txt) · [png](dialog-connect-p2p-120x40.png) · [ansi](dialog-connect-p2p-120x40.ansi)
- 80x24: [txt](dialog-connect-p2p-80x24.txt) · [png](dialog-connect-p2p-80x24.png) · [ansi](dialog-connect-p2p-80x24.ansi)

## dialog-connect-paired

enter on a pasted pairing code of studio, listed already: it was paired before, so it keeps its name and the typed one is ignored; the pairing code is gone from the screen

- 200x60: [txt](dialog-connect-paired-200x60.txt) · [png](dialog-connect-paired-200x60.png) · [ansi](dialog-connect-paired-200x60.ansi)
- 120x40: [txt](dialog-connect-paired-120x40.txt) · [png](dialog-connect-paired-120x40.png) · [ansi](dialog-connect-paired-120x40.ansi)
- 80x24: [txt](dialog-connect-paired-80x24.txt) · [png](dialog-connect-paired-80x24.png) · [ansi](dialog-connect-paired-80x24.ansi)

## dialog-connected

a first pairing with a pasted pairing code of studio, once the link is up: the form ends in the sponsor notice, s and d open the repository, close is selected and don't show this again turns the notice off

- 200x60: [txt](dialog-connected-200x60.txt) · [png](dialog-connected-200x60.png) · [ansi](dialog-connected-200x60.ansi)
- 120x40: [txt](dialog-connected-120x40.txt) · [png](dialog-connected-120x40.png) · [ansi](dialog-connected-120x40.ansi)
- 80x24: [txt](dialog-connected-80x24.txt) · [png](dialog-connected-80x24.png) · [ansi](dialog-connected-80x24.ansi)

## dialog-connect-empty

the new connection form before anything is typed, with the keys on how the box is reached (shift+tab): the pairing code and name placeholders

- 200x60: [txt](dialog-connect-empty-200x60.txt) · [png](dialog-connect-empty-200x60.png) · [ansi](dialog-connect-empty-200x60.ansi)
- 120x40: [txt](dialog-connect-empty-120x40.txt) · [png](dialog-connect-empty-120x40.png) · [ansi](dialog-connect-empty-120x40.ansi)
- 80x24: [txt](dialog-connect-empty-80x24.txt) · [png](dialog-connect-empty-80x24.png) · [ansi](dialog-connect-empty-80x24.ansi)

## dialog-connect-command

a new connection reached by a command (shift+tab, left, tab, then tab to the command): saved as remote.boxes.acme.command

- 200x60: [txt](dialog-connect-command-200x60.txt) · [png](dialog-connect-command-200x60.png) · [ansi](dialog-connect-command-200x60.ansi)
- 120x40: [txt](dialog-connect-command-120x40.txt) · [png](dialog-connect-command-120x40.png) · [ansi](dialog-connect-command-120x40.ansi)
- 80x24: [txt](dialog-connect-command-80x24.txt) · [png](dialog-connect-command-80x24.png) · [ansi](dialog-connect-command-80x24.ansi)

## dialog-connect-code

connecting to a box that asks for a short pairing code: the code typed so far

- 200x60: [txt](dialog-connect-code-200x60.txt) · [png](dialog-connect-code-200x60.png) · [ansi](dialog-connect-code-200x60.ansi)
- 120x40: [txt](dialog-connect-code-120x40.txt) · [png](dialog-connect-code-120x40.png) · [ansi](dialog-connect-code-120x40.ansi)
- 80x24: [txt](dialog-connect-code-80x24.txt) · [png](dialog-connect-code-80x24.png) · [ansi](dialog-connect-code-80x24.ansi)

## dialog-connect-secret

enter on gpu, which needs a sign-in: ssh asks for the key's passphrase, typed masked

- 200x60: [txt](dialog-connect-secret-200x60.txt) · [png](dialog-connect-secret-200x60.png) · [ansi](dialog-connect-secret-200x60.ansi)
- 120x40: [txt](dialog-connect-secret-120x40.txt) · [png](dialog-connect-secret-120x40.png) · [ansi](dialog-connect-secret-120x40.ansi)
- 80x24: [txt](dialog-connect-secret-80x24.txt) · [png](dialog-connect-secret-80x24.png) · [ansi](dialog-connect-secret-80x24.ansi)

## dialog-connect-waiting

enter on devbox while it reconnects: the link's state and its last error

- 200x60: [txt](dialog-connect-waiting-200x60.txt) · [png](dialog-connect-waiting-200x60.png) · [ansi](dialog-connect-waiting-200x60.ansi)
- 120x40: [txt](dialog-connect-waiting-120x40.txt) · [png](dialog-connect-waiting-120x40.png) · [ansi](dialog-connect-waiting-120x40.ansi)
- 80x24: [txt](dialog-connect-waiting-80x24.txt) · [png](dialog-connect-waiting-80x24.png) · [ansi](dialog-connect-waiting-80x24.ansi)

## dialog-connect-refused

connecting to a box with remote.allow_connections false: the box's reason, enter tries again

- 200x60: [txt](dialog-connect-refused-200x60.txt) · [png](dialog-connect-refused-200x60.png) · [ansi](dialog-connect-refused-200x60.ansi)
- 120x40: [txt](dialog-connect-refused-120x40.txt) · [png](dialog-connect-refused-120x40.png) · [ansi](dialog-connect-refused-120x40.ansi)
- 80x24: [txt](dialog-connect-refused-80x24.txt) · [png](dialog-connect-refused-80x24.png) · [ansi](dialog-connect-refused-80x24.ansi)

## dialog-connect-failed

enter on devbox, whose one attempt failed: the error, and enter tries again; nothing retries meanwhile

- 200x60: [txt](dialog-connect-failed-200x60.txt) · [png](dialog-connect-failed-200x60.png) · [ansi](dialog-connect-failed-200x60.ansi)
- 120x40: [txt](dialog-connect-failed-120x40.txt) · [png](dialog-connect-failed-120x40.png) · [ansi](dialog-connect-failed-120x40.ansi)
- 80x24: [txt](dialog-connect-failed-80x24.txt) · [png](dialog-connect-failed-80x24.png) · [ansi](dialog-connect-failed-80x24.ansi)

## dialog-disconnect-throwaway

d on studio, paired as throwaway and not connected: asks before forgetting it and deleting the folders synced from it

- 200x60: [txt](dialog-disconnect-throwaway-200x60.txt) · [png](dialog-disconnect-throwaway-200x60.png) · [ansi](dialog-disconnect-throwaway-200x60.ansi)
- 120x40: [txt](dialog-disconnect-throwaway-120x40.txt) · [png](dialog-disconnect-throwaway-120x40.png) · [ansi](dialog-disconnect-throwaway-120x40.ansi)
- 80x24: [txt](dialog-disconnect-throwaway-80x24.txt) · [png](dialog-disconnect-throwaway-80x24.png) · [ansi](dialog-disconnect-throwaway-80x24.ansi)

## dialog-disconnect

enter on a connected box: asks before disconnecting it

- 200x60: [txt](dialog-disconnect-200x60.txt) · [png](dialog-disconnect-200x60.png) · [ansi](dialog-disconnect-200x60.ansi)
- 120x40: [txt](dialog-disconnect-120x40.txt) · [png](dialog-disconnect-120x40.png) · [ansi](dialog-disconnect-120x40.ansi)
- 80x24: [txt](dialog-disconnect-80x24.txt) · [png](dialog-disconnect-80x24.png) · [ansi](dialog-disconnect-80x24.ansi)

## dialog-pair

pairing another machine (p): the pairing code with its countdown and what to do there, and s for a short pairing code

- 200x60: [txt](dialog-pair-200x60.txt) · [png](dialog-pair-200x60.png) · [ansi](dialog-pair-200x60.ansi)
- 120x40: [txt](dialog-pair-120x40.txt) · [png](dialog-pair-120x40.png) · [ansi](dialog-pair-120x40.ansi)
- 80x24: [txt](dialog-pair-80x24.txt) · [png](dialog-pair-80x24.png) · [ansi](dialog-pair-80x24.ansi)

## dialog-pair-paired

the pairing modal once studio paired peer to peer with its pairing code: it says so above the sponsor notice; without the notice it closes and the top bar says so

- 200x60: [txt](dialog-pair-paired-200x60.txt) · [png](dialog-pair-paired-200x60.png) · [ansi](dialog-pair-paired-200x60.ansi)
- 120x40: [txt](dialog-pair-paired-120x40.txt) · [png](dialog-pair-paired-120x40.png) · [ansi](dialog-pair-paired-120x40.ansi)
- 80x24: [txt](dialog-pair-paired-80x24.txt) · [png](dialog-pair-paired-80x24.png) · [ansi](dialog-pair-paired-80x24.ansi)

## dialog-pair-connected

the pairing modal once studio paired with its pairing code and connected

- 200x60: [txt](dialog-pair-connected-200x60.txt) · [png](dialog-pair-connected-200x60.png) · [ansi](dialog-pair-connected-200x60.ansi)
- 120x40: [txt](dialog-pair-connected-120x40.txt) · [png](dialog-pair-connected-120x40.png) · [ansi](dialog-pair-connected-120x40.ansi)
- 80x24: [txt](dialog-pair-connected-80x24.txt) · [png](dialog-pair-connected-80x24.png) · [ansi](dialog-pair-connected-80x24.ansi)

## dialog-pair-long

pairing another machine with a 250-character pairing code, as a box with more addresses gives: the keys stay on the modal

- 200x60: [txt](dialog-pair-long-200x60.txt) · [png](dialog-pair-long-200x60.png) · [ansi](dialog-pair-long-200x60.ansi)
- 120x40: [txt](dialog-pair-long-120x40.txt) · [png](dialog-pair-long-120x40.png) · [ansi](dialog-pair-long-120x40.ansi)
- 80x24: [txt](dialog-pair-long-80x24.txt) · [png](dialog-pair-long-80x24.png) · [ansi](dialog-pair-long-80x24.ansi)

## dialog-pair-short

s in the pairing modal: the short pairing code below the pairing code, with its own countdown and the command for a box reached over SSH or through a command

- 200x60: [txt](dialog-pair-short-200x60.txt) · [png](dialog-pair-short-200x60.png) · [ansi](dialog-pair-short-200x60.ansi)
- 120x40: [txt](dialog-pair-short-120x40.txt) · [png](dialog-pair-short-120x40.png) · [ansi](dialog-pair-short-120x40.ansi)
- 80x24: [txt](dialog-pair-short-80x24.txt) · [png](dialog-pair-short-80x24.png) · [ansi](dialog-pair-short-80x24.ansi)

## dialog-pair-short-paused

s while 5 wrong short codes keep them paused: the pairing code stays, and how long the short ones stay paused

- 200x60: [txt](dialog-pair-short-paused-200x60.txt) · [png](dialog-pair-short-paused-200x60.png) · [ansi](dialog-pair-short-paused-200x60.ansi)
- 120x40: [txt](dialog-pair-short-paused-120x40.txt) · [png](dialog-pair-short-paused-120x40.png) · [ansi](dialog-pair-short-paused-120x40.ansi)
- 80x24: [txt](dialog-pair-short-paused-80x24.txt) · [png](dialog-pair-short-paused-80x24.png) · [ansi](dialog-pair-short-paused-80x24.ansi)

## dialog-pair-old-daemon

p with a daemon older than this devlanes, which answers a short code: no pairing code, how to start this release's daemon, and the short code it made

- 200x60: [txt](dialog-pair-old-daemon-200x60.txt) · [png](dialog-pair-old-daemon-200x60.png) · [ansi](dialog-pair-old-daemon-200x60.ansi)
- 120x40: [txt](dialog-pair-old-daemon-120x40.txt) · [png](dialog-pair-old-daemon-120x40.png) · [ansi](dialog-pair-old-daemon-120x40.ansi)
- 80x24: [txt](dialog-pair-old-daemon-80x24.txt) · [png](dialog-pair-old-daemon-80x24.png) · [ansi](dialog-pair-old-daemon-80x24.ansi)

## dialog-pair-expired

the pairing modal once its pairing code expired: p gets a new one

- 200x60: [txt](dialog-pair-expired-200x60.txt) · [png](dialog-pair-expired-200x60.png) · [ansi](dialog-pair-expired-200x60.ansi)
- 120x40: [txt](dialog-pair-expired-120x40.txt) · [png](dialog-pair-expired-120x40.png) · [ansi](dialog-pair-expired-120x40.ansi)
- 80x24: [txt](dialog-pair-expired-80x24.txt) · [png](dialog-pair-expired-80x24.png) · [ansi](dialog-pair-expired-80x24.ansi)

## dialog-pair-off

p with remote.allow_connections false: no code, and how to turn connections on

- 200x60: [txt](dialog-pair-off-200x60.txt) · [png](dialog-pair-off-200x60.png) · [ansi](dialog-pair-off-200x60.ansi)
- 120x40: [txt](dialog-pair-off-120x40.txt) · [png](dialog-pair-off-120x40.png) · [ansi](dialog-pair-off-120x40.ansi)
- 80x24: [txt](dialog-pair-off-80x24.txt) · [png](dialog-pair-off-80x24.png) · [ansi](dialog-pair-off-80x24.ansi)

## unit-failed

a failed service: failure card above its last output

- 200x60: [txt](unit-failed-200x60.txt) · [png](unit-failed-200x60.png) · [ansi](unit-failed-200x60.ansi)
- 120x40: [txt](unit-failed-120x40.txt) · [png](unit-failed-120x40.png) · [ansi](unit-failed-120x40.ansi)
- 80x24: [txt](unit-failed-80x24.txt) · [png](unit-failed-80x24.png) · [ansi](unit-failed-80x24.ansi)

## unit-orphan

a process an earlier daemon left running

- 200x60: [txt](unit-orphan-200x60.txt) · [png](unit-orphan-200x60.png) · [ansi](unit-orphan-200x60.ansi)
- 120x40: [txt](unit-orphan-120x40.txt) · [png](unit-orphan-120x40.png) · [ansi](unit-orphan-120x40.ansi)
- 80x24: [txt](unit-orphan-80x24.txt) · [png](unit-orphan-80x24.png) · [ansi](unit-orphan-80x24.ansi)

## unit-stopped

a service that is not running (autostart off); hidden services are dimmed

- 200x60: [txt](unit-stopped-200x60.txt) · [png](unit-stopped-200x60.png) · [ansi](unit-stopped-200x60.ansi)
- 120x40: [txt](unit-stopped-120x40.txt) · [png](unit-stopped-120x40.png) · [ansi](unit-stopped-120x40.ansi)
- 80x24: [txt](unit-stopped-80x24.txt) · [png](unit-stopped-80x24.png) · [ansi](unit-stopped-80x24.ansi)

## task-never-run

a task from task.list that never ran

- 200x60: [txt](task-never-run-200x60.txt) · [png](task-never-run-200x60.png) · [ansi](task-never-run-200x60.ansi)
- 120x40: [txt](task-never-run-120x40.txt) · [png](task-never-run-120x40.png) · [ansi](task-never-run-120x40.ansi)
- 80x24: [txt](task-never-run-80x24.txt) · [png](task-never-run-80x24.png) · [ansi](task-never-run-80x24.ansi)

## unit-logs

a unit scrolled back past its screen into its log (PgUp)

- 200x60: [txt](unit-logs-200x60.txt) · [png](unit-logs-200x60.png) · [ansi](unit-logs-200x60.ansi)
- 120x40: [txt](unit-logs-120x40.txt) · [png](unit-logs-120x40.png) · [ansi](unit-logs-120x40.ansi)
- 80x24: [txt](unit-logs-80x24.txt) · [png](unit-logs-80x24.png) · [ansi](unit-logs-80x24.ansi)

## filter

the list filtered with /wrk while typing the filter

- 200x60: [txt](filter-200x60.txt) · [png](filter-200x60.png) · [ansi](filter-200x60.ansi)
- 120x40: [txt](filter-120x40.txt) · [png](filter-120x40.png) · [ansi](filter-120x40.ansi)
- 80x24: [txt](filter-80x24.txt) · [png](filter-80x24.png) · [ansi](filter-80x24.ansi)

## start-in-progress

devlanes start running inside the TUI: phase in the top bar

- 200x60: [txt](start-in-progress-200x60.txt) · [png](start-in-progress-200x60.png) · [ansi](start-in-progress-200x60.ansi)
- 120x40: [txt](start-in-progress-120x40.txt) · [png](start-in-progress-120x40.png) · [ansi](start-in-progress-120x40.ansi)
- 80x24: [txt](start-in-progress-80x24.txt) · [png](start-in-progress-80x24.png) · [ansi](start-in-progress-80x24.ansi)

## dialog-clean

clean confirmation (C)

- 200x60: [txt](dialog-clean-200x60.txt) · [png](dialog-clean-200x60.png) · [ansi](dialog-clean-200x60.ansi)
- 120x40: [txt](dialog-clean-120x40.txt) · [png](dialog-clean-120x40.png) · [ansi](dialog-clean-120x40.ansi)
- 80x24: [txt](dialog-clean-80x24.txt) · [png](dialog-clean-80x24.png) · [ansi](dialog-clean-80x24.ansi)

## dialog-profiles

profile picker (p)

- 200x60: [txt](dialog-profiles-200x60.txt) · [png](dialog-profiles-200x60.png) · [ansi](dialog-profiles-200x60.ansi)
- 120x40: [txt](dialog-profiles-120x40.txt) · [png](dialog-profiles-120x40.png) · [ansi](dialog-profiles-120x40.ansi)
- 80x24: [txt](dialog-profiles-80x24.txt) · [png](dialog-profiles-80x24.png) · [ansi](dialog-profiles-80x24.ansi)

## dialog-run-task

a task whose config asks first (s on seed)

- 200x60: [txt](dialog-run-task-200x60.txt) · [png](dialog-run-task-200x60.png) · [ansi](dialog-run-task-200x60.ansi)
- 120x40: [txt](dialog-run-task-120x40.txt) · [png](dialog-run-task-120x40.png) · [ansi](dialog-run-task-120x40.ansi)
- 80x24: [txt](dialog-run-task-80x24.txt) · [png](dialog-run-task-80x24.png) · [ansi](dialog-run-task-80x24.ansi)

## dialog-help

every key (?), this screen's first

- 200x60: [txt](dialog-help-200x60.txt) · [png](dialog-help-200x60.png) · [ansi](dialog-help-200x60.ansi)
- 120x40: [txt](dialog-help-120x40.txt) · [png](dialog-help-120x40.png) · [ansi](dialog-help-120x40.ansi)
- 80x24: [txt](dialog-help-80x24.txt) · [png](dialog-help-80x24.png) · [ansi](dialog-help-80x24.ansi)

## welcome

the first launch in a home: banner, features, first keys and the docs link

- 200x60: [txt](welcome-200x60.txt) · [png](welcome-200x60.png) · [ansi](welcome-200x60.ansi)
- 120x40: [txt](welcome-120x40.txt) · [png](welcome-120x40.png) · [ansi](welcome-120x40.ansi)
- 80x24: [txt](welcome-80x24.txt) · [png](welcome-80x24.png) · [ansi](welcome-80x24.ansi)

## whats-new

the first TUI after an update: release highlights since the one seen before, breaking changes first

- 200x60: [txt](whats-new-200x60.txt) · [png](whats-new-200x60.png) · [ansi](whats-new-200x60.ansi)
- 120x40: [txt](whats-new-120x40.txt) · [png](whats-new-120x40.png) · [ansi](whats-new-120x40.ansi)
- 80x24: [txt](whats-new-80x24.txt) · [png](whats-new-80x24.png) · [ansi](whats-new-80x24.ansi)

## theme-dark

true color on a dark background

- 200x60: [txt](theme-dark-200x60.txt) · [png](theme-dark-200x60.png) · [ansi](theme-dark-200x60.ansi)
- 120x40: [txt](theme-dark-120x40.txt) · [png](theme-dark-120x40.png) · [ansi](theme-dark-120x40.ansi)
- 80x24: [txt](theme-dark-80x24.txt) · [png](theme-dark-80x24.png) · [ansi](theme-dark-80x24.ansi)

## theme-light

true color on a light background

- 200x60: [txt](theme-light-200x60.txt) · [png](theme-light-200x60.png) · [ansi](theme-light-200x60.ansi)
- 120x40: [txt](theme-light-120x40.txt) · [png](theme-light-120x40.png) · [ansi](theme-light-120x40.ansi)
- 80x24: [txt](theme-light-80x24.txt) · [png](theme-light-80x24.png) · [ansi](theme-light-80x24.ansi)

## theme-no-color

NO_COLOR: shapes, words, bold and reverse video

- 200x60: [txt](theme-no-color-200x60.txt) · [png](theme-no-color-200x60.png) · [ansi](theme-no-color-200x60.ansi)
- 120x40: [txt](theme-no-color-120x40.txt) · [png](theme-no-color-120x40.png) · [ansi](theme-no-color-120x40.ansi)
- 80x24: [txt](theme-no-color-80x24.txt) · [png](theme-no-color-80x24.png) · [ansi](theme-no-color-80x24.ansi)

## glyphs-ascii

ASCII glyphs (ui.glyphs: ascii, or a locale without UTF-8)

- 200x60: [txt](glyphs-ascii-200x60.txt) · [png](glyphs-ascii-200x60.png) · [ansi](glyphs-ascii-200x60.ansi)
- 120x40: [txt](glyphs-ascii-120x40.txt) · [png](glyphs-ascii-120x40.png) · [ansi](glyphs-ascii-120x40.ansi)
- 80x24: [txt](glyphs-ascii-80x24.txt) · [png](glyphs-ascii-80x24.png) · [ansi](glyphs-ascii-80x24.ansi)

## lanes-boxes-ascii

the scene lanes-boxes with ASCII glyphs and NO_COLOR: grey lanes are in parentheses, so they read without color

- 200x60: [txt](lanes-boxes-ascii-200x60.txt) · [png](lanes-boxes-ascii-200x60.png) · [ansi](lanes-boxes-ascii-200x60.ansi)
- 120x40: [txt](lanes-boxes-ascii-120x40.txt) · [png](lanes-boxes-ascii-120x40.png) · [ansi](lanes-boxes-ascii-120x40.ansi)
- 80x24: [txt](lanes-boxes-ascii-80x24.txt) · [png](lanes-boxes-ascii-80x24.png) · [ansi](lanes-boxes-ascii-80x24.ansi)

## monitor

the monitor (M): grouped by lane, sorted by name, api-search selected

- 200x60: [txt](monitor-200x60.txt) · [png](monitor-200x60.png) · [ansi](monitor-200x60.ansi)
- 120x40: [txt](monitor-120x40.txt) · [png](monitor-120x40.png) · [ansi](monitor-120x40.ansi)
- 80x24: [txt](monitor-80x24.txt) · [png](monitor-80x24.png) · [ansi](monitor-80x24.ansi)

## monitor-sorted-filtered

flat (e), sorted by memory (left three times), filtered with /acme

- 200x60: [txt](monitor-sorted-filtered-200x60.txt) · [png](monitor-sorted-filtered-200x60.png) · [ansi](monitor-sorted-filtered-200x60.ansi)
- 120x40: [txt](monitor-sorted-filtered-120x40.txt) · [png](monitor-sorted-filtered-120x40.png) · [ansi](monitor-sorted-filtered-120x40.ansi)
- 80x24: [txt](monitor-sorted-filtered-80x24.txt) · [png](monitor-sorted-filtered-80x24.png) · [ansi](monitor-sorted-filtered-80x24.ansi)

## monitor-ended

a stopped lane (acme@2) and a removed one (an earlier acme@1): kept for their history, no meters; acme@0 folded, the removed lane's web-app selected

- 200x60: [txt](monitor-ended-200x60.txt) · [png](monitor-ended-200x60.png) · [ansi](monitor-ended-200x60.ansi)
- 120x40: [txt](monitor-ended-120x40.txt) · [png](monitor-ended-120x40.png) · [ansi](monitor-ended-120x40.ansi)
- 80x24: [txt](monitor-ended-80x24.txt) · [png](monitor-ended-80x24.png) · [ansi](monitor-ended-80x24.ansi)

## monitor-detail

the detail graphs zoomed (z) on api-search

- 200x60: [txt](monitor-detail-200x60.txt) · [png](monitor-detail-200x60.png) · [ansi](monitor-detail-200x60.ansi)
- 120x40: [txt](monitor-detail-120x40.txt) · [png](monitor-detail-120x40.png) · [ansi](monitor-detail-120x40.ansi)
- 80x24: [txt](monitor-detail-80x24.txt) · [png](monitor-detail-80x24.png) · [ansi](monitor-detail-80x24.ansi)

## daemon

the daemon page (D): facts, doctor checks and the daemon log

- 200x60: [txt](daemon-200x60.txt) · [png](daemon-200x60.png) · [ansi](daemon-200x60.ansi)
- 120x40: [txt](daemon-120x40.txt) · [png](daemon-120x40.png) · [ansi](daemon-120x40.ansi)
- 80x24: [txt](daemon-80x24.txt) · [png](daemon-80x24.png) · [ansi](daemon-80x24.ansi)

## daemon-restarting

a restart someone else ran, 3.4 s into stopping: the unavailable screen with its steps and the daemon log

- 200x60: [txt](daemon-restarting-200x60.txt) · [png](daemon-restarting-200x60.png) · [ansi](daemon-restarting-200x60.ansi)
- 120x40: [txt](daemon-restarting-120x40.txt) · [png](daemon-restarting-120x40.png) · [ansi](daemon-restarting-120x40.ansi)
- 80x24: [txt](daemon-restarting-80x24.txt) · [png](daemon-restarting-80x24.png) · [ansi](daemon-restarting-80x24.ansi)

## daemon-stopped

after a stop someone else asked for: s starts the daemon

- 200x60: [txt](daemon-stopped-200x60.txt) · [png](daemon-stopped-200x60.png) · [ansi](daemon-stopped-200x60.ansi)
- 120x40: [txt](daemon-stopped-120x40.txt) · [png](daemon-stopped-120x40.png) · [ansi](daemon-stopped-120x40.ansi)
- 80x24: [txt](daemon-stopped-80x24.txt) · [png](daemon-stopped-80x24.png) · [ansi](daemon-stopped-80x24.ansi)

## daemon-not-answering

the daemon gone without a word for a tick: the TUI retries on its own

- 200x60: [txt](daemon-not-answering-200x60.txt) · [png](daemon-not-answering-200x60.png) · [ansi](daemon-not-answering-200x60.ansi)
- 120x40: [txt](daemon-not-answering-120x40.txt) · [png](daemon-not-answering-120x40.png) · [ansi](daemon-not-answering-120x40.ansi)
- 80x24: [txt](daemon-not-answering-80x24.txt) · [png](daemon-not-answering-80x24.png) · [ansi](daemon-not-answering-80x24.ansi)

## dialog-revoke

revoking laptop (x on a client in the boxes view): asks first, y revokes

- 200x60: [txt](dialog-revoke-200x60.txt) · [png](dialog-revoke-200x60.png) · [ansi](dialog-revoke-200x60.ansi)
- 120x40: [txt](dialog-revoke-120x40.txt) · [png](dialog-revoke-120x40.png) · [ansi](dialog-revoke-120x40.ansi)
- 80x24: [txt](dialog-revoke-80x24.txt) · [png](dialog-revoke-80x24.png) · [ansi](dialog-revoke-80x24.ansi)

## dialog-revoke-p2p

revoking laptop, paired peer to peer: it needs a new pairing code to connect again

- 200x60: [txt](dialog-revoke-p2p-200x60.txt) · [png](dialog-revoke-p2p-200x60.png) · [ansi](dialog-revoke-p2p-200x60.ansi)
- 120x40: [txt](dialog-revoke-p2p-120x40.txt) · [png](dialog-revoke-p2p-120x40.png) · [ansi](dialog-revoke-p2p-120x40.ansi)
- 80x24: [txt](dialog-revoke-p2p-80x24.txt) · [png](dialog-revoke-p2p-80x24.png) · [ansi](dialog-revoke-p2p-80x24.ansi)

## dialog-revoke-unpaired

revoking laptop with remote.require_pairing false: it can connect again without a code

- 200x60: [txt](dialog-revoke-unpaired-200x60.txt) · [png](dialog-revoke-unpaired-200x60.png) · [ansi](dialog-revoke-unpaired-200x60.ansi)
- 120x40: [txt](dialog-revoke-unpaired-120x40.txt) · [png](dialog-revoke-unpaired-120x40.png) · [ansi](dialog-revoke-unpaired-120x40.ansi)
- 80x24: [txt](dialog-revoke-unpaired-80x24.txt) · [png](dialog-revoke-unpaired-80x24.png) · [ansi](dialog-revoke-unpaired-80x24.ansi)

## daemon-targets

the target picker on the daemon page (T): gate checked

- 200x60: [txt](daemon-targets-200x60.txt) · [png](daemon-targets-200x60.png) · [ansi](daemon-targets-200x60.ansi)
- 120x40: [txt](daemon-targets-120x40.txt) · [png](daemon-targets-120x40.png) · [ansi](daemon-targets-120x40.ansi)
- 80x24: [txt](daemon-targets-80x24.txt) · [png](daemon-targets-80x24.png) · [ansi](daemon-targets-80x24.ansi)

## daemon-targets-applied

the daemon log narrowed to the gate target (T, space, enter)

- 200x60: [txt](daemon-targets-applied-200x60.txt) · [png](daemon-targets-applied-200x60.png) · [ansi](daemon-targets-applied-200x60.ansi)
- 120x40: [txt](daemon-targets-applied-120x40.txt) · [png](daemon-targets-applied-120x40.png) · [ansi](daemon-targets-applied-120x40.ansi)
- 80x24: [txt](daemon-targets-applied-80x24.txt) · [png](daemon-targets-applied-80x24.png) · [ansi](daemon-targets-applied-80x24.ansi)

## daemon-search

a search on the daemon log (/ wrk-export, enter): matches marked

- 200x60: [txt](daemon-search-200x60.txt) · [png](daemon-search-200x60.png) · [ansi](daemon-search-200x60.ansi)
- 120x40: [txt](daemon-search-120x40.txt) · [png](daemon-search-120x40.png) · [ansi](daemon-search-120x40.ansi)
- 80x24: [txt](daemon-search-80x24.txt) · [png](daemon-search-80x24.png) · [ansi](daemon-search-80x24.ansi)

## daemon-copy

copy mode on the daemon log (c, v, k): two lines selected

- 200x60: [txt](daemon-copy-200x60.txt) · [png](daemon-copy-200x60.png) · [ansi](daemon-copy-200x60.ansi)
- 120x40: [txt](daemon-copy-120x40.txt) · [png](daemon-copy-120x40.png) · [ansi](daemon-copy-120x40.ansi)
- 80x24: [txt](daemon-copy-80x24.txt) · [png](daemon-copy-80x24.png) · [ansi](daemon-copy-80x24.ansi)

## unit-start-failed

a start that failed: badge on the row, full error in the pane

- 200x60: [txt](unit-start-failed-200x60.txt) · [png](unit-start-failed-200x60.png) · [ansi](unit-start-failed-200x60.ansi)
- 120x40: [txt](unit-start-failed-120x40.txt) · [png](unit-start-failed-120x40.png) · [ansi](unit-start-failed-120x40.ansi)
- 80x24: [txt](unit-start-failed-80x24.txt) · [png](unit-start-failed-80x24.png) · [ansi](unit-start-failed-80x24.ansi)

## dialog-errors

the error list (e): the newest error in full, the header cuts it

- 200x60: [txt](dialog-errors-200x60.txt) · [png](dialog-errors-200x60.png) · [ansi](dialog-errors-200x60.ansi)
- 120x40: [txt](dialog-errors-120x40.txt) · [png](dialog-errors-120x40.png) · [ansi](dialog-errors-120x40.ansi)
- 80x24: [txt](dialog-errors-80x24.txt) · [png](dialog-errors-80x24.png) · [ansi](dialog-errors-80x24.ansi)

## update-badge

a newer release in the header once no start has it: U updates

- 200x60: [txt](update-badge-200x60.txt) · [png](update-badge-200x60.png) · [ansi](update-badge-200x60.ansi)
- 120x40: [txt](update-badge-120x40.txt) · [png](update-badge-120x40.png) · [ansi](update-badge-120x40.ansi)
- 80x24: [txt](update-badge-80x24.txt) · [png](update-badge-80x24.png) · [ansi](update-badge-80x24.ansi)

## dialog-update

U on a newer release: its changes, breaking first, and the lanes the restart starts again

- 200x60: [txt](dialog-update-200x60.txt) · [png](dialog-update-200x60.png) · [ansi](dialog-update-200x60.ansi)
- 120x40: [txt](dialog-update-120x40.txt) · [png](dialog-update-120x40.png) · [ansi](dialog-update-120x40.ansi)
- 80x24: [txt](dialog-update-80x24.txt) · [png](dialog-update-80x24.png) · [ansi](dialog-update-80x24.ansi)

## daemon-older-protocol

the daemon runs a release on an older protocol: U updates, R restarts it

- 200x60: [txt](daemon-older-protocol-200x60.txt) · [png](daemon-older-protocol-200x60.png) · [ansi](daemon-older-protocol-200x60.ansi)
- 120x40: [txt](daemon-older-protocol-120x40.txt) · [png](daemon-older-protocol-120x40.png) · [ansi](daemon-older-protocol-120x40.ansi)
- 80x24: [txt](daemon-older-protocol-80x24.txt) · [png](daemon-older-protocol-80x24.png) · [ansi](daemon-older-protocol-80x24.ansi)

## dialog-setup

the setup prompt after the welcome: the CA is not trusted and a lane needs the hosts helper

- 200x60: [txt](dialog-setup-200x60.txt) · [png](dialog-setup-200x60.png) · [ansi](dialog-setup-200x60.ansi)
- 120x40: [txt](dialog-setup-120x40.txt) · [png](dialog-setup-120x40.png) · [ansi](dialog-setup-120x40.ansi)
- 80x24: [txt](dialog-setup-80x24.txt) · [png](dialog-setup-80x24.png) · [ansi](dialog-setup-80x24.ansi)

## menu

the Esc menu: banner over lane lines, version, options, highlights, help, quit

- 200x60: [txt](menu-200x60.txt) · [png](menu-200x60.png) · [ansi](menu-200x60.ansi)
- 120x40: [txt](menu-120x40.txt) · [png](menu-120x40.png) · [ansi](menu-120x40.ansi)
- 80x24: [txt](menu-80x24.txt) · [png](menu-80x24.png) · [ansi](menu-80x24.ansi)

## menu-light

the Esc menu in true color on a light background, quit selected

- 200x60: [txt](menu-light-200x60.txt) · [png](menu-light-200x60.png) · [ansi](menu-light-200x60.ansi)
- 120x40: [txt](menu-light-120x40.txt) · [png](menu-light-120x40.png) · [ansi](menu-light-120x40.ansi)
- 80x24: [txt](menu-light-80x24.txt) · [png](menu-light-80x24.png) · [ansi](menu-light-80x24.ansi)

## menu-ascii

the Esc menu with ASCII glyphs

- 200x60: [txt](menu-ascii-200x60.txt) · [png](menu-ascii-200x60.png) · [ansi](menu-ascii-200x60.ansi)
- 120x40: [txt](menu-ascii-120x40.txt) · [png](menu-ascii-120x40.png) · [ansi](menu-ascii-120x40.ansi)
- 80x24: [txt](menu-ascii-80x24.txt) · [png](menu-ascii-80x24.png) · [ansi](menu-ascii-80x24.ansi)

## options

options (Esc, o): the general tab, tui.theme with its values

- 200x60: [txt](options-200x60.txt) · [png](options-200x60.png) · [ansi](options-200x60.ansi)
- 120x40: [txt](options-120x40.txt) · [png](options-120x40.png) · [ansi](options-120x40.ansi)
- 80x24: [txt](options-80x24.txt) · [png](options-80x24.png) · [ansi](options-80x24.ansi)

## options-error

a typed value the config refuses: proxy.https_port equal to http_port

- 200x60: [txt](options-error-200x60.txt) · [png](options-error-200x60.png) · [ansi](options-error-200x60.ansi)
- 120x40: [txt](options-error-120x40.txt) · [png](options-error-120x40.png) · [ansi](options-error-120x40.ansi)
- 80x24: [txt](options-error-80x24.txt) · [png](options-error-80x24.png) · [ansi](options-error-80x24.ansi)

## options-relays

remote.relays typed as a list the config refuses: the relay that is not an http or https URL, in the config's words

- 200x60: [txt](options-relays-200x60.txt) · [png](options-relays-200x60.png) · [ansi](options-relays-200x60.ansi)
- 120x40: [txt](options-relays-120x40.txt) · [png](options-relays-120x40.png) · [ansi](options-relays-120x40.ansi)
- 80x24: [txt](options-relays-80x24.txt) · [png](options-relays-80x24.png) · [ansi](options-relays-80x24.ansi)

## options-remote

the remote tab of options (3): the remote.* keys, which connect boxes and pair machines

- 200x60: [txt](options-remote-200x60.txt) · [png](options-remote-200x60.png) · [ansi](options-remote-200x60.ansi)
- 120x40: [txt](options-remote-120x40.txt) · [png](options-remote-120x40.png) · [ansi](options-remote-120x40.ansi)
- 80x24: [txt](options-remote-80x24.txt) · [png](options-remote-80x24.png) · [ansi](options-remote-80x24.ansi)

## options-preview

tui.theme in edit mode (Enter, →): light previews before saving

- 200x60: [txt](options-preview-200x60.txt) · [png](options-preview-200x60.png) · [ansi](options-preview-200x60.ansi)
- 120x40: [txt](options-preview-120x40.txt) · [png](options-preview-120x40.png) · [ansi](options-preview-120x40.ansi)
- 80x24: [txt](options-preview-80x24.txt) · [png](options-preview-80x24.png) · [ansi](options-preview-80x24.ansi)

## options-unsaved

two changes kept with Enter and not saved yet: the count in the title, s or [save] writes them

- 200x60: [txt](options-unsaved-200x60.txt) · [png](options-unsaved-200x60.png) · [ansi](options-unsaved-200x60.ansi)
- 120x40: [txt](options-unsaved-120x40.txt) · [png](options-unsaved-120x40.png) · [ansi](options-unsaved-120x40.ansi)
- 80x24: [txt](options-unsaved-80x24.txt) · [png](options-unsaved-80x24.png) · [ansi](options-unsaved-80x24.ansi)

## options-discard

Esc with unsaved changes: save changes, discard or keep editing

- 200x60: [txt](options-discard-200x60.txt) · [png](options-discard-200x60.png) · [ansi](options-discard-200x60.ansi)
- 120x40: [txt](options-discard-120x40.txt) · [png](options-discard-120x40.png) · [ansi](options-discard-120x40.ansi)
- 80x24: [txt](options-discard-80x24.txt) · [png](options-discard-80x24.png) · [ansi](options-discard-80x24.ansi)

## options-restart

after s: what was saved and the daemon restart it needs, R to restart

- 200x60: [txt](options-restart-200x60.txt) · [png](options-restart-200x60.png) · [ansi](options-restart-200x60.ansi)
- 120x40: [txt](options-restart-120x40.txt) · [png](options-restart-120x40.png) · [ansi](options-restart-120x40.ansi)
- 80x24: [txt](options-restart-80x24.txt) · [png](options-restart-80x24.png) · [ansi](options-restart-80x24.ansi)

## options-editing

typing a duration on the storage tab (5, Enter)

- 200x60: [txt](options-editing-200x60.txt) · [png](options-editing-200x60.png) · [ansi](options-editing-200x60.ansi)
- 120x40: [txt](options-editing-120x40.txt) · [png](options-editing-120x40.png) · [ansi](options-editing-120x40.ansi)
- 80x24: [txt](options-editing-80x24.txt) · [png](options-editing-80x24.png) · [ansi](options-editing-80x24.ansi)

## menu-narrow

the Esc menu without room for the banner

- 56x16: [txt](menu-narrow-56x16.txt) · [png](menu-narrow-56x16.png) · [ansi](menu-narrow-56x16.ansi)

## whats-new-scrolled

release highlights from the Esc menu (l), scrolled to its end (G)

- 80x24: [txt](whats-new-scrolled-80x24.txt) · [png](whats-new-scrolled-80x24.png) · [ansi](whats-new-scrolled-80x24.ansi)

## small-terminal

below the minimum size

- 36x7: [txt](small-terminal-36x7.txt) · [png](small-terminal-36x7.png) · [ansi](small-terminal-36x7.ansi)
