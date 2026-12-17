# Your first cleanup

Start in a terminal outside the linked worktrees. Pick one repository you know well.

```sh
botmop init --preview --repo ~/dev/beacon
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
botmop init --repo ~/dev/beacon --days 7 --kind vite,vitest
```

Use Space to toggle a group. Enter opens the full list of paths in scrollback. At the confirmation prompt, Return cancels. Type `CLEAN` only if the selected contents can be rebuilt. For a specific folder, use an exact path relative to the checkout.

```sh
botmop init --repo ~/dev/beacon --path apps/web/dist
```

The selection applies across matching linked checkouts. To exclude a checkout, run `botmop keep <ID>` first. No approval is read from a pipe. Reports expire after 15 minutes.

## Finish once the apps quit

```sh
botmop init --repo ~/dev/beacon --when-quiet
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

The planner chooses the largest ready outputs on one volume until the estimate meets the goal. A shortfall stays visible. It cannot add protected files or whole checkouts. This is a forecast. `init` makes a fresh selection.

### Downloads

```sh
botmop init --preview --repo ~/dev/beacon --downloads
```

This adds eligible installations, which may need network access or install scripts to recreate. Botmop does not test registry availability or run an install. If a package is private, unpublished or patched locally, keep the installation. See the [supported formats](safety.md#supported-outputs).
