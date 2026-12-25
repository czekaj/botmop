# Command reference

```text
botmop [--repo DIR] [--plain] [--no-motion] [--json] [COMMAND]
```

With no command, Botmop opens the worktree browser in a terminal and prints a scan when redirected. Use `botmop --days 7` to change the idle period. `botmop clean` is for scripts and never prompts.

## Worktree browser

| Key | Action |
| --- | --- |
| ↑ / ↓ | Move between worktrees |
| Enter | Open the selected worktree’s status card |
| ← / → | Move to another worktree’s card |
| `/` | Filter the list |
| `s` | Cycle through largest first, grouped by state, and oldest first, including during a scan |
| `p` | Compare all projects. Use ↑ / ↓ to see each breakdown. Enter filters the list to that repository. Esc returns without changing the list |
| Space | Omit a worktree from this selection or include it again |
| `c` | Review folders in the open worktree or, from the list, all checked rows in the filter except omitted worktrees |
| `w` | [Review finished worktrees](first-run.md#remove-a-finished-worktree) in the filtered list, or just the open card. Press `y` to remove the displayed batch. |
| `d` | Toggle detailed checks, sizes and commit history on the card |
| Esc / `q` | Go back or quit |

In Projects, each row shows the project’s share of the measured worktree space. Each segment is a cleanup state. Below the chart, the highlighted project’s breakdown shows the number of worktrees, size and share for each state. These are whole worktree sizes, including worktrees you omitted from cleanup. Unmeasured worktrees count as checking. Shared blocks count once. Space shared across states appears as Shared for that project. Space shared across projects appears beside the overall total. Press Esc in the list to clear a search, then the project filter.

**↑2** after a worktree’s name means two of its commits aren’t in the main branch. The mark appears whatever the cleanup status is. The card and the line below the list say whether only this computer has those commits or a branch on the remote has them, as of your last fetch.

The card shows the available actions and estimated savings. Press `d` for folder names, checks and commit messages. The list and removal check use the same base. A complete match after a squash or rebase counts even when the commit IDs differ. Unknown results stay out of the batch.

The interactive browser reuses Git comparisons from the last run when both commits match. Botmop keeps counts and merge results in `comparisons.json` beside the journal. A missing or unreadable cache just means another comparison. File changes, activity and the final removal check are always checked live.

Press `c` as soon as the rows you want have finished. New results stay outside the review. On the folder screen, Space toggles a row. Folders marked **Check contents** start unchecked and need individual selection. Press `i` to check npm and pnpm installations and Playwright browsers. Enter reviews the paths and method before anything moves.

Press `q` or Ctrl-C to quit. Botmop finishes the folder or worktree it is moving and leaves the rest in place. Closing the window does the same.

While Botmop cleans, a list shows each folder or worktree with its size, what happens to it now and what became of it. Use ↑ / ↓ to look through it.

Use `botmop --when-quiet` to include folders that have to wait for an app to quit. `--trash` or `--delete` sets the method for folder cleanup. You still review the selection and confirm.

The browser adapts to windows as small as 36 columns by 10 rows. In narrow windows a check mark identifies finished worktrees and the selected row’s status appears below the list. Wider windows show longer names and a status for each row. Use `--no-motion` for static progress, `NO_COLOR` for monochrome or `--plain` for scrollback.

Commands that take a while show the current step below your prompt, such as `Setting aside 3 of 8 · atlas / checkout · Comparing files 1.2 of 2.7 GB`. With `--plain` or `--no-motion`, they print a line for each worktree that is done instead. Both go to standard error and only to a terminal, so scripts, pipes and `--json` don't get them.

## Inventory and one-time cleanup

| Command | Result |
| --- | --- |
| `scan` | Linked worktrees by estimated size |
| `plan` | Eligible folders, folders that wait for an app to quit and the reasons other folders aren’t cleaned |
| `plan --free 500MB` | A forecast for one volume and any shortfall |
| `explain <ID>` | Path, branch, activity, sizes, reasons for skipping a worktree, its own commits and whether their changes were merged into the main branch |
| `clean` or `clean --preview` | Read-only report of the scripted cleanup |
| `clean --yes --repo DIR --trash` | Move verified outputs to macOS Trash without prompting |
| `clean --yes --repo DIR --delete` | Permanently delete verified outputs without prompting |
| `clean --when-quiet` | With `--yes` and a method, also [queue folders](first-run.md#finish-once-the-apps-quit) held by an open app for up to 24 hours |

An open agent app holds its worktrees during scripted cleanup. Use `--when-quiet` to queue eligible folders until it quits. Applying a scripted cleanup requires `--yes`, at least one `--repo` and an explicit method. `--preview` conflicts with `--yes`. An incomplete scan stops the run before any deletion and returns a nonzero exit status. With `--json`, the result includes `warnings`. This command never removes whole worktrees or folders that need individual review. If an approved folder fails the final check or removal, the command reports the result and exits with status 1.

Without `--repo`, Botmop checks the current repository, worktrees under `$CODEX_HOME/worktrees` (usually `~/.codex/worktrees`) and projects up to two levels under `~/dev` and your [project folders](#preferences-and-recovery). It scans linked worktrees for each repository, including siblings outside those directories. Repeat `--repo DIR` to limit the scan to specific repositories.

If Botmop can’t read a folder or repository, it skips it, prints a warning and scans the rest.

Put filters after the command. They also work directly on the browser. The commands that accept them are `scan`, `plan` and `clean`.

| Flag | Meaning |
| --- | --- |
| `--days N` | Minimum idle time in 24-hour periods, from 1 to 3650. Default 3. |
| `--kind build,vite,vitest` | Filter by output type. Also `swift`, `npm` (which covers pnpm installs) and `browsers`. |
| `--path apps/web/dist` | Match an exact path relative to each checkout. Repeat for more paths. |
| `--downloads` | Check supported npm and pnpm installations and Playwright browsers during the scan and select them from the start. Without it, they wait on the cleanup screen until you press `i`. An eligible `node_modules` folder replaces the caches inside it in the list. |

With `--json`, a worktree carries a `commits` object when its project has a main branch to compare with and Botmop could read the history. A worktree without the object has an unknown status, which is not the same as nothing missing.

| Field | Value |
| --- | --- |
| `ahead`, `behind` | How many commits the worktree has that the main branch lacks, and the reverse |
| `landed` | `"same"`, `"merged"` or `"missing"`. `null` when the worktree has no commits of its own, or when Botmop couldn’t tell. |
| `held` | Where commits that are missing from the main branch are. `{"remote": "origin/feature"}` names a branch on a remote that holds all of them as of your last fetch. `{"here": 2}` says that no such branch does, and that this computer has the only copy of that many: the commits that neither the main branch nor a fetched branch on a remote holds. A remote may hold the others. `null` when nothing is missing, or when Botmop couldn’t tell. |

## Preferences and recovery

| Command | Effect |
| --- | --- |
| `config deletion` | Choose a default and type `SAVE`. Add `--plain` to print the current default. |
| `config deletion trash` | Choose macOS Trash |
| `config deletion permanent` | Choose permanent deletion |
| `config folders` | List your project folders and suggest common ones that hold worktrees |
| `config folders ~/Code` | Include projects in `~/Code` in every scan. Add `--remove` to stop. |
| `config copies` | Show how long Botmop keeps the [local files of removed worktrees](safety.md#local-files). Change it with `--days 14`. |
| `config reports` | Send [scheduled cleanup reports](automation.md#get-reports-in-discord-or-fluxer) to a Discord or Fluxer channel. Add `--remove` to stop. |
| `keep <ID>` | Protect a worktree and cancel its queued cleanup |
| `unkeep <ID>` | Remove a Botmop pin |
| `clear-sessions <ID>` | Clear [sessions that crashed](rules.md#agent-sessions) without reporting their end |
| `history` | List receipts and the change in free space the disk reported |
| `restore <RECEIPT>` | [Recover files or a worktree](safety.md#recovery) and pin the checkout, also while a cleanup runs |
| `discard <RECEIPT>` | Permanently delete the folder an [interrupted cleanup](safety.md#finish-an-interrupted-cleanup) left behind, or the copy of a removed worktree’s [local files](safety.md#local-files) |

`--trash` and `--delete` apply only to the requested cleanup or rule. Existing rules and queued items keep the method you approved.

Worktree IDs start with `W`. A unique prefix works. Use full IDs for receipts (`R`) and rules (`A`).

## Automatic cleanup

| Command | Effect |
| --- | --- |
| `on` | List the Codex and Claude Code worktrees that go now, ask once and [turn on automatic cleanup](automation.md#turn-on-automatic-cleanup) for all your projects. Again, it repairs what stopped. |
| `on --project DIR` | Turn it on for one project, or add one later. Repeat `--project` for more. |
| `on --days 7` | Wait for more quiet days than three. You can change this later too. |
| `on --yes` | Say yes to the list without being asked. A script or a coding agent needs [your permission](automation.md#let-agents-and-scripts-turn-it-on). |
| `off` | Turn it off and put back what is set aside. This also removes the background job, unless [a rule or a queued folder](rules.md) still needs it. Never asks. |
| `off --everything` | Also delete Botmop’s rules, settings, history and copies of local files. Type `DELETE` to confirm. |
| `status` | See whether it works, when it last ran, what it removed and what waits. Fails when automatic cleanup does. |
| `config scripts` | Show whether agents and scripts may turn it on. `allow` lets them and `deny` takes that back. |

`on` and `off` do the same as the screens behind `a` in `botmop`.

## Rules and scheduling

| Command | Effect |
| --- | --- |
| `init` | [Set up one rule](rules.md) for the current repository or `--repo DIR` |
| `init --preview` | List detected worktree directories and existing rules |
| `auto outputs --root DIR --path PATH` | Preview a generated-file rule |
| `auto merged --root DIR --prefix agent/ --base main` | Preview a GitHub merge rule |
| `auto merged --local …` | Preview one for [merges on this computer](rules.md#merges-on-this-computer), without pull requests |
| `auto merged --agents --any-branch --days 3 …` | Preview one for [Codex and Claude Code worktrees](rules.md#finished-codex-and-claude-code-worktrees) on every branch. Use `--prefix` to cover only some. |
| `auto merged --copy-ignored …` | Preview one that [copies other ignored files](rules.md#copy-other-ignored-files) and then removes them with the worktree |
| `auto disable <RULE_ID>` | Revoke a rule and hold its staged worktrees |
| `status` | See rules, queued folders, pins and pending receipts, next to [automatic cleanup](#automatic-cleanup) |
| `run` | Process all queued folders and enabled rules once |
| `pause` | Cancel the queue, hold staged worktrees and pause cleanup |
| `resume` | Restart observation for enabled rules |
| `launchd` | Print an [hourly macOS job](rules.md#schedule-on-macos) |
| `systemd service`, `systemd timer` | Print the units for an [hourly Linux job](rules.md#schedule-on-linux) |
| `hook` | Read a [session event](rules.md#agent-sessions) from standard input |

To activate an `auto outputs` or `auto merged` rule, use `--enable` and confirm in a terminal. Rule setup accepts a single repository. Scheduling, pause and history apply across repositories.

## Scripting

```sh
botmop scan --json | jq '.rows[] | {id, path: .tree.path, bytes: (.usage.exclusive + .usage.unknown), reasons}'
botmop plan --json | jq '[.rows[].outputs[] | select(.reason == "ready")]'
```

`clean --json` previews. With `--yes`, a repository and a method, it applies the cleanup and returns `events`. `run --json` processes approved rules and queued work. Botmop never takes a saved report as permission.

- `scan` and `plan` use `schema: 1`. Reports include `scanned_at` in Unix seconds, `ready_bytes`, `waiting_bytes`, `estimated_bytes`, `allocated_bytes`, `unknown_bytes`, `warnings`, `notes` and `rows`. A warning stops `clean --yes`. A note names something to check yourself, such as [chats Botmop can’t read](safety.md#chats).
- Each row separates `exclusive`, `unknown`, `shared_links` and `shared_copies` in `usage`. `shared_copies` is the space that files share with other full copies on APFS. The report’s totals count it when every copy can be cleaned. Each output has a path, type, size and reason. `other_bytes` is the space outside the folders Botmop cleans, and `other_folders` lists the largest folders at the top of the worktree in that space, each with its `path`, its `bytes` and `ignored`. `ignored` is true only when Git said that it ignores the folder. It is false when Git doesn’t, and also when Botmop couldn’t ask, such as when Git failed or took too long. Check `warnings` for incomplete scans.
- `clean` adds `method`. Values are `trash`, `permanent` or `null` if you haven’t specified a method. `config deletion --json` reports `default_method`. `config folders --json` reports `folders` and `suggested`.
- `status --json` and `history --json` return the full local journal. Expect `version: 1` until the first interactive worktree removal, or the first scheduled removal under a rule for [merges on this computer](rules.md#merges-on-this-computer), records its intent, then `version: 2`. In version 2, a worktree receipt’s `retirement` can also have a null `grant` and an `evidence` object with `base`, `tip` and `days`. Update JSON readers to handle both forms. `status` adds `last_check` with the time (`at`), `failure` and `events` of the last `botmop run`, or `null` before the first one. It also adds `copies` with the `days` Botmop keeps local files. `kept` has one entry for each copy Botmop can read, with its `receipt`, time (`at`), number of `files` and `bytes`. It isn’t a list of removals: a removed worktree with nothing to copy has no entry, and a removal that stopped after its copy can have one. `unreadable` lists the receipts whose copy Botmop can’t read, and `unfinished` lists copies that stopped before Botmop wrote their record. `config copies --json` reports the same. Reports and journals can contain private paths.
- `status --json` also has `automatic`. It is `{"on": false}` while automatic cleanup is off. When it’s on, times are in Unix seconds:

  | Field | Meaning |
  | --- | --- |
  | `since`, `by` | When it was turned on, and the agent or script that did it. `by` is `null` when a person did. |
  | `days`, `projects` | The quiet days it waits for and the repositories it covers |
  | `last_run`, `next_run` | The last check, or `null` before the first one, and the next one, or `null` while the background job doesn’t run |
  | `problem` | What is wrong in words, or `null`. The command then also exits with code `1`. |
  | `removed`, `removed_bytes` | How many worktrees it has removed, and their size |
  | `set_aside` | Worktrees in their undo time, each with its `receipt`, `path`, `bytes`, the time it goes (`deleted_at`) and the installs in it with files that [Botmop couldn’t confirm](safety.md#unconfirmed-files) (`unconfirmed`) |
  | `partly_back` | Worktrees that [came back without all of their local files](safety.md#stopped-removal), each with its `receipt` and `path` |
  | `waiting` | Worktrees that stay, each with its `path`, `project`, `branch`, reason `code` and `reason` in words |

- `on --json` never asks. It reports `schema: 1`, `on`, whether this command `changed` anything, `days`, `projects`, `goes`, `waiting` and `problems`. `replaces` has the IDs of the [older rules](automation.md#move-over-from-rules-and-session-hooks) it stands in for, and `hooks` the settings files with old hooks, each with its `path`, the `lines` and whether a yes `removes` them. What a yes couldn’t remove after all is in `notes`. Without `--yes` it removes nothing that you haven’t approved: it lists, saves a longer wait from `--days`, and repairs cleanup that is on but needs a look. After it turned cleanup on, `cron` has the line to add with `crontab -e`, or `null`, and `notes` what is left for you to do. `off --json` reports `on`, how many worktrees it `put_back`, `held` with what couldn’t go back or is missing, `cron` with the line to delete with `crontab -e`, or `null`, and `notes`.

Only `ready` means a folder can be cleaned now. Other reasons include `recent`, `locked`, `local_changes`, `app_open`, `chat_open`, `in_use`, `kept`, `unverified` and `activity_unavailable`. Treat unknown codes as not cleanable.

Exit code `0` means the command completed, even if Botmop skipped some items. Check individual results. Code `1` means an operational failure and `2` means invalid arguments.

## Shell completions

`botmop completions zsh` prints a completion script. Other shells include `bash`, `fish`, `powershell` and `elvish`.
