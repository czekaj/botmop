<picture>
  <source media="(prefers-reduced-motion: reduce)" srcset="docs/media/hero.png">
  <img src="docs/media/hero.gif" width="100%" alt="Botmop — a little robot made of ASCII characters sweeps the floor.">
</picture>

# Disk cleanup for Codex and Claude Code

Six agents working on one project can leave six copies of the same build. **Botmop** finds the space you can reclaim on macOS and clears generated files from idle Git worktrees. Run it once or set a rule for each repo.

[See it in action](#demo) · [How cleanup works](docs/safety.md) · [Set up automation](docs/automation.md)

## Quick start

Install with Homebrew or [use Cargo](docs/first-run.md#install-with-cargo).

```sh
brew tap czekaj/botmop \
  https://github.com/czekaj/botmop
brew install --HEAD botmop
```

Start with `botmop` to explore, or go straight to the action you need.

| I want to… | Run | What happens |
| --- | --- | --- |
| See where the space went | `botmop` | Inspect worktrees. Press `c` to review cleanup for your selection. |
| Clean up once | `botmop clean` | Scan, choose folders and confirm one cleanup. |
| Keep a repo clean | `botmop init` | Set a rule for what to clean and when. Setup leaves files in place. |

For a read-only report, use `botmop clean --preview`. For recurring cleanup, confirm your rule in `botmop init`, then [schedule hourly checks](docs/automation.md#schedule-on-macos).

## Demo

<picture>
  <source media="(prefers-reduced-motion: reduce)" srcset="docs/media/worktrees.png">
  <img src="docs/media/botmop.gif" width="100%" alt="Botmop explains why Claude Code, local edits and a Git lock block cleanup. The developer selects two generated folders and confirms permanent deletion.">
</picture>

*Simulated macOS session · 1.26 GB reclaimed · All six worktrees kept*<br>
[Watch the 18-second demo](https://github.com/czekaj/botmop/raw/refs/heads/main/docs/media/botmop.mp4) · [View the scan](docs/media/worktrees.png) · [Choose a method](docs/media/method.png) · [See the result](docs/media/cleanup.png)

**Choose your default** on the first cleanup or when setting up a rule for generated files. **macOS Trash** keeps folders recoverable until you empty it. **Permanent deletion** frees space immediately and removes any edits inside. [Change the default or override it once](docs/first-run.md#choose-how-to-clean).

## Why Botmop?

**See what you’ll get back.** A folder can look huge while sharing most of its data with another checkout. On APFS, Botmop checks which bytes belong only to that folder so shared files don’t inflate the estimate.

**Get space back on day one.** Start with existing worktrees, even if Botmop never saw the sessions that created them. Clear verified Vite builds and caches in one batch. Include reinstallable packages and browser downloads separately.

**Keep unfinished work safe.** Botmop skips local changes, locked worktrees and open files. If an agent app is still running, queue the reviewed folders for after it quits.

**Automate the repeat work.** Approve specific folders once. Botmop can clear them after three quiet days. A separate GitHub rule can retire clean Git worktrees after a verified merge. You get an hour to undo the move, and your branch stays intact.

## Learn more

- [First cleanup](docs/first-run.md) — choose paths and review a space estimate
- [Automation](docs/automation.md) — connect session events and schedule hourly checks
- [Safety and recovery](docs/safety.md) — see what stays protected and how to undo a move
- [CLI reference](docs/cli.md) — use JSON reports, filters and shell completions

Built in Rust · [How it works](docs/architecture.md) · [Contributing](CONTRIBUTING.md) · [MIT license](LICENSE)
