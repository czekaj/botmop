# Architecture

The terminal and JSON reports share one Rust library. A scan identifies candidates. Each cleanup runs fresh checks against the selection and the rules for that operation.

```text
Git registration ──┐
Process snapshot ──┼── inventory ── report ── terminal / JSON
Disk usage ────────┘       │
                           └── approved scope ── fresh checks
                                                       │
GitHub PR or local merge ─── merged rule only ──────────┤
                                                       ▼
                                          intent → move → recheck
                                                      │
                                          hold / Trash / remove
```

| Module | Responsibility |
| --- | --- |
| [projects](../src/projects.rs) | Find repositories in the current folder, agent storage and project folders |
| [git](../src/git.rs) | Verify worktree registration and Git state, compare changes against the base and cache comparisons |
| [carried](../src/carried.rs) | Recognize what an agent tool copied from the main checkout and what Finder left, and list the other ignored files |
| [disk](../src/disk.rs) | Account for private storage, record outlines and manifests, anchor filesystem operations to directory handles and rename without overwriting |
| [artifact](../src/artifact.rs) | Check supported output formats and identify entries that require individual review |
| [chats](../src/chats.rs) | Read which folders Claude Code and Codex chats use, and when, from the records both agents keep |
| [activity](../src/activity.rs) | Capture local process and open-path evidence from `ps` and `lsof` on macOS or `/proc` on Linux |
| [inventory](../src/inventory.rs) | Combine checks into a report and prevent overlapping output estimates |
| [policy](../src/policy.rs) | Apply observation windows and explain reason codes |
| [provider](../src/provider.rs) | Isolate GitHub reads and check source identity |
| [arrival](../src/arrival.rs) | Read when a worktree’s work reached a branch on this computer, and whether it is still there |
| [journal](../src/journal.rs) | Persist grants, session observations, pins and receipts |
| [progress](../src/progress.rs) | Keep what happens to each worktree now, how far it is and what became of it, for whoever shows it |
| [signals](../src/signals.rs) | Let a closed window or Ctrl-C end the work after the current item |
| [maintenance](../src/maintenance.rs) | Revalidate, stage, restore and remove approved items |
| [auto](../src/maintenance/auto.rs) | Check the worktrees that the automatic setting covers, and put back what fails its last check |
| [job](../src/job.rs) | Install, repair and remove the background job, keep its log and notice when it stops |
| [caller](../src/caller.rs) | Tell whether a coding agent started this command |
| [hooks](../src/hooks.rs) | Find the session hooks of an earlier setup and remove only those from the agents’ settings |
| [clock](../src/clock.rs) | Show local dates and count the time the computer was awake |
| [removal](../src/removal.rs) | Model the chosen method and ask macOS to move a staged folder to Trash |
| [report](../src/report.rs) | Describe what a scheduled check changed and post it to a chat webhook |
| [automatic](../src/automatic.rs) | Turn automatic cleanup on and off for both the screens and the commands, and read its state |
| [live](../src/live.rs) | Put progress into words for the screens, and show it below a command |
| [commands](../src/commands.rs) | Run `botmop on`, `off` and `status` |
| [setup](../src/setup.rs) | Collect and confirm cleanup preferences and repository rules |
| [console](../src/console.rs) | Format plain reports, sizes and status explanations |
| [ui](../src/ui.rs) | Render live results, the project chart, folder selection and worktree review with Ratatui |

## Live results

The browser combines disk measurements with Git comparisons as they arrive. Each repository gets one snapshot of its branch tips per scan, and a new one when a cleanup review opens. For that one Botmop lists the worktrees first and the branches second, so a commit made in between still counts. The browser can reuse comparisons from `comparisons.json` when the version, repository and both commits match. The file stores counts and merge results. It cannot authorize a deletion.

The list and [Projects chart](../src/ui/projects.rs) use the same state for each worktree. Shared blocks count once in the smallest group that contains all copies. Reviewing a batch freezes the selection while background checks continue, and the review shows each answer as it arrives. A Git command that takes longer than a minute there is stopped, so a repository on a disk that stopped answering is named as unread and the others still get their turn. The checks before a removal have no such limit.

