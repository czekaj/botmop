# Your first cleanup

Start in your main checkout. Botmop scans the linked worktrees and leaves the main checkout alone. You can review existing worktrees even if you never recorded their agent sessions.

## Install with Cargo

[Homebrew](../README.md#quick-start) installs the latest version ready to run. If you used `brew tap czekaj/botmop` before, run `brew uninstall botmop` and `brew untap czekaj/botmop`, then install it again.

To build the newest code from GitHub instead, use Rust 1.89 or newer.

```sh
cargo install --locked --git https://github.com/czekaj/botmop
```

Botmop uses Git, plus the `ps` and `lsof` that come with macOS. On Linux, it needs only Git. Run it directly on the computer, because from inside a container it can’t see programs outside. Only the [merged PR rule](automation.md#merged-pull-requests) needs the GitHub CLI.

## Preview one repository

```sh
botmop --repo .
```

Press Enter to open one worktree. Press `c` to choose folders, `w` to check whether the entire worktree can go, or `d` for details. For a read-only report use `botmop clean --preview --repo .`.

**↑2 beside a worktree means two of its commits aren’t in the main branch.** The mark has nothing to do with the cleanup status: a build folder can be safe to clean in a worktree whose work was never merged. The card says whether only this computer has those commits or a branch on the remote has them too.

![Sample worktrees with size estimates and reasons for skipping a recent change, local changes and a Git lock](media/worktrees.png)

## Include your other projects

Run `botmop` without `--repo` to scan all your projects. It checks `~/dev`. If it finds worktrees in another common folder, such as `~/Code` or `~/src`, it offers to include that folder.

Add any other folder yourself.

```sh
botmop config folders ~/Clients
```

## Read the estimate

The numbers show [estimated space](safety.md#estimates). Nothing has moved.

| Status | What to do |
| --- | --- |
| Can clean now | Review the eligible folders. Check whether a pending job or another user still needs them. |
| After apps quit | Appears only when something waits for an app. On Linux, Codex or Claude Code can hide its open files, so Botmop can’t tell which worktrees it is using. Quit the app and its helpers, then scan again or [queue the folders](#finish-once-the-apps-quit). |
| Review | A build or cache needs individual selection. Press `c`, then Space on each folder you want to include. |
| Installs | npm packages and Playwright browsers you can install again. They stay out of a cleanup until you [add them](#installs). |
| Not cleaned | Space outside this folder cleanup. Press `d` on the card for details or `w` to review removal of the entire worktree. |

**Nothing supported** means the checkout has ignored folders outside Botmop’s supported types. **Filtered out** means the current filters excluded every matching folder. Either way, you can still review the whole worktree.

**1 of 3 days idle** means one full day has passed since the last change. Botmop needs three by default. File and directory changes, Git activity and recorded session endings can restart the clock. Botmop’s own cleanup doesn’t. Age alone can’t tell you whether an agent has finished.

**Codex and Claude Code can stay open.** Botmop holds a worktree while a program is using it or a session recorded there is still open. A running app alone doesn’t hold it.

## Choose folders

From the card, press `c` to review just that worktree. From the list, press `/` to filter, Space to omit worktrees and `c` to review the checked rows. The review stays fixed as later results arrive.

Verified folders start selected. Press Space on any row to change it. `a` selects verified folders or clears the selection. **Check contents** identifies a build or cache with a layout Botmop could not fully verify. The row names the extra entry or missing script. Select the folder to include all its contents. Enter continues to confirmation.

Set the age, output type or exact path before the scan.

```sh
botmop --repo . --days 7 --kind vite,vitest
botmop --repo . --path apps/web/dist
```

A path matches **every linked worktree** in the selected repository. Use `botmop keep <ID>` to protect a worktree across runs.

## Remove a finished worktree

Press `w` on its card for a separate review. The worktree must be idle for the selected period (three days by default), unused and clean. Git must find its exact commit on the last fetched default branch of `origin` or, without an origin, local `main` or `master`. Botmop checks locally. It does not fetch or look up pull requests. A squash merge alone may leave the original commit outside the base.

**Type `REMOVE` to delete the entire checkout permanently.** Botmop names the worktree, the base branch and the ignored paths Git will remove. This includes local settings and databases under those paths. The branch stays. The receipt can [recover the commit](safety.md#after-git-removes-a-worktree). Ignored files bypass Trash and cannot be restored from Git.

## Choose how to clean

![The cleanup method selector with macOS Trash selected](media/method.png)

- **macOS Trash** keeps folders recoverable while they remain in Trash. You get the space back when you empty it.
- **Permanent deletion** removes everything in the selected folders, including hand edits. Botmop keeps no backup. Linux supports only this method.

On first use, press Space to clear **Save as my default** if you want to choose again next time. Botmop saves your choice only after confirmation. To override a saved default, press `m` in the folder list. To change it for future cleanups, run `botmop config deletion`.

## Confirm the paths

Read the full paths, then type `TRASH` or `CLEAN` as shown. The review expires after 15 minutes. Botmop rechecks each folder before moving it. The screen names the folder it is on and counts them.

When a selected folder is in a worktree with commits that aren’t in the main branch, the review names that worktree first and says where the commits are. The cleanup removes only the listed folders.

Press `q` or Ctrl-C to stop a cleanup. Botmop finishes a folder it has already moved and leaves the others as they were.

![A cleanup receipt says two folders were removed, how much space that freed and where each one was](media/cleanup.png)

Use the receipt ID from `botmop history` to [restore a folder from Trash](safety.md#recovery).

## Finish once the apps quit

```sh
botmop clean --repo . --yes --delete --when-quiet
```

On Linux, an agent app can hide its open files, and Botmop then holds every worktree until the app quits. With `--when-quiet`, Botmop cleans eligible folders without prompting and queues the held ones for up to 24 hours. It cancels an entry if the checkout or files change, a check fails or approval expires.

Check the queue with `botmop status`. After quitting the app, run `botmop run` or wait for your next scheduled check on [macOS](automation.md#schedule-on-macos) or [Linux](automation.md#schedule-on-linux). **This processes all queued folders and enabled rules.** The queue doesn’t start a timer. Use `botmop pause` to cancel the whole queue and pause automation.

## Plan for a space target

```sh
botmop plan --free 2GB --repo .
```

The plan lists the largest eligible folders on one volume until the estimate reaches your goal. If it falls short, you’ll see the difference. A later `clean` starts a fresh selection.

## Installs

The cleanup screen says how many [npm packages and Playwright browsers](safety.md#supported-outputs) it found and how much space they hold. Press `i` to check them. The ones that pass join the list, selected, and replace the caches inside them. If you had unselected one of those caches, your choices stay as they are: the install joins unselected beside them, because cleaning it removes the cache too. Selecting it takes them along. Playwright browsers inside npm packages that join this way get a row of their own.

To check and select them from the start, add `--downloads`.

```sh
botmop --repo . --downloads
```

Use `botmop clean --repo . --downloads --preview` for a read-only report. It lists the folders this command selects. Under “After apps quit” it also lists folders that an open app holds, which `clean` selects only with [`--when-quiet`](#finish-once-the-apps-quit).

Reinstalling can require network access and install scripts. Botmop doesn’t check registry availability. Keep private, unpublished or locally patched packages you can’t replace.
