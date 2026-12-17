# Command reference

```text
botmop [--repo DIR] [--plain] [--json] [COMMAND]
```

Run `botmop help <command>` for command-specific flags. Bare `botmop` opens a read-only browser in a capable terminal. Redirected output behaves like `scan`. Set `NO_COLOR` to suppress color or `--plain` to avoid cursor movement.

## Inventory and first cleanup

| Command | Result |
| --- | --- |
| `scan` | Linked worktrees ordered by estimated size |
| `plan` | Exact paths ready for review, waiting paths and protected counts |
| `plan --free 500MB` | A single-volume forecast and any shortfall |
| `explain <ID>` | Checkout path, branch, activity, sizes and reason codes |
| `init --preview` | Same read-only review as `plan` |
| `init` | Review groups, inspect paths and confirm a single cleanup |
| `init --when-quiet` | Also offer a 24-hour queue for waiting targets |

Repeat `--repo DIR` to select repositories. `scan`, `plan` and `init` accept the following options.

| Flag | Meaning |
| --- | --- |
| `--days N` | Minimum age in 24-hour periods, from 1 to 3650. Default 3. |
| `--kind build,vite,vitest` | Filter by type. `npm` and `browsers` also require `--downloads`. |
| `--path apps/web/dist` | Exact checkout-relative path. Repeat to select more. |
| `--downloads` | Assess installations that may need to be downloaded again. |

Worktree IDs start with `W`. An unambiguous prefix works. Receipt IDs start with `R` and rule IDs with `A`. Use exact receipt and rule IDs.

## Controls

| Command | Effect |
| --- | --- |
| `keep <ID>`, `unkeep <ID>` | Protect a checkout or remove its Botmop pin |
| `auto outputs --root DIR --path PATH` | Preview a permanent output cleanup rule |
| `auto merged --root DIR --prefix agent/ --base main` | Preview a GitHub merge rule |
| `auto disable <RULE_ID>` | Revoke a rule and freeze its pending retirements |
| `run` | Process all queued items and enabled rules once |
| `pause`, `resume` | Stop cleanup or restart observation |
| `status` | Inspect current rules, queue, pins and pending receipts |
| `history` | Inspect receipts and observed changes in free space |
| `restore <RECEIPT>` | Return staged files or recover a retired checkout |
| `launchd` | Print a macOS hourly job definition |
| `hook` | Consume one session lifecycle event on stdin |
| `completions zsh` | Generate completions for Zsh, Bash, Fish, PowerShell or Elvish |

Both rule previews require `--enable` and terminal approval to become active. `--repo` selects one repository for rule setup. The scheduler, pause switch and receipt history are global.

## Scripting

```sh
botmop scan --json | jq '.rows[] | {id, path: .tree.path, bytes: .usage.exclusive, reasons}'
botmop plan --json | jq '[.rows[].outputs[] | select(.reason == "ready")]'
```

Scan and plan reports use `schema: 1`. They include `scanned_at` in Unix seconds, `ready_bytes`, `waiting_bytes`, `estimated_bytes`, `allocated_bytes`, `unknown_bytes`, `warnings` and `rows`. Row usage separates `exclusive`, `unknown` and `shared_links`. A row can contain several outputs, each with a path, type, size and reason. Paths may be private.

Common reasons include `ready`, `recent`, `locked`, `local_changes`, `app_open`, `in_use`, `kept`, `unverified` and `activity_unavailable`. Treat unfamiliar codes as protected. Check warnings before assuming discovery was complete.

`--json` on `init` only prints the preview. An explicit `run --json` still processes approved actions. `status --json` and `history --json` return the full local journal with `version: 1`. Never use an edited report as a cleanup request.

The exit status is 0 for a completed report or run, including held items, 1 for an operational failure and 2 for invalid arguments. Inspect the per-target results even when a command succeeds.