## Progress

Everything that takes a while reports to one record, [`Progress`](../src/progress.rs). It holds a list of worktrees or folders. Each has its size and its state: waiting, at work on a step, or done with a result. A step can say how many files or bytes it has read of how many.

The code that does the work reports where it is without knowing who watches, and does the same when nobody does. Three things read the record: the [working screen](../src/ui/working.rs), the list of worktrees during a scan and the line below a command. They take their words from [live](../src/live.rs), so a step is called the same everywhere.

The record also carries the wish to stop. The work looks for it before each item, and between files until the item starts to move. It also ends a question to GitHub or a look at open programs that is still waiting. From the move on, it finishes that item. A check that stopped early doesn’t count as the last one, and folders it didn’t reach stay in the queue.

## From preview to removal

The read-only scan uses local data. It checks several worktrees at a time and reports each one when its check ends, so the browser can list them before the scan is over. It takes most files of a pnpm install by their sizes and dates. The page that asks to confirm a removal reads them all first, and so does automatic cleanup before it moves a worktree. An approved folder is tied to the checkout, relative path, parent and directory identities, and an outline of the folder. The outline is a BLAKE3 hash of every entry’s name, inode, mode, size and times, including the change time that no program can set back. A file that also has a name outside the folder goes without its change time, because every new link to it moves that time. pnpm shares such files between checkouts on most Linux disks. Building the outline uses metadata. Cleanup does, once before it moves the folder and once after, and the two readings have to agree. Rules identify the repository and worktree root by device and inode. Linux can give a deleted folder’s inode number to the next one, so there Botmop also notes when a worktree’s folders and a cleaned folder were made, where the disk says so. A new folder with an old number then doesn’t pass for the one it replaced. A changed fingerprint restarts observation.

Only one process can write the journal at a time. It syncs a temporary snapshot, replaces the journal atomically and syncs the directory. Recording intent before each move lets later commands detect interruptions without repeating a deletion.

Each entry names the Botmop version that wrote it. An older Botmop can meet an entry about a folder type that it doesn’t know. It leaves that entry and any copy as they are, says which version wrote it, and goes on with the rest.

**An undo doesn’t wait for a cleanup to end.** Three locks in the state directory make that safe. The system frees each one when its process ends, also after a crash.

| Lock | Who holds it |
| --- | --- |
| `lock` | Whoever may write the journal or change a worktree. Earlier versions know only this one. |
| `run` | An ordinary command such as the hourly check, from its start to its end |
| `undo` | Someone who brings something back, from before they wait for `lock` until they are done |

An ordinary command gives `lock` back while it only reads, such as during a comparison, a question to GitHub or a look at open programs. While it copies or deletes, it asks before each file whether someone holds `undo`, and lets them in. After it has `lock` again, it reads the journal again. It drops the worktree it was on when that one came back, and goes on with the next. A move is one step that nobody interrupts. When it can’t get `lock` back or read the journal again, it writes and deletes nothing more and ends with an error. The next run goes on from there.

A worktree that a person brings back is pinned before it moves, so no check takes it again. If its deletion had begun, Botmop puts back what is left, checks out missing tracked files from the saved commit and returns the local files from their copy. It names the generated folders that are no longer whole. Bringing back one folder keeps its whole worktree. A cleanup that is on another folder of that worktree goes no further then, and leaves what is left of it set aside for a person. The pin comes before the move, and so does a note on the receipt that someone wants this one back. The journal also tells a folder that is back in its place from one that was deleted. So when someone is stopped in between, the cleanup or discard that was on it, the next check or another `botmop restore` finishes it. A new build can get the file system’s number of the deleted folder, so a folder in place counts as back only with the pin.

The receipt notes how long the computer had been awake when the undo hour began. A check deletes only after an hour both on the clock and awake.

Queued jobs and rules keep the method approved at setup.

