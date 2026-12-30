---
name: hc-tui
description: "Use when working in hc-tui and the user asks to coordinate or advance tasks across agents, tabs, workspaces, machines, or HC_SESSIONs; open another agent with a specific CLI or model in a new tab or split; arrange worker popups or worktrees; locate an hc terminal; or change hc-tui config or keys."
---

# hc-tui: how the person sees your terminals

hc-tui is a terminal client for `hc`. It renders what `hc` runs and has no
control CLI for agents. Read `hc --skill` before running any `hc` command:
the installed `hc` binary is the authority for commands, flags, templates,
messaging, waits, and recovery; this manual covers how hc-tui arranges,
names, displays, and coordinates terminals across tabs, workspaces, machines,
and sessions. The desktop window has its own manual (`herdr-app --skill`).
Your address is `$HC_TERMINAL_ID`. `hc-tui --skill` prints the copy that
matches the installed binary.

A *space* (workspace) groups terminals under one workspace identity. A *tab*
is one `herdr.tab` identity inside that space. Multiple terminals sharing the
same space and tab appear as *panes* side by side.

## Safe commands

Inspect with `hc ls`, `hc get <t>`, and `hc machine ls`. From `hc-tui`, run
only `--version`, `--help`, and `--skill`.
Bare `hc-tui` takes over the terminal and waits for a person; inside an hc
terminal it stops with `nesting is blocked`. Never stop, restart, or upgrade
the person's `hc` core or `hc-tui` unless asked.

## Choose where the agent appears

Match existing vs new placement to what the person asked for:

| Person's intent | Placement |
|---|---|
| Continue or coordinate with an existing agent ("check on / ask / drive that tab or agent") | Reuse the existing terminal address (`tN` or `machine/tN`); inspect status/screen first and never kill or relabel it. |
| Background helper or quick review ("check this for me") | Default child worker: no `herdr.space` label; appears nested under your agent row and opens in a popup, keeping the tab bar clean. |
| New tab in the same workspace ("open a new tab with CLI X / model Y to discuss or develop") | Same workspace identity + a new readable `herdr.tab=<name>` (see below). |
| New tab or split in *another* existing workspace | Copy the target workspace's `herdr.space` (or fallback `cwd`) from a terminal already in that workspace, plus a new or matching `herdr.tab`. |
| Side by side in the current tab ("put it beside me") | Same workspace identity + the caller's existing `herdr.tab` value (auto-split; exact split direction and ratio are layout-managed). |

## Locate and coordinate existing agents

Before launching a new terminal when a task spans tabs, workspaces, machines,
or sessions, inspect what is already running:

```sh
hc machine ls
hc ls --json            # or: hc ls --table
hc get --json <addr>
```

- **Match targets accurately:** use `hc ls --json` to match by `address`,
  `name`, `labels["herdr.space"]`, `labels["herdr.tab"]`, `cwd`, `repository`,
  `agent`, and `status`. When the person has `[ui] show_terminal_id = true`
  and gives a short ID from chrome (such as `t3p`), combine it with the
  sidebar machine heading (`<machine>/t3p`) if the workspace is remote.
- **Check state before typing:** run `hc get --json <addr>` and
  `hc read --lines <n> <addr>` first so you see the peer's current context and
  status (`idle`, `working`, `done`, `blocked`, `error`, plus
  `waiting_for_person`).
  - Use `hc send --if idle <addr> "..."` when you must not interrupt an active
    turn.
  - If `waiting_for_person` is `true`, a person is actively drafting in that
    pane — do not override or rush it; wait or report back.
  - If the peer is `blocked`, read the prompt and hand it off to the person
    instead of using `--force`.
- **Ownership boundary:** an existing peer terminal you did not start is not
  your child. It does not participate in `hc wait --children`; track it by
  explicit `hc wait <addr>`, and **never** `hc kill`, `hc rm`, or relabel its
  `herdr.space`/`herdr.tab` unless explicitly asked.
- **Cross-workspace handoff contract:** peers in different workspaces only see
  their own repository/cwd by default. Always pass exact absolute paths,
  branch names or commit SHAs, explicit read-only vs edit boundaries, and
  where to write any output artifact.

