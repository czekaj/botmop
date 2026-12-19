<picture>
  <source media="(prefers-reduced-motion: reduce)" srcset="docs/media/hero.png">
  <img src="docs/media/hero.gif" width="100%" alt="Botmop, an ASCII robot mopping the floor">
</picture>

# Disk cleanup for Codex and Claude Code

[![Checks on the main branch](https://github.com/czekaj/botmop/actions/workflows/ci.yml/badge.svg?branch=main)](https://github.com/czekaj/botmop/actions/workflows/ci.yml)
[![Latest release](https://img.shields.io/github/v/release/czekaj/botmop)](https://github.com/czekaj/botmop/releases)
[![MIT license](https://img.shields.io/github/license/czekaj/botmop)](LICENSE)

**[Botmop](https://botmop.dev/)** frees disk space on macOS and Linux by removing build files and caches from idle Git worktrees. You can also remove a finished worktree and keep its branch.

## Why not just an agent skill?

**I like my deletions deterministic.**

A skill can run [`botmop scan --repo . --json`](docs/cli.md#scripting) and explain where the space went. You choose what to clean. Botmop rechecks every approved folder without calling a model. If a build changes one file in `dist` between review and cleanup, Botmop skips the whole folder.

The agent running the skill can also keep the worktree busy. [Schedule Botmop](docs/automation.md) to check again after the agent quits.

## Quick start

Install with Homebrew or [use Cargo](docs/first-run.md#install-with-cargo).

```sh
brew install czekaj/tap/botmop
```

- Run `botmop`. Press `w` to [review all finished worktrees](docs/first-run.md#remove-a-finished-worktree) and `y` to remove them. Space omits a row. Enter opens a single worktree.
- Press `c` to [choose folders](docs/first-run.md#choose-folders) and keep the checkout.
- `botmop clean --repo .` previews a scripted cleanup. Add `--yes` with `--delete` on either platform or `--trash` on macOS to apply it.
- `botmop init` sets up a rule for this repo without cleaning it. Schedule checks on [macOS](docs/automation.md#schedule-on-macos) or [Linux](docs/automation.md#schedule-on-linux) separately.

## Demo

<picture>
  <source media="(prefers-reduced-motion: reduce)" srcset="docs/media/worktrees.png">
  <img src="docs/media/botmop.gif" width="100%" alt="In a sample project, a developer opens a worktree’s status card, reads why Botmop skipped another, selects two generated folders and confirms permanent deletion.">
</picture>

[Play the sample session (MP4)](https://github.com/czekaj/botmop/raw/refs/heads/main/docs/media/botmop.mp4)

## What can I clean?

Botmop checks [Vite and VitePress builds, Vite caches and Vitest caches](docs/safety.md#supported-outputs). npm packages and Playwright browsers you can reinstall start unselected: press `i` on the cleanup screen to add them, or start with `botmop --downloads`.

Botmop marks idle, clean worktrees **Finished** when Git confirms their changes reached the base, including a matching squash merge. Whole-worktree removal keeps the branch and permanently deletes the checkout, including ignored files. Folder cleanup keeps the worktree and branch.

Two copies of a file can share space on APFS. Botmop accounts for shared data in its [cleanup estimate](docs/safety.md#estimates) when macOS reports it.

You can clean existing worktrees on the first run, with Codex or Claude Code still open. Botmop skips worktrees with local changes, Git locks or open files.

For folders, choose [macOS Trash or permanent deletion](docs/first-run.md#choose-how-to-clean) when you confirm. Files in Trash still use space until you empty it. On Linux, cleaning generated files is always permanent.

## Can I automate it?

[Set a rule](docs/automation.md) to clear specific folders after three quiet days. For ordinary Git worktrees outside agent storage, a separate [merged PR rule](docs/automation.md#merged-pull-requests) can remove the whole checkout while keeping the branch. You have an hour to undo the move.

## Documentation

- [Command reference](docs/cli.md)
- [Safety and recovery](docs/safety.md)
- [Architecture](docs/architecture.md)
- [Contributing](CONTRIBUTING.md)
- [Security and checking a download](SECURITY.md)
- [MIT license](LICENSE)
