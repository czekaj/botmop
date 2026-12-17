# Botmop

**Automatic disk cleanup for Codex and Claude Code worktrees on macOS.**

Run six agents on one project and you can end up with six copies of the same build. Botmop shows how much space you can reclaim and clears generated files without touching your source code.

<picture>
  <source media="(prefers-reduced-motion: reduce)" srcset="docs/media/worktrees.png">
  <img src="docs/media/botmop.gif" width="100%" alt="Botmop protects local edits and a locked worktree, then clears a site build and Vite cache after one confirmation.">
</picture>

*Simulated macOS session · 1.26 GB reclaimed · All six worktrees kept*<br>
[Watch the 15-second demo](https://github.com/czekaj/botmop/raw/refs/heads/main/docs/media/botmop.mp4) · [View the scan](docs/media/worktrees.png) · [See the result](docs/media/cleanup.png)

## Quick start

Install the latest build with Homebrew and open the read-only browser.

```sh
brew tap czekaj/botmop \
  https://github.com/czekaj/botmop
brew install --HEAD botmop
botmop
```

Press **Enter** to see what’s taking up space. Press **q** to exit, then review your first cleanup.

```sh
botmop init
```

Choose what to clear and review the exact paths. Typing `CLEAN` permanently removes the selected outputs, including edits inside them.

[Install with Cargo](docs/first-run.md#install-with-cargo) · [Preview a single repository](docs/first-run.md#preview-one-repository)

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