## Open an agent in a workspace

First inspect your own terminal (for the current workspace) or a terminal
already inside the target workspace (for another workspace) to learn its exact
workspace identity and working directory:

```sh
hc get --json "$HC_TERMINAL_ID"    # same workspace
hc get --json "<peer-addr>"        # another existing workspace
```

hc-tui resolves workspace membership in this order:

1. The read-only `herdr-app` document, if the person also runs `herdr-app`.
2. Worker hiding: a live child with a `parent` and no `herdr.space` label gets
   no tab and attaches to its parent's space as a popup worker.
3. The `herdr.space` label.
4. Repository checkout identity (on cores with `repository_facts`), else
   machine plus launch `cwd` (displayed as the folder's basename).

### When the target workspace has a `herdr.space` label (primary path)

Copy the reference terminal's `herdr.space` value **verbatim** — whether it is
a readable name (`team`), a 32-hex opaque id, or a `herdr-app` `sp…` id — and
pick a new, unused readable `herdr.tab=<tab>` name (or reuse its `herdr.tab`
to split side by side):

```sh
hc run --bg --json --name "$name" --cwd "$cwd" \
  --label "herdr.space=$space" \
  --label "herdr.tab=$tab" \
  --outlive-parent <template-or-cli> "<task>"
```

- Never replace a 32-hex or `sp…` `herdr.space` id with a folder basename, or
  hc-tui will create a second space with the same display name.
- Even when a space comes from `herdr-app`, a live terminal carrying the same
  `herdr.space` id joins that space in hc-tui (though `hc run` does not write
  to `herdr-app`'s desktop document, and an explicit `herdr-app` placement
  overrides a conflicting label).
- Leaving `herdr.tab` unset is a distinct identity from `herdr.tab=default`.
  Readable `herdr.tab` values become the tab title unless the person renamed
  the tab; 32-hex and `tb`+32-hex values are opaque identities.

### When the target workspace has no `herdr.space` label (fallback space)

Do **not** assume an unlabeled terminal is a plain folder space: it may be
placed by `herdr-app` or be a hidden worker itself. For a true fallback space:

- Setting only `herdr.tab` does **not** bypass worker hiding (`herdr.space` is
  what opts out of worker hiding).
- Setting `herdr.space` only on the child splits it into a second space.
- Do **not** relabel an existing terminal with `hc label`: native space
  promotion migrates all members and saved layout atomically via CAS, which
  manual labels cannot reproduce.

To open a separate tab in the same fallback space safely, start it with
`--no-parent` and the exact same launch `cwd` (or checkout) reported in
`hc get --json`:

```sh
hc run --bg --json --no-parent --name "$name" \
  --cwd "$cwd" --label "herdr.tab=$tab" \
  <template-or-cli> "<task>"
```

Prefer the reference terminal's JSON `cwd` (or repository root) over an
arbitrary shell `$PWD`, then wait and communicate by the returned terminal
address instead of `hc wait --children`. If you need parent-child tracking in
your own fallback space instead, start a default hidden worker and let the
person click `↗ keep` in its popup.

## Across machines

Workspace identity is scoped per machine: identical labels or paths on two
machines never merge. When advancing work on a remote machine:

1. **Check connectivity first:** run `hc machine ls` before launching or
   sending. If the machine is `needs_login`, `offline`, or `unreachable`,
   report that state to the person instead of retrying blindly.
2. **Qualify every command:** pass `--on "$machine"` with an absolute path on
   that machine to `hc run`, `hc ls`, `hc exec`, and `hc file`; copy
   `herdr.space`/`herdr.tab` labels from a terminal on that machine; and keep
   the full `<machine>/<tN>` address for every later `get`, `send`, `wait`,
   `read`, `put`, `kill`, `rm`, and focus request.
3. **Do not tell a remote agent to `hc send` your local `$HC_TERMINAL_ID`:**
   a remote core only knows its own local terminal ids, so bare
   `hc send t7 ...` on a remote host cannot reach your local terminal. Drive
   remote peers from your side with `hc wait <machine/tN>` and
   `hc read --lines <n> <machine/tN>` (only ask a remote peer to push back via
   `hc send` if an explicit cross-machine `reach` address is known to work).
4. **Bridge filesystem and environment boundaries:** your local file tools
   cannot read or write remote paths. Transfer files, diffs, or reports with
   `hc put <machine/tN> <local-file>`, `hc file read/write/edit --on "$machine"`,
   `hc exec --on "$machine"`, or `hc stream --on "$machine"`. Also note that
   `hc run --on "$machine"` uses the remote core's environment — it does not
   inherit your local shell's proxy, `PATH`, or tool env vars; set required
   env explicitly on the remote command when needed.

## Across sessions (`HC_SESSION`)

Each `hc` core and each `hc-tui` instance attaches to one session (`$HC_SESSION`,
default `default`, or `$HC_SOCKET`). Terminals in different sessions are
completely isolated:

- To inspect or drive another local session, prefix commands with
  `HC_SESSION=<name> hc ...` (for example `HC_SESSION=work hc ls --table`).
  Do not pass `--session` to `hc` (`--session` is an `hc-tui` flag).
- A terminal in another session cannot inherit your `$HC_TERMINAL_ID` as its
  parent and cannot send `<hc from=...>` child notes back to you (because
  `$HC_TERMINAL_SOCKET` differs). Track it by explicit address (`tN` or
  `machine/tN`) and drive turns with `HC_SESSION=<name> hc wait <addr>`,
  `send`, and `read`.
- Changes in another session will not appear in an `hc-tui` window attached to
  your current session; tell the person which session holds the terminal if
  they need to view or unblock it.

## Lifetime and handoff

| Launch flags | Survives caller exit | `hc wait --children` | hc-tui display |
|---|---|---|---|
| Default (`--parent` implicit, no `herdr.space`) | No | Yes | Nested worker row + popup |
| Default + `herdr.space` | No | Yes | Normal tab or pane |
| Default + `herdr.space` + `--outlive-parent` | Yes | Yes | Normal tab or pane |
| `--no-parent` (or cross-session launch) | Yes | No | Normal fallback tab or pane |

hc-tui nests agent rows only for hidden popup workers; a child with
`herdr.space` stays a normal top-level tab while still participating in core
`hc wait --children`. Use `--outlive-parent` when opening a tab the person may
keep using after you finish; omit it for disposable helpers you clean up
yourself. (`--keep` recovers a dead program into a shell and is independent of
parent lifetime.)

## Advance tasks across one or multiple agents

Follow `hc --skill` for exact command flags and recovery; keep this contract
for multi-turn and multi-agent work in hc-tui:

1. **Choose or reuse the agent:** reuse an existing peer when the person
   points to one or an active tab already owns that task. When launching a new
   agent, check `hc templates` first and use a template only if its CLI and
   model match; otherwise launch the requested CLI directly in interactive
   mode (never one-shot print modes).
2. **Launch cleanly:** always pass `--bg`, a unique `--name`, exact `--cwd`,
   and clear scope (read-only for discussion/review; explicit file boundaries
   for development). Pass your `$HC_TERMINAL_ID` for report-back only to
   same-session, same-machine children; for remote or cross-session peers,
   collect results with `hc wait` + `hc read` (or `hc file read --on`).
3. **Verify readiness:** check `first_message.sent` on template launches, or
   wait until ready (`hc wait <t>`, `hc get <t>`, `hc read <t>`) before sending
   a prompt so startup sign-in checks or trust dialogs do not drop it.
4. **Drive turns and parallel work:**
   - Reuse the same terminal with `hc send --wait <addr>` (or `hc send` +
     `hc wait <addr>`) followed by `hc read --lines <n> <addr>`. On timeout or
     uncertain delivery, read before retrying; for long reports, ask the peer
     to write a file on its machine and return the path (then read locally or
     via `hc file read --on <machine>`).
   - When coordinating multiple spawned children in the same session, launch
     all independent tasks first and collect them incrementally with
     `hc wait --children any` (one wait per tool call; never sleep/poll).
   - When coordinating non-child peers (existing tabs, `--no-parent`, or
     cross-session terminals), check status with `hc ls --json` / `hc get` and
     await active addresses explicitly with `hc wait <addr>`.
5. **Hand off `blocked` to the person:** if any peer enters `blocked`
   (approval or question) or `error`, inspect `hc read <addr>` and report its
   exact machine, session (if non-default), address, and prompt to the person
   along with the progress of sibling peers. Sidebar visibility does not
   replace telling the person; never bypass approvals with `--force` unless
   explicitly instructed.
6. **Finish cleanly:** kill and remove only temporary helpers you created
   after acceptance; leave existing peers and user-requested tabs alive and
   report their machine, session (if non-default), address, tab name, and
   current status.

`hc get` confirms terminal labels and state, not final UI layout (which also
depends on `herdr-app` and saved layout documents).

## Focus and layout ownership

Layout belongs to the person: never edit the `hc-tui` or `herdr-app` documents
directly, and change placement only through labels (`herdr.title=<text>` sets
the pane title; `herdr.seen=<n>` is written by hc-tui only).

Do **not** move the person's focus unless they explicitly asked to switch to a
terminal. External focus requests use the connected core's `hc-tui-focus`
document (`docs/layout.md`): each request needs a fresh `id`, applies to every
connected hc-tui viewer on that session, and is dropped while locked or
covered by an overlay. Prefer targeting an exact terminal address
(`{"terminal": "t7"}` or `{"machine": "host-a", "terminal": "t7"}`), or
`{"machine": "host-a", "space": "app", "tab": "tests"}` when switching across
machines or workspaces.

## Give each agent a worktree

`hc` has no worktree commands. `hc exec` runs git, and `hc run --cwd` starts
the agent in the checkout. Use one space per task, named after it, and each
worktree nests under its repository with its branch:

```sh
hc exec git -C /path/to/app worktree add -b task-a /home/user/.herdr/worktrees/app/task-a
hc run --bg --name task-a --cwd /home/user/.herdr/worktrees/app/task-a \
  --label herdr.space=task-a --label herdr.tab=main <agent> "<task>"
```

Put the checkout where `Ctrl+B G` puts it: `<root>/<repo>/<slug>`.
- `<root>` is `[worktrees] directory` in the Herdr config, default
  `~/.herdr/worktrees`.
- `<repo>` is the repository's folder name.
- `<slug>` is the branch lowercased, each run of other characters becoming one
  `-` (`worktree/Fix Bug` is `worktree-fix-bug`).

`herdr-app` keeps case, `.` and `_` in that name. Name branches with lowercase
letters, digits, `-` and `/`, and both clients pick the same path.

Pass an absolute path inside the home of the machine that holds the checkout
(and add `--on "$machine"` to both `hc exec` and `hc run` for a remote
worktree). `hc exec` runs no shell, so a `~` from the config stays literal and
git creates a folder named `~`. Keep the checkout outside the repository.
Confirm with `git worktree list` and `hc get task-a`.

After the person accepts the work, stop and remove the agents' terminals as
`hc --skill` describes. Then run `git worktree remove <path>` and
`git branch -d <branch>`. Git refuses a dirty checkout and an unmerged branch;
ask the person before forcing either. A done agent stays in the sidebar until
you kill and remove it.

## Change the config

hc-tui reads the Herdr config: `~/.config/herdr/config.toml`, or the file in
`$HERDR_CONFIG_PATH`. Edit only the asked setting, then tell the person to
press `Ctrl+B Shift+R`. A broken section keeps its old value and the client
reports it. `hc-tui --help` lists the default keys; `Ctrl+B ?` shows the
person's own.

A custom command bound in that config runs with `HERDR_ENV=1` and describes
the focused terminal in `HC_FOCUSED_TERMINAL`, `HC_FOCUSED_MACHINE`,
`HC_FOCUSED_SPACE`, and `HC_FOCUSED_TAB`. Pass them to `hc` as addresses.
