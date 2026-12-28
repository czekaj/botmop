# Automatic cleanup

Botmop can remove finished Codex and Claude Code worktrees by itself. Your branches stay.

## Turn on automatic cleanup

1. Run `botmop` and press `a`.
2. Leave out projects with Space, or add a folder with `f`. Press Enter.
3. Look over the list of worktrees that go now. Space keeps one. Press `y`.

![Three finished worktrees go now. After that, Botmop checks every hour for worktrees that are merged, unused and quiet for three days.](media/automatic-review.png)

**Watch each worktree go.** Botmop checks every one again, moves it aside and shows what it is doing. The list stays as the result, with the reason beside a worktree that stays.

![Botmop is setting eight worktrees aside. It compares the files of the largest one, 1.0 of 2.7 GB. Two others are checked and up next, and one stays because it has local changes.](media/automatic-working.png)

- **Leave the screen** with Esc. The work goes on, and `a` brings the list back.
- **Stop early** with `q` or by closing the window. Botmop finishes the worktree it is moving. The rest stays in place, and the next hourly run goes on with it.

Botmop deletes what it set aside an hour or two later. The time your computer sleeps doesn’t count toward that hour. Press `u` until then to bring it back. That works at any time, also while Botmop is at work. It goes on without that worktree and keeps it from then on.

**If Botmop is already deleting the worktree**, `u` stops that. Your commits and [local files](safety.md#local-files) come back, and Botmop says which folders are missing, such as packages to install again.

**After that, it checks every hour.** A worktree goes when its work is merged, no chat or program uses it and it was quiet for three days. Press `+` in step 3 for more days.

**Worktrees with something to lose wait for you.** That means local changes, a `.env` file, a key or a database.

## See what it did

Press `a` again.

![Automatic cleanup is on. It has removed four worktrees, and four others wait with a reason each.](media/automatic-status.png)

| Key | What it does |
| --- | --- |
| `u` | Bring back the selected worktree, or all that were just moved aside, also while Botmop is at work |
| Tab | Switch between what was removed and what waits |
| Space | Keep a worktree that waits, or let it go after all |
| `p` | Change the projects |
| `r` | Repair what stopped, such as after you moved Botmop |
| `x`, then `y` | Turn it off and put back what is aside. This also removes the background job, unless [a rule or a queued folder](rules.md) still needs it. |

`botmop on`, `botmop off` and `botmop status` do the same [from the command line](cli.md#automatic-cleanup).

## How it decides

- **Merged.** A merged pull request counts at once, if the GitHub CLI (`gh`) is signed in. Any other merge counts after three days in the main branch.
- **Unused.** Botmop reads from [the agents’ own records](safety.md#chats) which chats are open and when each was last used, never what was said. It also looks for programs with open files there. While it can’t read an agent’s records, that agent’s worktrees wait.
- **Quiet.** A file or Git change, a chat or a program starts the days again. Time asleep counts, but after a break of more than two hours Botmop first waits for one more check.
- **Local files.** Test reports, logs and other ignored files are copied for [30 days or the time you choose](safety.md#local-files). Builds, packages and caches that Botmop can verify go without a copy, but logs and test reports in a cache are copied.
- **Yours.** Worktrees outside the agents’ folders, such as `.claude/worktrees`, stay. So do projects you haven’t added, and the screen tells you about a new one.

**A chat without a record can lose its folder.** This takes a chat that left no record and sat idle for three days in a worktree that meets everything else. Its work was merged, the branch stays and `u` brings the folder back.

**The background job** runs through launchd on macOS or systemd on Linux. It lets your other programs go first. When a new version needs another job, the next run replaces it. On a Linux system without systemd, the screen shows one line to add with `crontab -e`, and to delete there when you turn cleanup off.

## Move over from rules and session hooks

Turn automatic cleanup on the same way. The list then also says which rules it replaces and which hooks it removes, and the same `y` covers both.

| You have | What happens |
| --- | --- |
| A rule for every branch of an agent’s worktrees, in a project you choose | Automatic cleanup replaces it. A longer wait than three days stays for that project. Worktrees the rule had set aside go back first. |
| A rule for only some branches, for another main branch, for build folders or for your own worktrees | [The rule](rules.md) stays, and the background job runs it. |
| Entries that run `botmop hook` in the settings of Claude Code or Codex | Botmop removes them once no rule needs them. |

**How Botmop edits the settings.** It takes out only its own entries and leaves the order and formatting of everything else. It first saves a copy as `claude-settings.json` or `codex-hooks.json` in its [private folder](safety.md#state-and-privacy). When the file is a link, such as into a repository for your dotfiles, the link stays and Botmop tells you which repository has a change to commit.

Botmop leaves a file alone when it can’t read it, when the agent changed it meanwhile or when it’s Codex’s `config.toml`. It then shows the lines for you to delete.

## Let agents and scripts turn it on

**Only you can say yes.** In a script or a coding agent, `botmop on` only shows the list. For cleanup that is already on, it can also wait longer with `--days` and repair what stopped. This stops an accident or an agent’s own initiative. It can’t stop a program that sets out to pass for you.

To let `botmop on --yes` work there, such as in the script that sets up your computers, run this in your own terminal and type `ALLOW`:

```sh
botmop config scripts allow
```

`botmop status` then says who turned automatic cleanup on. Take the permission back with `botmop config scripts deny`. An agent can always look at the status and turn cleanup off.

## Get reports in Discord or Fluxer

Botmop can post to a channel when a scheduled check cleans something, needs your review or fails. Create a webhook in the channel’s settings, copy its address and run this command.

```sh
botmop config reports
```

Paste the address when asked. Botmop sends a test message and saves the address only if the channel accepts it. Run the command again to switch channels, or add `--remove` to stop.

- **Messages contain** repository, worktree and folder names, sizes and the reason for a failure. Anyone in the channel can read them. Full paths stay on your computer.
- **Quiet checks send nothing.** A failure that repeats every hour is reported once.
- **Keep the address private.** Anyone who has it can post to the channel. Botmop stores it in its private state folder and never prints it.
- **Cleanup doesn’t wait for the message.** If you’re offline, Botmop sends the report after a later check. Up to five messages wait, and `botmop history` shows every cleanup.

Reports use `curl`, which comes with macOS and most Linux systems.

## Remove Botmop

Run `botmop off` before you uninstall Botmop, because Homebrew can’t remove the background job. The job stays while you have [rules or queued folders](rules.md). `botmop off --everything` removes it with them, and also deletes Botmop’s settings, history and copies of local files. Your branches and worktrees stay.

If Botmop is already gone, remove the job yourself. It does nothing without Botmop.

- **macOS:** `launchctl bootout gui/$(id -u)/dev.botmop.hourly`, then delete `~/Library/LaunchAgents/dev.botmop.hourly.plist`.
- **Linux:** `systemctl --user disable --now botmop.timer`, then delete `botmop.timer` and `botmop.service` in `~/.config/systemd/user`.
