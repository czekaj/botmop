<picture>
  <source media="(prefers-reduced-motion: reduce)" srcset="docs/media/hero.png">
  <img src="docs/media/hero.gif" width="100%" alt="Botmop, an ASCII robot mopping the floor">
</picture>

# Disk cleanup for Codex and Claude Code

[![Checks on the main branch](https://github.com/czekaj/botmop/actions/workflows/ci.yml/badge.svg?branch=main)](https://github.com/czekaj/botmop/actions/workflows/ci.yml)
[![Latest release](https://img.shields.io/github/v/release/czekaj/botmop)](https://github.com/czekaj/botmop/releases)
[![MIT license](https://img.shields.io/github/license/czekaj/botmop)](LICENSE)

**[Botmop](https://botmop.dev/)** shows where Git worktrees use disk space on macOS and Linux. Remove finished worktrees in one batch, clear just the build files and caches, or [let Botmop clean up](#clean-up-automatically) every hour. Your branches stay.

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
| [Clean up automatically](#clean-up-automatically) from now on | `a`, Enter, then `y` |

**Removing a whole worktree deletes builds, packages and caches marked with `CACHEDIR.TAG` for good.** Botmop [keeps a copy of other local files](docs/safety.md#local-files), such as `.env`, for 30 days or the time you choose. Before your first removal, [update any scheduled jobs and agent hooks](docs/safety.md#remove-a-worktree) to 0.3.4 or later.

## Clean up automatically

1. Run `botmop` and press `a`.
2. Leave out projects with Space, then press Enter.
3. Look over the list of worktrees that go now and press `y`.

![Three finished worktrees go now. After that, Botmop checks every hour for worktrees that are merged, unused and quiet for three days.](docs/media/automatic-review.png)

You see each worktree go, with what Botmop is doing to it. Quit any time, and the next hourly run goes on with the rest.

**From then on, Botmop checks every hour.** It removes Codex and Claude Code worktrees that are merged, unused and quiet for three days. Worktrees with local changes, a `.env` file, a key or a database wait for you. Your branches stay.

- **Undo:** press `a`, then `u`, in the hour before a worktree is deleted.
- **Turn off:** press `a`, then `x` and `y`. This removes the background job too, unless [a rule or a queued folder](docs/rules.md) still needs it.

`botmop on`, `botmop off` and `botmop status` do the same from the command line. [See how it decides](docs/automation.md#how-it-decides).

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

## Can I script it?

`botmop clean --repo .` previews a scripted folder cleanup. Add `--yes` and an explicit method (`--delete` or macOS `--trash`) to apply it. This command never removes whole worktrees.

[Set a rule](docs/rules.md) with `botmop init` to clear build folders in idle worktrees every hour, or to remove worktrees you made yourself after a merge.

## Why not just an agent skill?

**I like my deletions deterministic.**

An agent can read `botmop scan --repo . --json` and explain where the space went. Botmop makes the cleanup decisions with repeatable checks. For example, if a build changes a file in `dist` after approval, Botmop skips that folder.

## Questions

Ask in a [GitHub issue](https://github.com/czekaj/botmop/issues/new). If it is about a worktree, include what `botmop explain <ID>` prints for it, with examples in place of private paths and names.

## Documentation

- [Automatic cleanup](docs/automation.md)
- [Rules for folders and your own worktrees](docs/rules.md)
- [Command reference](docs/cli.md)
- [Safety and recovery](docs/safety.md)
- [Architecture](docs/architecture.md)
- [Contributing](CONTRIBUTING.md)
- [Security and checking a download](SECURITY.md)
- [MIT license](LICENSE)
