# Quick Start

Assemble the [building blocks](index.md#the-building-blocks) one at a time: a session, then a worktree, a sandbox, suggestions and the dashboard. Each step works without the next.

## Launch the TUI

```bash
aoe
```

`aoe` starts or reuses the local Daemon, which keeps running when you quit; `aoe serve --stop` stops it. If no Daemon can be reached or started, `aoe` exits with the error. If the connection drops later, or a Daemon left over from an upgrade shows as **Outdated**, the TUI says why and `r` retries. Startup and recovery are covered in [Starting the server](guides/web-dashboard.md#starting-the-server).

The first `aoe` opens a welcome screen that asks one thing: whether to work here or in the browser. Here, the new-session form opens next. The browser starts the dashboard and opens its [New Session form](guides/web/dashboard.md#first-run-onboarding) there. Answering or skipping on either surface ends first run on both.

| Key | Action |
|-----|--------|
| `n` | New session |
| `b` | New session from a saved project |
| `p` | Manage saved projects (on a project header, pins it instead) |
| `Enter` | [Live mode](guides/live-mode.md): type to the agent with the list still visible |
| `Tab` | Attach to the session's tmux pane |
| `d` | Delete a session |
| `t` | Toggle Agent / Terminal view |
| `T` | Attach to the session's paired terminal |
| `\|` | Split the preview: agent above its paired terminal |
| `D` | Open the [diff view](guides/diff-view.md) |
| `S` | Open [suggested sessions](guides/suggested-sessions.md) |
| `/` | Search sessions |
| `Ctrl+F` | Search past Claude and Pi sessions with `session-search`. Enter goes to the pane whose thread the hit is in; Alt+Enter reopens that exact conversation; Ctrl+P cycles the preview (exchange, thread, matches) |
| `F` (`Alt+F` in strict mode) | Filter sessions by status, agent and project |
| `F4` | Filter by session and project highlights |
| `L` | Highlight menu: color the session, clear colors from shown sessions, color `/` matches |
| `1`–`5` | Toggle the selected session's highlight: 1 red, 2 amber, 3 green, 4 purple, 5 teal; the same key again clears it |
| `F6` | Project context menu (project header selected) |
| `?` | Full keymap |
| `q` | Quit |
| `Ctrl+b d` | Detach from the tmux session |

These are the defaults. Setting **Open a Session with** to Tmux in Settings swaps `Enter` and `Tab`.

## Your first session

Press `n`, or run `aoe add /path/to/project`. The path starts on the current directory when it is in a git repo, otherwise on the last project you launched, and empty on a first run outside a repo: type or paste a folder, press `Ctrl+P` for recent projects (`Tab` there browses directories), or `Ctrl+T` for a scratch folder. A terminal session stays **Stopped** until you pass `--launch` or select it and press `Enter`. `Ctrl+b d` detaches back to the TUI (`Ctrl+b L` when aoe itself runs inside tmux), and `t` toggles to a paired shell for builds and git commands. To create sessions on another machine's Daemon, see `--daemon-url` in the [CLI reference](cli/reference.md).

A **project** is a saved path for starting sessions without retyping it: `aoe project add /path/to/repo`, or `p` then `a`, and `b` starts from it. A **group** is a label for sorting existing sessions, set from the rename dialog or with `aoe group move`. See [Multi-repo workspaces](guides/multi-repo-workspaces.md#the-project-registry) and the [sidebar groupings](guides/web/dashboard.md#sidebar-grouping-and-sort). In the TUI, `g` opens Group By and `o` the sort; `w` jumps to the next session that needs you.

## Highlight filters

![Selecting session and project highlights in the TUI](assets/tui-highlight-filters.gif)

Press `F4`, or choose **Filter session and project highlights** in the `Ctrl+K` command palette. Use arrows or Tab to move, and Space to toggle colors. Multiple colors in one selector match any of them; session and project selectors must both match. **All** means no restriction, and **None** means unhighlighted. Press `c` or activate **Clear both selectors** to reset the draft. Press `-` on a color to hide it: an **All** selector expands to every other color. Press `x` on a session color (or on **All session highlights**) to apply the draft and remove that color (or every color) from the sessions it shows, after a confirm. Enter applies and closes; Escape cancels the draft. Outside the editor, Escape clears active highlight filters before clearing a committed `/` search. The footer shows active selections. Filters are local to the current TUI, not saved preferences.

Press `L`, or right-click a session and open **Highlight ›**, for highlight operations. Inside it a color's initial colors the selected session (again clears it), `x` removes its highlight, and **Show only <color>** narrows `F4` to that color. **Clear <color> from shown** and **Clear all shown highlights** (`c`) act only on the sessions the current filters show, collapsed groups included, Archived and Trash excluded. After a committed `/` search, **Color search matches ›** (`m`) colors every match. Every bulk change shows its count and asks first. Submenus open in place; `←`, Backspace or Escape steps back. With a session selected, `1`–`5` toggle its highlight directly (1 red, 2 amber, 3 green, 4 purple, 5 teal); the same key again removes it.

Filtering removes nonmatching session rows in every grouping mode, including Archived. Trash remains reachable and is not filtered. Empty pinned projects remain only when their project highlight matches and no session highlight filter is selected. Clear filters before rearranging rows. `/` remains a separate fuzzy search within the filtered list.

While [live mode](guides/live-mode.md) captures keys, exit it before using `F4` or `F6`; filters never redirect the live input target.

In Project grouping (`g`), select a project header and press `F6`, or right-click it and open **Project highlight ›**, to assign or clear its highlight. Project aliases and highlights are shared with the web dashboard. If multiple repository paths share a TUI header label, that ambiguous header cannot set a highlight; use the web project's path-specific menu instead. Scratch and multi-repo buckets have their own shared highlights, not the colors of their constituent repositories.

Remote TUI sessions support the same `F4` filter editor and show session and project highlights fetched from the daemon. Changes refresh automatically; remote highlight assignment remains in the web dashboard. Remote Escape clears active filters first, then exits when no filter is active.

## Marks and bulk actions

Press Space on a Session to mark it, or Shift+Up and Shift+Down to mark rows as the cursor moves (PgUp and PgDn jump ten rows). Space on a Group header marks every Session in the Group, or unmarks them when all are already marked. Escape clears the Marked set. With Marks, `m` sends one message to all of them and `e` restarts all of them: the restart asks first, offers "Idle only" to leave busy and unknown Sessions running, and runs two at a time. `K`, or a right-click on a marked row, opens the bulk menu, which also lists the Sessions an action would skip and why. Marks clear when an action is submitted.

## Worktrees

```bash
aoe add . -w feat/my-feature -b
```

Each session gets its own branch and directory. In the TUI, enable Worktree under **More options** in the `n` dialog. Omit `-b` to attach to an existing branch. Deleting the session offers to remove worktrees AoE created. See [Worktrees](guides/worktrees.md).

## Sandboxes, agents and the structured view

```bash
aoe add --sandbox .              # run the agent in a container
aoe add -c opencode .            # use a different agent
aoe add --structured-view .      # turns and approvals instead of a terminal
```

See the [container sandbox guide](guides/sandbox.md), the [structured view](structured-view.md), and [Session resume](guides/session-resume.md) for picking up an earlier conversation.

## Suggested sessions

Ask any agent to "suggest up to three sessions worth starting next", or install a plugin such as GitHub's, and AoE lists the work it proposes. Start one with a single key, or turn on auto start for a plugin's suggestions. See [Suggested sessions](guides/suggested-sessions.md).

## The web dashboard

```bash
aoe serve                  # localhost only
aoe serve --remote         # reachable from your phone over HTTPS
```

`aoe serve` opens the dashboard in your browser, with the same sessions, live terminals and controls; with `--remote`, open the printed URL on your other device. See the [web dashboard guide](guides/web-dashboard.md).

## Next steps

- [Repo config & hooks](guides/repo-config.md): per-project settings
- [Configuration reference](guides/configuration.md): every setting
- [CLI reference](cli/reference.md): every command and flag
