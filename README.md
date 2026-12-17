# Botmop

**Reclaim disk space from idle Codex and Claude Code worktrees.** See how much of a checkout is actually taking up space, clear generated files in one review, and let Botmop handle repeat cleanup.

[First cleanup](docs/first-run.md) · [Automation](docs/automation.md) · [Safety and recovery](docs/safety.md) · [CLI reference](docs/cli.md)

```text
$ botmop plan --repo ~/dev/beacon

1.26 GB ready for review    386 MB waiting    4 worktrees
3.91 GB estimated in all files  ·  18.2 GB allocated  ·  3d minimum age

Ready for review
   1.04 GB  Site build    ~/.codex/worktrees/81ca/beacon/dist
    220 MB  Vite cache    ~/.codex/worktrees/27f3/beacon/node_modules/.vite

Waiting for apps to quit
    386 MB  Site build    ~/dev/beacon/.claude/worktrees/sidebar/dist

Protected paths
    1  Local changes or untracked files (local_changes)
```

*Illustrative output from a sample project. Estimates can differ from the change in free space.*

## Install

Botmop 0.1 is an early release for macOS. Build it with Rust 1.89 or newer and Git. Cleanup uses the system `ps` and `lsof`. Only the merged-PR rule needs the GitHub CLI.

**Homebrew** builds the latest commit from this repository’s tap.

```sh
brew tap czekaj/botmop https://github.com/czekaj/botmop
brew install --HEAD czekaj/botmop/botmop
```

**Cargo** installs directly from GitHub.

```sh
cargo install --locked --git https://github.com/czekaj/botmop
```

## Start with a scan

```sh
botmop
```

Use ↑ and ↓ to move, **Enter** to inspect, **/** to search and **Space** to exclude a checkout from the estimate. **s** sorts by age or size. **q** exits. The browser is read-only.

For a single repository, including all its linked worktrees, run

```sh
botmop scan --repo ~/dev/beacon
botmop init --repo ~/dev/beacon --preview
```

### Clear existing worktrees

```sh
botmop init --repo ~/dev/beacon
```

Choose repositories and output types. Review every selected path before typing `CLEAN`. Botmop checks the files and activity again, then permanently removes eligible outputs. **Any edits inside those directories are lost.** The checkout, Git branch and agent session stay in place.

- The default age is three days. Old files can qualify on the first run without any previous Botmop history.
- Add `--when-quiet` to include waiting paths for up to 24 hours. Quit the app normally, then use `botmop run` or the [hourly schedule](docs/automation.md#schedule-on-macos).
- Add `--downloads` to consider supported npm installs and browser downloads. Shared stores, symlinks and unrecognized layouts are held.

### Set a rule once

From your primary checkout, preview a rule for a dedicated directory of worktrees.

```sh
botmop auto outputs --root ~/worktrees/beacon --path dist --preview
```

Replace `--preview` with `--enable` to approve that scope. Use [automation](docs/automation.md) to schedule checks and connect session events.

| Rule | When it can act | What stays |
| --- | --- | --- |
| Generated files | Verified outputs on the approved paths after 72 observed quiet hours | The worktree and branch |
| Merged PRs | A pristine Git-owned checkout, an exact GitHub source commit match and 24 quiet hours | The branch, a recovery reference and a one-hour undo window before removal |

The rules are independent. Botmop never retires a checkout identified as Codex- or Claude-managed. Only enroll dedicated Git roots you control. Botmop cannot see every queued or remote job.

## Why the numbers look different from `du`

APFS can share blocks across clones. Botmop asks macOS for each file’s private size and excludes multiply linked files from the estimate. If that information is missing, it shows an allocation-based estimate. Only completed cleanup reports the observed change in free space.

## Useful commands

| Command | Purpose |
| --- | --- |
| `botmop plan --free 2GB` | Estimate which ready folders meet a space goal |
| `botmop explain W8e34b7a1` | Inspect a checkout by the ID from a scan |
| `botmop keep W8e34b7a1` | Protect a checkout and cancel its queued cleanup |
| `botmop pause` | Stop future cleanup and freeze pending retirements |
| `botmop history` | Review individual receipts and free-space changes |
| `botmop restore R000001` | Undo a staged move or recover a retired checkout |
| `botmop scan --json` | Get machine-readable sizes and reasons |

## Development

Botmop is a single Rust executable. Its [architecture](docs/architecture.md) separates discovery, policy and execution. Tests use disposable Git repositories, synthetic clocks and a local GitHub substitute.

Read [Contributing](CONTRIBUTING.md) before adding a file recognizer. Report potential data loss through the [security policy](SECURITY.md).

[MIT license](LICENSE)