- **Trash** records the destination returned by [FileManager](https://developer.apple.com/documentation/foundation/filemanager/trashitem%28at%3Aresultingitemurl%3A%29). A failed move stops cleanup.
- **Permanent deletion** reads every file in the staged folder into a fresh manifest, then walks it in reverse. Botmop compares each file’s contents with the manifest before unlinking it. New entries prevent removal of their parent directory.
- **Interactive worktree removal** rechecks inactivity, local changes, the checkout stamp and the current base. Botmop copies the files that Git doesn’t have and nothing can rebuild, reads each copy back, and only then moves the worktree. Git removes the checkout. The branch and recovery reference remain. Each copy has its own folder and record under `copies`, named after the receipt. The journal doesn’t mention it, because an earlier version would drop that and never delete the copy. On a Mac, the disk can keep a letter with an accent as two characters where Git lists one. Botmop looks such a name up in its folder, so the page and the copy mean the same file. A restore opens the worktree’s folder once, checks that it is the right one, and makes every file, folder and link through that handle. It makes each folder beside the copy, notes it in a small log, `made.log`, and only then moves it into the worktree. The log goes into the record once, at the end or at the start of the next restore. So the work grows with the number of folders, and a restore that is stopped at any point still knows which ones it made and never takes someone else’s for one of them.
- **Scheduled worktree removal** uses a verified merge and an undo window. GitHub shows the merge, or for a `local` rule Git’s log of the target branch does. Such a rule names no repository in `remote`, so an earlier version skips it. It rejects extra ignored files, unless the rule’s `ignored` field says to copy them first. Botmop records each such file before the move, copies them once the undo window ends, and compares each with its record as it deletes it. An earlier version drops that field and rejects the files. A rule covers either ordinary or agent worktrees. The journal keeps an agent rule’s branch prefix and quiet days in `agents` and leaves the ordinary `prefix` empty, which matches nothing in an earlier version. A session that starts during the final checks restarts the quiet period, even if it has already ended. A check that fails once the deletion has begun puts the worktree back in its place, as the automatic setting does. Nobody asked for that one, so it adds no pin. The rule’s receipt stays at `Removing` until every local file is back, which keeps the worktree out of other cleanups and the copy past its time limit. Before the worktree moves, Botmop also sets the time in the copy’s record to the year 3000. So the copy has no time limit in any version, also when someone moves or deletes the worktree and the receipt ends as `Removed`. A person’s restore or discard sets the time to now. The next run or a person finishes it. A receipt also notes when a person closed one with `botmop discard` before every file was back, so no run goes on with it. An earlier version drops that note and goes on for the rest of the first day. The journal lists open sessions by path, and since 0.3.20 each one also names its worktree by its folder and Git numbers. The time when the last session ended is kept for each worktree too, so a late event from one leaves the next one at its path alone. An earlier version takes that for part of the session’s name and keeps waiting for it. Botmop records an agent worktree’s owner before the move, because the path in private storage no longer shows it. Both paths use Git’s worktree commands.

## The automatic setting

A person turns this on in [three screens](../src/ui/automatic.rs) or with [`botmop on`](../src/commands.rs), which share their code. A coding agent or a command without a terminal needs a permission that only a person can give, saved in `scripts.json`. Botmop recognizes an agent by the variables it sets for its commands. The journal can hold one `auto` setting with the quiet days and the projects it covers, and it stands in for a rule for each project. It differs from a rule in these ways.

- **What it covers.** It takes the worktrees that Codex and Claude Code made in those projects, wherever they are. It leaves a person’s own worktrees alone.
- **Who uses a worktree.** It goes by the records both agents keep, not by session hooks. Without records it can read, that agent’s worktrees wait. So does a worktree without a record of any chat while a chat is open in the main checkout.
- **What counts as merged.** A pull request that GitHub shows as merged counts at once. Work that reached the main branch another way counts after three days there.
- **Ignored files.** Test reports, coverage and logs go like other ignored files, after a copy. A name that means local data or credentials keeps the worktree.
- **A failed check in the undo hour.** The worktree goes back to its place, and the next check may take it again. When only GitHub’s answer or an agent’s records are missing, it stays aside for up to a day first.
- **A gap.** After more than two hours without a check, the next one neither takes nor deletes a worktree. The check after that decides. Turning the setting on counts as a check, because a person went through the list. A later change to the setting doesn’t, unless its check got through every worktree.

**The first check.** The list before the `y` comes from the same checks as the hourly one and changes nothing. The `y` saves the setting, installs the job and sets aside the listed worktrees, each checked again in full. A worktree that became ready meanwhile waits for the next check, because nobody has seen it in the list. The work runs on another thread, and `q` or a closed window stops it after the worktree being moved. The check saves the others as `not_reached` before the work starts and after each worktree, so the next check goes on with them even if Botmop is killed. After a gap that one only looks, and the screen names the time of the check after it.

**What happens to one worktree after the `y`.** The first look compares every tracked file with Git and records the names, IDs, sizes and times of all files. It also reads each `.DS_Store` that only your personal Git settings ignore, to see that Finder wrote it. Up to three looks run at the same time as a move, because a look changes nothing. Then Botmop reads every file in full while GitHub answers about the merge, and the record has to match the first look. It looks for chats and programs, moves the worktree, reads every file in full again and looks for chats and programs once more. Both full readings have to agree. Only one worktree moves at a time.

**An older setup.** The setting replaces a rule only when it does all that the rule did: every branch of the agents’ worktrees, in the same project and with the same main branch. Hooks go when no remaining rule needs them, and with them the open sessions they reported, because nobody would report the end of those. To edit an agent’s settings, Botmop cuts its entries out of the text and checks that the result means the same as the original without them. The new file then trades places with the old one in a single step. If the old one isn’t what Botmop had read, they trade back.

**The background job.** Turning the setting on installs a job for launchd on macOS or for systemd on Linux, and turning it off removes the job unless a rule still needs it. Botmop saves what it installed in `job.json` and compares the system’s job with that. The job starts at the same random minute of each hour, and on macOS also at login. It runs with a lower processor and disk priority than other programs. Up to 0.3.16, the job on macOS asked for the `Background` class, which made the same work take at least four times as long. The first run after an update finds that description and replaces it from a separate process, because launchd ends whatever a job started once the job goes. If the system refuses the new one, the old one goes on and Botmop tries again a day later. If neither starts, that run shows a notice on the desktop, because no other run would. A description that someone changed stays as it is, and Botmop reports it. A run also leaves the job alone when it can’t lock the folder for jobs, because the job may be another Botmop’s by then. Only Botmop’s own commands go by that lock, so a change that someone makes by hand in the moment while a run replaces the job can be lost. Botmop keeps an edited file in the state folder, under a name that starts with `replaced-`. Someone who turned the job off with `launchctl` just then has to do that again, or use `botmop off`. It uses a path that stays the same after an upgrade. Botmop won’t point it at a download, a temporary folder, a build or one version’s Homebrew folder, or at a link to one of the first three. If the system refuses the job, the job and the setting from before come back. Turning it off leaves a job that a Botmop with another state folder set up since, and stops with an error while systemd doesn’t answer. On Linux without systemd, a person adds one line to cron.

**When something is wrong.** Each run of the job adds to `log.txt`, which drops its older half at 256 KB. The saved check counts how long checks have failed. After a day, the desktop shows one notice. Botmop also notices when the computer was awake for two and a half hours without a check, so sleep doesn’t count.

The check saves why each worktree waits in `last-check.json`. A file named `off` in the state directory asks a running check to stop, put everything back and turn the setting off. An earlier version refuses a journal with the setting, so it can’t drop a part of it.

## Trust boundary

Botmop assumes a trusted machine, Git installation, executable search path, repository and state directory. Its Git commands ignore inherited Git variables and disable hooks, filesystem monitors and lazy fetching. Status and interactive worktree removal use Git’s effective excludes file for the checkout. Folder eligibility uses project rules. Botmop rejects unsupported filters and submodules. A process with the same user privileges can still change state or race the final filesystem check.

The [integration tests](../tests/safety.rs) use temporary repositories, simulated GitHub responses, process snapshots and clocks to reproduce failures and waiting periods offline.
