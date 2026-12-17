# Your first cleanup

Botmop 0.1 is an early release for macOS. It uses Git, `ps` and `lsof` for local checks. Only the merged-PR rule needs the GitHub CLI.

## Install with Cargo

With Rust 1.89 or newer, build the latest source directly from GitHub.

```sh
cargo install --locked --git https://github.com/czekaj/botmop
```

For Homebrew, see the [quick start](../README.md#quick-start).

## Preview one repository

Start in a terminal outside the linked worktrees. Pick one repository you know well.

```sh
botmop clean --preview --repo ~/dev/beacon
```

Botmop asks Git for the primary checkout and its linked worktrees. The primary checkout is always excluded. With no `--repo`, discovery starts at the current repository, `$CODEX_HOME/worktrees` (normally `~/.codex/worktrees`) and projects with `.claude/worktrees` up to two levels under `~/dev`. Discovery includes sibling Git worktrees in the same repositories. Use `--repo` to control which repositories are scanned.

## Read the estimate

| Result | What to do |
| --- | --- |
| Ready for review | Confirm there are no pending jobs, external consumers or app pins. Check the exact paths before approval. |
| Waiting for apps to quit | The target has passed the file checks. An associated agent process is still running. |
| Protected | Use `botmop scan` and `botmop explain <ID>` for the reason. A hold takes precedence over any permission. |

The default is three days since the latest observed local change. That includes changes to files and directories, Git metadata and recorded session releases. The age is a filter. It cannot establish that a previous agent session ended.

## Narrow the batch

```sh
botmop clean --repo ~/dev/beacon --days 7 --kind vite,vitest
```

Use Space to toggle a group. Enter takes you to the cleanup method and path review. For a specific folder, use an exact path relative to the checkout.

```sh
botmop clean --repo ~/dev/beacon --path apps/web/dist
```

The selection applies across matching linked checkouts. To exclude a checkout, run `botmop keep <ID>` first. No approval is read from a pipe. Reports expire after 15 minutes.

## Choose how to clean

On macOS, the first time you review a cleanup or set up a generated-file rule, Botmop asks how to handle these folders. The choice is saved for your account when you confirm. Cancelling leaves the setting unchanged.

| Method | Confirm a batch | Result |
| --- | --- | --- |
| macOS Trash | `TRASH` | Recover folders while they remain in Trash. Space stays in use until they are deleted there. |
| Permanent deletion | `CLEAN` | Remove the folders and any edits inside. Rebuild to get generated files back. |

Check the exact paths before typing the confirmation. Press Return at that prompt to cancel. Botmop never empties Trash. Use [history and restore](safety.md#recovery) to recover a folder.

Run `botmop config deletion` to see your default. To change it, run one of these commands and type `SAVE`.

```sh
botmop config deletion trash
botmop config deletion permanent
```

Use `botmop clean --trash` or `botmop clean --delete` for a single batch. These flags leave your default unchanged, even on first use. Existing rules and queued jobs keep their approved method.

### What confirmation looks like

![macOS terminal showing the selected Atlas site build and Vite cache, the CLEAN prompt and two receipts](media/cleanup.png)

In this simulated run, the developer left Grove out of the selection. Only the two Atlas paths were removed. The receipt IDs identify each operation. The free-space change is measured across the completed removals.

## Finish once the apps quit

```sh
botmop clean --repo ~/dev/beacon --when-quiet
```

This includes eligible paths waiting for the related app to quit in the same confirmation. Ready directories are processed immediately. Waiting entries are bound to their original contents, directory identities and checkout. The queue lasts 24 hours. It does not start a background process.

```sh
botmop status
botmop run
botmop history
```

`run` also processes **all** previously enabled rules. New files, a changed checkout, expired permission or incomplete checks can cancel a waiting entry. `botmop pause` cancels the entire queue.

## When you need the space back now

```sh
botmop plan --free 2GB --repo ~/dev/beacon
```

The planner chooses the largest ready outputs on one volume until the estimate meets the goal. A shortfall stays visible. It cannot add protected files or whole checkouts. This is a forecast. `clean` makes a fresh selection.

### Downloads

```sh
botmop clean --preview --repo ~/dev/beacon --downloads
```

This adds eligible installations, which may need network access or install scripts to recreate. Botmop does not test registry availability or run an install. If a package is private, unpublished or patched locally, keep the installation. See the [supported formats](safety.md#supported-outputs).
