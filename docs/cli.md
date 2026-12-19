# Command reference

```text
botmop [--repo DIR] [--plain] [--no-motion] [--json] [COMMAND]
```

Run `botmop help <command>` for flags. With no command, Botmop opens the worktree browser in a terminal and prints a scan when redirected. `botmop clean` opens the same browser with the [filters](#inventory-and-one-time-cleanup) you give it.

## Worktree browser

| Key | Action |
| --- | --- |
| ↑ / ↓ | Move between worktrees |
| Enter | Open the selected worktree’s status card |
| ← / → | Move to another worktree’s card |
| `/` | Filter the list |
| `s` | Sort by size or age |
| Space | Omit a worktree from this selection or include it again |
| `c` | Review eligible folders in the filtered list, excluding omitted worktrees |
| Esc / `q` | Go back or quit |

**↑2** after a worktree’s name means two of its commits aren’t in the main branch. The mark appears whatever the cleanup status is. The card and the panel under the list say whether only this computer has those commits or a branch on the remote has them, as of your last fetch.

The status card says whether the worktree can be cleaned now, has to wait or stays as it is, and shows each check behind that answer. It lists the build and package folders with their sizes and the reason for each one Botmop leaves in place. Under **Other files** it names the largest folders outside them, such as a build folder of a kind Botmop doesn’t clean. It ends with the messages of the worktree’s own commits. When Botmop can tell, a line above the commits says whether the same changes were merged into the project’s main branch, for example as a squash, or that it didn’t find them there. A commit on the main branch counts as a squash of the worktree’s changes when it makes the same edits, to the letter, at the same lines. The same goes for the copy of each commit that a rebase or a cherry-pick leaves there. When the main branch moved or rewrote those lines first, Botmop says it couldn’t tell. Botmop compares with the remote’s main branch as you last fetched it. It compares with your local main branch instead when the project has no remote one, or when the local one already holds more of the worktree’s commits. It looks for at most five seconds.

The list opens as soon as Botmop has found your worktrees. Each row shows its size and status when that worktree’s check ends, and `c` becomes available after the last one. On the cleanup screen, `i` checks the npm packages and Playwright browsers Botmop found and adds the ones that pass. Press `q` or Ctrl-C to quit at any time, including while Botmop is still looking.

While Botmop cleans, the screen names the folder it is on and counts them. Press `q` or Ctrl-C to stop. Botmop finishes a folder it has already moved and leaves the others as they were. The summary says how many it left.

The browser needs at least 48 columns and 14 rows. Use `--no-motion` for static progress, `NO_COLOR` for monochrome or `--plain` for scrollback.

## Inventory and one-time cleanup

| Command | Result |
| --- | --- |
| `scan` | Linked worktrees by estimated size |
| `plan` | Eligible folders, folders that wait for an app to quit and the reasons other folders aren’t cleaned |
| `plan --free 500MB` | A forecast for one volume and any shortfall |
| `explain <ID>` | Path, branch, activity, sizes, reasons for skipping a worktree, its own commits and whether their changes were merged into the main branch |
| `clean --preview` | Read-only report with the selected cleanup method |
| `clean` | Open the worktree browser with the filters below, then [select folders and confirm once](first-run.md#choose-folders) |
| `clean --trash` | Move the selected folders to macOS Trash. Unavailable on Linux. |
| `clean --delete` | Delete the selected folders permanently |
| `clean --when-quiet` | On Linux, also [queue folders](first-run.md#finish-once-the-apps-quit) held by an app that hides its open files, for up to 24 hours |

Without `--repo`, Botmop checks the current repository, worktrees under `$CODEX_HOME/worktrees` (usually `~/.codex/worktrees`) and projects up to two levels under `~/dev` and your [project folders](#preferences-and-recovery). It scans linked worktrees for each repository, including siblings outside those directories. Repeat `--repo DIR` to limit the scan to specific repositories.

If Botmop can’t read a folder or repository, it skips it, prints a warning and scans the rest.

These filters apply to `scan`, `plan` and `clean`.

| Flag | Meaning |
| --- | --- |
| `--days N` | Minimum idle time in 24-hour periods, from 1 to 3650. Default 3. |
| `--kind build,vite,vitest` | Filter by output type. Also `swift`, `npm` and `browsers`. |
| `--path apps/web/dist` | Match an exact path relative to each checkout. Repeat for more paths. |
| `--downloads` | Check supported npm installations and Playwright browsers during the scan and select them from the start. Without it, they wait on the cleanup screen until you press `i`. An eligible `node_modules` folder replaces the caches inside it in the list. |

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
| `config reports` | Send [scheduled cleanup reports](automation.md#get-reports-in-discord-or-fluxer) to a Discord or Fluxer channel. Add `--remove` to stop. |
| `keep <ID>` | Protect a worktree and cancel its queued cleanup |
| `unkeep <ID>` | Remove a Botmop pin |
| `clear-sessions <ID>` | Clear [sessions that crashed](automation.md#agent-sessions) without reporting their end |
| `history` | List receipts and the change in free space the disk reported |
| `restore <RECEIPT>` | [Recover files or a worktree](safety.md#recovery) and pin the checkout |
| `discard <RECEIPT>` | Permanently delete the folder an [interrupted cleanup](safety.md#finish-an-interrupted-cleanup) left behind |

`--trash` and `--delete` apply only to the requested cleanup or rule. Existing rules and queued items keep the method you approved.

Worktree IDs start with `W`. A unique prefix works. Use full IDs for receipts (`R`) and rules (`A`).

## Automation

| Command | Effect |
| --- | --- |
| `init` | [Set up one rule](automation.md) for the current repository or `--repo DIR` |
| `init --preview` | List detected worktree directories and existing rules |
| `auto outputs --root DIR --path PATH` | Preview a generated-file rule |
| `auto merged --root DIR --prefix agent/ --base main` | Preview a GitHub merge rule |
| `auto disable <RULE_ID>` | Revoke a rule and hold its staged worktrees |
| `status` | See the last run and any failure, rules, queued folders, pins and pending receipts |
| `run` | Process all queued folders and enabled rules once |
| `pause` | Cancel the queue, hold staged worktrees and pause cleanup |
| `resume` | Restart observation for enabled rules |
| `launchd` | Print an [hourly macOS job](automation.md#schedule-on-macos) |
| `systemd service`, `systemd timer` | Print the units for an [hourly Linux job](automation.md#schedule-on-linux) |
| `hook` | Read a [session event](automation.md#agent-sessions) from standard input |

To activate an `auto outputs` or `auto merged` rule, use `--enable` and confirm in a terminal. Rule setup accepts a single repository. Scheduling, pause and history apply across repositories.

## Scripting

```sh
botmop scan --json | jq '.rows[] | {id, path: .tree.path, bytes: (.usage.exclusive + .usage.unknown), reasons}'
botmop plan --json | jq '[.rows[].outputs[] | select(.reason == "ready")]'
```

**`clean --json` only previews. `run --json` executes approved actions.** A cleanup approval requires a terminal. Botmop doesn’t accept a saved report as authorization.

- `scan` and `plan` use `schema: 1`. Reports include `scanned_at` in Unix seconds, `ready_bytes`, `waiting_bytes`, `estimated_bytes`, `allocated_bytes`, `unknown_bytes`, `warnings` and `rows`.
- Each row separates `exclusive`, `unknown`, `shared_links` and `shared_copies` in `usage`. `shared_copies` is the space that files share with other full copies on APFS. The report’s totals count it when every copy can be cleaned. Each output has a path, type, size and reason. `other_bytes` is the space outside the folders Botmop cleans, and `other_folders` lists the largest folders at the top of the worktree in that space, each with its `path`, its `bytes` and whether Git ignores it (`ignored`). Check `warnings` for incomplete scans.
- `clean` adds `method`. Values are `trash`, `permanent` or `null` if you haven’t specified a method. `config deletion --json` reports `default_method`. `config folders --json` reports `folders` and `suggested`.
- `status --json` and `history --json` return the full local journal (`version: 1`). `status` adds `last_check` with the time (`at`), `failure` and `events` of the last `botmop run`, or `null` before the first one. Reports and journals can contain private paths.

Only `ready` means a folder can be cleaned now. Other reasons include `recent`, `locked`, `local_changes`, `app_open`, `in_use`, `kept`, `unverified` and `activity_unavailable`. Treat unknown codes as not cleanable.

Exit code `0` means the command completed, even if Botmop skipped some items. Check individual results. Code `1` means an operational failure and `2` means invalid arguments.

## Shell completions

`botmop completions zsh` prints a completion script. Other shells include `bash`, `fish`, `powershell` and `elvish`.
