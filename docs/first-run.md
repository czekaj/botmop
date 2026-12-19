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

Press Enter on a worktree to open its status card. The card says whether the worktree can be cleaned and why, lists its build and package folders, and shows its own commit messages with a line that says whether the same changes were merged into the main branch. For a read-only report, run `botmop clean --preview --repo .`.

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
| Installs | npm packages and Playwright browsers you can install again. They stay out of a cleanup until you [add them](#installs). |
| Not cleaned | Everything a cleanup leaves in place. Part of it is folders Botmop cleans that didn’t pass a check: read the reason on the worktree, such as **Local changes** or **Locked in Git**. The rest is other files: the project’s own files, and folders of a kind Botmop doesn’t clean, such as a Swift or Rust build folder. |

A worktree where almost nothing can be cleaned shows the reason for its largest folder that stays instead of **Can clean now**. Open its card to read the reason for every folder.

**Nothing to clean** means the worktree holds none of the [folders Botmop cleans](safety.md#supported-outputs), or only empty ones. It reads **Nothing supported** instead when it also holds a folder of 1 MB or more that Git ignores, which another tool most likely generated, such as a Swift or Rust build folder. Either way its card lists the largest folders it holds under **Other files**, with their sizes, so you can see where the space is. With `--kind` or `--path`, a worktree whose folders are all left out reads **Filtered out** instead.

**1 of 3 days idle** means one full day has passed since the last change. Botmop needs three by default. File and directory changes, Git activity and recorded session endings can restart the clock. Botmop’s own cleanup doesn’t. Age alone can’t tell you whether an agent has finished.

**Codex and Claude Code can stay open.** Botmop holds a worktree while a program is using it or a session recorded there is still open. A running app alone doesn’t hold it.

## Choose folders

Press `/` to filter worktrees and Space to omit any you want to keep. Press `c` to review eligible folders in the remaining worktrees.

All eligible folders start selected. Press Space to toggle a folder or `a` to select or clear all. Press Enter to continue, Esc to go back or `q` to quit.

`botmop clean` opens the same list. Use it to set the age, the type of output or an exact path before the scan.

```sh
botmop clean --repo . --days 7 --kind vite,vitest
botmop clean --repo . --path apps/web/dist
```

A path matches **every linked worktree** in the selected repository. Use `botmop keep <ID>` to protect a worktree across runs.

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
botmop clean --repo . --when-quiet
```

On Linux, an agent app can hide its open files, and Botmop then holds every worktree until the app quits. With `--when-quiet`, Botmop cleans eligible folders right after you confirm and queues the held ones for up to 24 hours. It cancels an entry if the checkout or files change, a check fails or approval expires.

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
botmop clean --repo . --downloads
```

Add `--preview` to print a read-only report instead. It lists the folders this command selects. Under “After apps quit” it also lists folders that an open app holds, which `clean` selects only with [`--when-quiet`](#finish-once-the-apps-quit).

Reinstalling can require network access and install scripts. Botmop doesn’t check registry availability. Keep private, unpublished or locally patched packages you can’t replace.
