# Your first cleanup

Start in your main checkout. Botmop scans the linked worktrees and leaves the main checkout alone. You can review existing worktrees even if you never recorded their agent sessions.

## Install with Cargo

[Homebrew](../README.md#quick-start) installs the latest version ready to run. If you used `brew tap czekaj/botmop` before, run `brew uninstall botmop` and `brew untap czekaj/botmop`, then install it again.

To build the newest code from GitHub instead, use Rust 1.89 or newer.

```sh
cargo install --locked --git https://github.com/czekaj/botmop
```

Botmop uses Git, plus the `ps` and `lsof` that come with macOS. On Linux, it needs only Git. Run it directly on the computer, because from inside a container it can’t see programs outside. Only a [rule for merged PRs](rules.md#merged-pull-requests) needs the GitHub CLI.

## Preview one repository

```sh
botmop --repo .
```

Press `w` to review all finished worktrees or `c` to choose folders. For just one worktree, open it with Enter first. Press `d` on the card for details. For a read-only report use `botmop clean --preview --repo .`.

**↑2 means two commits are missing from the base.** You can still clean eligible folders there. Open the card to see whether a remote branch also holds the commits.

![Eight sample worktrees, including three finished checkouts totaling 5.70 GB and one branch with two unmerged commits](media/worktrees.png)

## Include your other projects

Run `botmop` without `--repo` to scan all your projects. It checks `~/dev`. If it finds worktrees in another common folder, such as `~/Code` or `~/src`, it offers to include that folder.

Add any other folder yourself.

```sh
botmop config folders ~/Clients
```

## Compare projects

Press `p` while Botmop scans. Longer bars mean more space. Use ↑ / ↓ to see which worktrees are finished, which have folders you can clean and what’s holding the others back. Press Enter to focus on that project or Esc to return.

![Atlas accounts for 6 GB of the 10 GB measured. Two finished worktrees use 4.20 GB, or 70% of Atlas.](media/projects.png)

The percentage beside a project is its share of all measured worktrees. The percentages below show how the selected project splits by state. **Folders** counts the entire checkout where you can choose individual folders. Press `c` in the list to see how much those folders can free.

Press `s` in the worktree list to group by state, again for oldest first and once more for largest first. New results keep your chosen worktree in focus.

## Read the estimate

Each row shows the worktree’s [estimated size](safety.md#estimates). The action above the list shows the combined savings for finished worktrees, or the space in ready folders when there are no finished worktrees.

| Status | What you can do |
| --- | --- |
| Finished ✓ | Press `w` to review removal of the whole checkout. On narrow screens, look for the check mark beside the size. |
| Can clean now | Press `c` to choose folders and keep the worktree. |
| Review | Select a build or cache individually with Space in the folder list. |
| Install, unselected | Press `i` in the folder list to [add verified installs](#installs). |
| Open chat or In use | End the chat or quit the program that uses the worktree, then scan again. |
| App open | Quit the app and its helpers, then scan again or [queue the folders](#finish-once-the-apps-quit). |

Open a row with Enter and press `d` for all folder sizes, checks and commit messages.

**Nothing supported** means the checkout has ignored folders outside Botmop’s supported types. **Filtered out** means the current filters excluded every matching folder. Either way, you can still review the whole worktree.

**1 of 3 days idle** means one full day has passed since the last change. Botmop needs three by default. File and directory changes, Git activity, [chats](safety.md#chats) and recorded session endings can restart the clock. Botmop’s own cleanup doesn’t. Age alone can’t tell you whether an agent has finished.

**Codex and Claude Code can stay open during interactive cleanup.** Botmop holds a worktree while a program is using it, or a chat or recorded session there is still open. A running app alone doesn’t hold it.

## Choose folders

From the card, press `c` to review just that worktree. From the list, press `/` to filter, Space to omit worktrees and `c` to review the checked rows. The review stays fixed as later results arrive.

Verified folders start selected. Press Space on any row to change it. `a` selects verified folders or clears the selection. **Check contents** identifies a build or cache with a layout Botmop could not fully verify. The row names the extra entry or missing script. Select the folder to include all its contents. Enter continues to confirmation.

![Two selected folders in the checkout worktree total 1.26 GB. Space toggles a folder.](media/folders.png)

Set the age, output type or exact path before the scan.

```sh
botmop --repo . --days 7 --kind vite,vitest
botmop --repo . --path apps/web/dist
```

A path matches **every linked worktree** in the selected repository. Use `botmop keep <ID>` to protect a worktree across runs.

## Remove a finished worktree

The list shows the count and estimated space of **Finished** worktrees. Press `w` to review them together. Use `/` to filter or Space to omit a row first. To remove just one, open it with Enter and press `w`. Only worktrees in the review can be removed, even if more results arrive.

![The review lists two Atlas checkouts totaling 4.20 GB, each merged into main. Local files such as .env are kept for 30 days. Esc goes back.](media/review.png)

[Upgrade scheduled jobs and agent hooks](safety.md#remove-a-worktree) before your first whole-worktree removal.

**Press `y` once to remove the listed worktrees.** Esc goes back. Each branch stays. `botmop restore` can [bring a worktree back](safety.md#after-git-removes-a-worktree) with its commit and [local files](safety.md#local-files), such as settings and databases. Builds and packages bypass Trash and are gone.

A finished worktree must be clean, unused and idle for the selected period (three days by default). Botmop checks that its commits or all their changes reached the base. This includes a matching squash merge. A partial match, uncertain result or change since review keeps the checkout.

Botmop reads local Git history. It uses the last fetched `origin/HEAD`. If that name is absent, it tries `origin/main` and then `origin/master`. With no origin, it tries local `main` and then `master`. The review shows the base for each worktree. If a recent merge is missing, fetch in the repository before scanning again.

## Choose how to clean

The following choices apply to folder cleanup with `c`.

![The cleanup method selector with macOS Trash selected](media/method.png)

- **macOS Trash** keeps folders recoverable while they remain in Trash. You get the space back when you empty it.
- **Permanent deletion** removes everything in the selected folders, including hand edits. Botmop keeps no backup. Linux supports only this method.

On first use, press Space to clear **Save as my default** if you want to choose again next time. Botmop saves your choice only after confirmation. To override a saved default, press `m` in the folder list. To change it for future cleanups, run `botmop config deletion`.

## Confirm the paths

Read the full paths, then type `TRASH` or `CLEAN` as shown. The review expires after 15 minutes. Botmop rechecks each folder before moving it.

The review names each worktree with unmerged commits, each one Git is still checking and each one whose commits Botmop couldn’t read. It opens right away, reads the commits as they are now and fills in the answers as Git gives them. Until then, a warning from the scan stays, with a note that Botmop is checking for newer commits. When Git can’t say what is new since the scan, the review names the worktrees that this goes for. Git gets a minute to list a project’s branches and another to count a worktree’s commits. The cleanup removes only the listed folders.

The list shows how far each folder is and what became of it. Press `q` or Ctrl-C to stop a cleanup. Botmop finishes a folder it has already moved and leaves the others as they were.

![Sample permanent cleanup receipt showing the two folder paths, receipt IDs and 1.26 GB freed](media/cleanup.png)

Use the receipt ID from `botmop history` to [restore a folder from Trash](safety.md#recovery).

## Finish once the apps quit

```sh
botmop clean --repo . --yes --delete --when-quiet
```

Scripted cleanup holds worktrees owned by an open agent app. On Linux, an agent app can hide its open files, and Botmop then holds every worktree until the app quits. With `--when-quiet`, Botmop cleans eligible folders without prompting and queues the held ones for up to 24 hours. It cancels an entry if the checkout or files change, a check fails or approval expires. If a run has to stop partway through a queued folder, the queued ones after it stay queued. If Botmop is killed during a run, choose the folders it didn’t reach again.

Check the queue with `botmop status`. After quitting the app, run `botmop run` or wait for your next scheduled check on [macOS](rules.md#schedule-on-macos) or [Linux](rules.md#schedule-on-linux). **This processes all queued folders and enabled rules.** The queue doesn’t start a timer. Use `botmop pause` to cancel the whole queue and pause automation.

## Plan for a space target

```sh
botmop plan --free 2GB --repo .
```

The plan lists the largest eligible folders on one volume until the estimate reaches your goal. If it falls short, you’ll see the difference. A later `clean` starts a fresh selection.

## Installs

The cleanup screen says how many [npm and pnpm packages and Playwright browsers](safety.md#supported-outputs) it found and how much space they hold. Press `i` to check them. The ones that pass join the list, selected, and replace the caches inside them. If you had unselected one of those caches, your choices stay as they are: the install joins unselected beside them, because cleaning it removes the cache too. Selecting it takes them along. Unselect an install, and the folders it replaced come back as you had them. Playwright browsers inside npm packages that join this way get a row of their own.

To check and select them from the start, add `--downloads`.

```sh
botmop --repo . --downloads
```

Use `botmop clean --repo . --downloads --preview` for a read-only report. It lists the folders this command selects. Under “After apps quit” it also lists folders that an open app holds, which `clean` selects only with [`--when-quiet`](#finish-once-the-apps-quit).

Reinstalling can require network access and install scripts. Botmop doesn’t check registry availability. Keep private, unpublished or locally patched packages you can’t replace.
