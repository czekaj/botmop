<picture>
  <source media="(prefers-reduced-motion: reduce)" srcset="docs/media/hero.png">
  <img src="docs/media/hero.gif" width="100%" alt="Botmop, an ASCII robot mopping the floor">
</picture>

# Disk cleanup for Codex and Claude Code

[![Checks on the main branch](https://github.com/czekaj/botmop/actions/workflows/ci.yml/badge.svg?branch=main)](https://github.com/czekaj/botmop/actions/workflows/ci.yml)
[![Latest release](https://img.shields.io/github/v/release/czekaj/botmop)](https://github.com/czekaj/botmop/releases)
[![MIT license](https://img.shields.io/github/license/czekaj/botmop)](LICENSE)

**[Botmop](https://botmop.dev/)** shows where Git worktrees use disk space on macOS and Linux. Remove finished worktrees in one batch or clear just the build files and caches. Your branches stay.

## Quick start

Install with Homebrew or [use Cargo](docs/first-run.md#install-with-cargo).

```sh
brew install czekaj/tap/botmop
```

Run `botmop` to start. The list updates as each worktree is checked.

| To do this | Press |
| --- | --- |
| [Compare projects](docs/first-run.md#compare-projects) by size and cleanup state | `p`, then Enter to focus on one |
| Sort by state, age or size | `s` |
| Filter, omit a worktree or inspect just one | `/`, Space or Enter |
| [Review finished worktrees](docs/first-run.md#remove-a-finished-worktree) | `w`, then `y` to remove the listed checkouts |
| [Clean folders](docs/first-run.md#choose-folders) and keep the checkout | `c` |
| [Clean up automatically](docs/automation.md#turn-on-automatic-cleanup) from now on | `a`, Enter, then `y` |

**Removing a whole worktree deletes builds, packages and caches marked with `CACHEDIR.TAG` for good.** Botmop [keeps a copy of other local files](docs/safety.md#local-files), such as `.env`, for 30 days or the time you choose. Before your first removal, [update any scheduled jobs and agent hooks](docs/safety.md#remove-a-worktree) to 0.3.4 or later.

## Demo

In this sample, Atlas uses 6 GB. Two finished worktrees account for 4.20 GB. Watch how to review just those two and back out with Esc.

<picture>
  <source media="(prefers-reduced-motion: reduce)" srcset="docs/media/worktrees.png">
  <img src="docs/media/botmop.gif" width="100%" alt="Botmop compares three projects, filters to Atlas and reviews two finished worktrees totaling 4.20 GB. Esc cancels the review.">
</picture>

[Play the video (MP4)](https://github.com/czekaj/botmop/raw/refs/heads/main/docs/media/botmop.mp4) · [Follow the illustrated guide](docs/first-run.md)

## What can I clean?

Botmop checks [Vite and VitePress builds, Swift package builds, Vite caches and Vitest caches](docs/safety.md#supported-outputs). Reinstallable npm and pnpm packages and Playwright browsers start unselected. Press `i` on the cleanup screen to add them, or start with `botmop --downloads`.

Botmop marks idle, clean worktrees **Finished** when Git confirms their changes reached the base, including a matching squash merge. Botmop uses your last fetch and rechecks the base before removal. Repeat scans reuse comparisons between unchanged commits.

Two copies of a file can share space on APFS. Botmop accounts for shared data in its [cleanup estimate](docs/safety.md#estimates) when macOS reports it.

You can clean existing worktrees on the first run, with Codex or Claude Code still open. Botmop skips worktrees with local changes, Git locks or open files.

For folders, choose [macOS Trash or permanent deletion](docs/first-run.md#choose-how-to-clean) when you confirm. Files in Trash still use space until you empty it. On Linux, cleaning generated files is always permanent.

## Can I automate it?

**Press `a`, choose your projects and say yes to one list.** From then on, Botmop checks every hour and removes Codex and Claude Code worktrees that are merged, unused and quiet for three days. It sets up its own background job and reads which chats are open from the records both agents keep. `botmop on` does the same from the command line. [See how it works](docs/automation.md#turn-on-automatic-cleanup).

`botmop clean --repo .` previews a scripted folder cleanup. Add `--yes` and an explicit method (`--delete` or macOS `--trash`) to apply it. This command never removes whole worktrees.

Use `botmop init` to [set a rule](docs/automation.md) for specific folders. Schedule checks on [macOS](docs/automation.md#schedule-on-macos) or [Linux](docs/automation.md#schedule-on-linux).

A separate [merged PR rule](docs/automation.md#merged-pull-requests) can remove the whole worktree while keeping the branch. Approve one for [Codex and Claude Code worktrees](docs/automation.md#finished-codex-and-claude-code-worktrees) to clear them after their work is merged, with [a pull request or on your computer](docs/automation.md#choose-how-you-merge). You have an hour to undo the move.

## Why not just an agent skill?

**I like my deletions deterministic.**

An agent can read `botmop scan --repo . --json` and explain where the space went. Botmop makes the cleanup decisions with repeatable checks. For example, if a build changes a file in `dist` after approval, Botmop skips that folder.

## Documentation

- [Command reference](docs/cli.md)
- [Safety and recovery](docs/safety.md)
- [Architecture](docs/architecture.md)
- [Contributing](CONTRIBUTING.md)
- [Security and checking a download](SECURITY.md)
- [MIT license](LICENSE)
