# Automation

A rule covers one repository and one directory of worktrees, including future checkouts. Choose a directory you control. To clear existing files today, use [one-time cleanup](first-run.md) instead.

## Turn on automatic cleanup

This removes finished Codex and Claude Code worktrees by itself. Your branches stay.

1. Run `botmop` and press `a`.
2. Leave out projects with Space, or add a folder with `f`. Press Enter.
3. Look over the list of worktrees that go now. Space keeps one. Press `y`.

Botmop moves those worktrees aside and deletes them an hour or two later. Press `u` until then to bring them all back.

**After that, it checks every hour.** A worktree goes when its work is merged, no chat or program uses it and it was quiet for three days. Press `+` in step 3 for more days. A merged pull request counts at once, and any other merge after three days in the main branch.

**What waits for you.** A worktree with local changes, a `.env` file, a key or a database stays. So does one while Botmop can’t read the agent’s chats. Other ignored files, such as test reports, are copied for [30 days or the time you choose](safety.md#local-files). Worktrees you made yourself and new projects aren’t covered. The screen tells you about a new project.

**Only you can turn it on.** When a coding agent opens Botmop, it sees the same list but can’t say yes. This stops an accident or an agent’s own initiative. It can’t stop a program that sets out to pass for you.

Press `a` again to see when it last ran, what it removed and what waits. `botmop on`, `botmop off` and `botmop status` do the same [from the command line](cli.md#automatic-cleanup).

| Key | What it does |
| --- | --- |
| `u` | Bring back the selected worktree, or all that were just moved aside |
| Tab | Switch between what was removed and what waits |
| Space | Keep a worktree that waits, or let it go after all |
| `p` | Change the projects |
| `x`, then `y` | Turn it off, put back what is aside and remove the background job. A line for cron is yours to delete |

**The background job.** Botmop installs it for launchd on macOS or systemd on Linux. On a Linux system without systemd, the screen shows one line to add with `crontab -e`. If the job stops, such as after you moved Botmop, the first screen says so and `r` repairs it. Turn automatic cleanup off [before you uninstall Botmop](#remove-botmop). If you added the line for cron, delete it with `crontab -e` as well, because Botmop can’t.

### Move over from rules and session hooks

Turn automatic cleanup on the same way. The list then also says which rules it replaces and which hooks it removes, and the same `y` covers both.

| You have | What happens |
| --- | --- |
| A rule for every branch of an agent’s worktrees, in a project you choose | Automatic cleanup replaces it. A longer wait than three days stays for that project. Worktrees the rule had set aside go back first. |
| A rule for only some branches, for another main branch, for build folders or for your own worktrees | It stays, and the background job runs it. |
| Entries that run `botmop hook` in the settings of Claude Code or Codex | Botmop removes them once no rule needs them. |

**How Botmop edits the settings.** It takes out only its own entries and leaves the order and formatting of everything else. It first saves a copy as `claude-settings.json` or `codex-hooks.json` in its [private folder](safety.md#state-and-privacy). When the file is a link, such as into a repository for your dotfiles, the link stays and Botmop tells you which repository has a change to commit.

Botmop leaves a file alone when it can’t read it, when the agent changed it meanwhile or when it’s Codex’s `config.toml`. It then shows the lines for you to delete.

### Let agents and scripts turn it on

In a script or a coding agent, `botmop on` only shows the list. For cleanup that is already on, it can also wait longer with `--days` and repair what stopped. To let `botmop on --yes` work there, such as in the script that sets up your computers, run this in your own terminal and type `ALLOW`:

```sh
botmop config scripts allow
```

`botmop status` then says who turned automatic cleanup on. Take the permission back with `botmop config scripts deny`. An agent can always look at the status and turn cleanup off.

### Remove Botmop

Run `botmop off` before you uninstall Botmop, because Homebrew can’t remove the background job. `botmop off --everything` also deletes Botmop’s settings, history and copies of local files. Your branches and worktrees stay.

If Botmop is already gone, remove the job yourself. It does nothing without Botmop.

- **macOS:** `launchctl bootout gui/$(id -u)/dev.botmop.hourly`, then delete `~/Library/LaunchAgents/dev.botmop.hourly.plist`.
- **Linux:** `systemctl --user disable --now botmop.timer`, then delete `botmop.timer` and `botmop.service` in `~/.config/systemd/user`.

The rest of this page is about rules for single folders. You don’t need them for automatic cleanup.

## Set up a repository

Run `botmop init` in your main checkout.

1. Choose the directory that contains your linked worktrees.
2. Pick [generated files](#generated-files) or [whole worktrees after a merge](#merged-pull-requests).
3. For files, choose the exact folders, idle period and [cleanup method](first-run.md#choose-how-to-clean). For worktrees, choose [how you merge](#choose-how-you-merge), the branches, target branch and whether to include past merges. Codex and Claude Code worktrees also need an idle period.
4. Review the paths and type `ENABLE` to save the rule locally.

Setup leaves files in place. The rule takes effect the next time `botmop run` executes. If you haven’t scheduled checks on [macOS](#schedule-on-macos) or [Linux](#schedule-on-linux), set them up after reviewing the requirements below.

## Configure a rule directly

The examples below use an existing directory, `~/worktrees/beacon`. Run them from the main checkout. Each command previews a rule. To save it, **replace `--preview` with `--enable`** and type `ENABLE` in the terminal.

### Generated files

```sh
botmop auto outputs --root ~/worktrees/beacon \
  --path dist --path node_modules/.vite --trash --preview
```

This rule moves verified builds and Vite caches to macOS Trash after three quiet days. Files still use space until you empty Trash. On Linux, use `--delete` instead.

- Use `--days 7` to wait a week. Three days is the minimum.
- Replace `--trash` with `--delete` for permanent deletion. Omit both flags to use your saved default or choose a method at approval.
- Add `--downloads` for [supported installations](safety.md#supported-outputs) you can replace.

Botmop looks for these signs at each hourly check.

- **Starts the idle period again:** a file or Git change, a new session, a [chat](safety.md#chats) in the worktree, a program using the worktree or a clock that moves backward. Botmop’s own cleanup doesn’t count.
- **Only delays cleanup:** a check that can’t read open files, or an agent that hides which files it’s using.

**Codex and Claude Code can stay open.** Once every recorded session in a worktree has ended, only activity in that worktree protects it.

Time asleep counts as idle. After more than two hours without a check, Botmop waits for the next one before cleaning, in case you’ve just come back.

### Agent sessions

Before the first interactive worktree removal, and before you approve a rule for [merges on this computer](#merges-on-this-computer), check that both session hooks and the scheduler point to Botmop 0.3.4 or later. Either can upgrade the journal: removal by hand when it starts, and such a rule at its first scheduled removal. A hook before 0.3.0 can’t record starts or ends after the journal upgrade, and updating it later can’t recover missed events. Both also keep a [copy of local files](safety.md#local-files), and a scheduler before 0.3.4 can delete the commit a removed worktree needs while that copy is still kept.

**Codex and Claude Code worktrees need session hooks for automatic cleanup.** In the agent’s settings, configure both `SessionStart` and `SessionEnd` to run `botmop hook` using the absolute path to the executable. See [Codex hooks](https://developers.openai.com/codex/hooks/) or [Claude Code hooks](https://code.claude.com/docs/en/hooks).

Botmop reads the event from standard input.

```json
{
  "hook_event_name": "SessionStart",
  "session_id": "example-17",
  "cwd": "/path/to/worktrees/beacon/example"
}
```

A start protects the worktree. Botmop needs a matching end in the same worktree after you enable the rule. All recorded sessions must end, and the [other checks](safety.md#what-blocks-folder-cleanup) still apply. An idle chat or a completed turn doesn’t count.

**End older sessions first.** Botmop doesn’t know about sessions that started before you enabled the rule. Missing events and reused session IDs can also leave gaps in the record, and Botmop can’t see remote jobs. Use automation only where you control how sessions start and end.

If an agent crashes, its session stays open and protects the worktree. `botmop status` lists open sessions. Make sure no agent is working there, then clear the record.

```sh
botmop clear-sessions <WORKTREE_ID>
```

The idle period starts again when you clear it.

### Choose how you merge

A rule that removes whole worktrees needs to know that the work in them is merged. Each rule accepts one kind of proof.

| Choose | When | Botmop checks |
| --- | --- | --- |
| [Merged pull requests](#merged-pull-requests) | You merge on GitHub | GitHub, for one merged PR with the worktree’s branch and last commit |
| [Merges on this computer](#merges-on-this-computer) (`--local`) | You merge into a branch here, whether you push it later or not | Your own copy of the target branch, for the worktree’s last commit |

### Merged pull requests

This rule covers ordinary Git worktrees. [Codex and Claude Code worktrees](#finished-codex-and-claude-code-worktrees) need a rule of their own. It removes the checkout through Git and keeps the branch. Your Trash preference applies only to generated files.

```sh
botmop auto merged --root ~/worktrees/beacon \
  --prefix agent/ --base main --preview
```

The preview reads local Git settings. To enable the rule, you need a `github.com` origin and a signed-in GitHub CLI (`gh`) with read access. By default, only future merges count. Add `--include-existing` to consider older merges. Both start a new observation period.

1. Botmop checks the origin and GitHub repository ID. Exactly one merged PR into `main` must match the local `agent/` branch and its final source commit. Squash merges can qualify.
2. Botmop skips forks, open PRs on the same branch, reused branches, checkouts created after the merge, incomplete history and failed or ambiguous lookups. [Build and package folders](safety.md#supported-outputs) that pass Botmop’s checks go with the worktree. So do symbolic links that Git tracks. A file outside the worktree that one points to stays. A tracked file can have Windows line endings when the project asks Git for them, as `eol=crlf` does. Empty folders go too. Any other ignored file blocks removal, such as `.env` or your own build output. A rule can [copy build output first](#copy-other-ignored-files) and then remove it.
3. After 24 quiet hours, Botmop checks again, saves a recovery reference and moves the checkout into private storage. **The original path is now vacant.** You have at least an hour to [restore the checkout](safety.md#recovery).
4. On the next check after that hour, Botmop verifies the PR, branch, paths and files again. If they match, Botmop removes the build and package folders and Git removes the rest. Otherwise Botmop holds the checkout for review.

**Rules you approved in 0.1.0 still refuse every ignored file.** To include build and package folders, run `botmop auto disable <RULE_ID>` and approve the rule again.

### Merges on this computer

Add `--local` when you merge without pull requests. Botmop never asks GitHub then, and the repository needs no remote.

```sh
botmop auto merged --local --root ~/worktrees/beacon \
  --prefix agent/ --base main --preview
```

Before you approve such a rule, update the Botmop that your schedule and both [session hooks](#agent-sessions) run to 0.3.4 or later. An earlier version doesn’t know this kind of rule. The rule’s first scheduled removal also upgrades the journal, and a hook before 0.3.0 can’t record sessions after that.

The worktree’s last commit has to be in your local `main` and stay there for three days. A merge commit and a fast-forward both count. Pushing `main` afterwards changes nothing. The other checks, the quiet period and the undo hour are the same as for [merged pull requests](#merged-pull-requests).

Botmop reads the log that Git keeps of each change to `main`. It keeps the worktree and says why in each of these cases.

- **The last commit isn’t in `main`.** A squash, a rebase onto `main` or a cherry-pick makes new commits, so a worktree with the old ones stays. [Review it yourself](first-run.md#remove-a-finished-worktree) to remove it.
- **The merge was undone.** A reset takes the commit out of `main`, and merging it again starts the three days again. After a `git revert`, the message Git writes names the commit it undid, so the worktree stays for you to [review](first-run.md#remove-a-finished-worktree), also once the revert is reverted. Botmop can’t tell a revert with a message of your own, so pin that worktree with `botmop keep <WORKTREE_ID>`.
- **The log doesn’t show when the commit arrived.** Git drops old entries after a while, usually 90 days, and a new clone starts a new log.
- **`main` changed while Botmop checked,** or nobody has committed anything in the worktree.

### Finished Codex and Claude Code worktrees

Add `--agents` to remove the worktrees that Codex and Claude Code leave behind after their work is merged. Branches stay.

```sh
botmop auto merged --agents --any-branch --days 3 \
  --root .claude/worktrees --base main --preview
```

For Codex, use `--root ~/.codex/worktrees`. Add `--local` if you [merge on this computer](#merges-on-this-computer). In `botmop init`, choose the agent’s worktree directory and then the merge option.

**Choose which branches count.** `--any-branch` covers every branch in that directory, whatever the agent called it. To cover only some, use `--prefix claude/` instead. A prefix ends in `/` or `-`, so `worktree-` works too. Botmop takes one rule per directory, and worktrees with another prefix stay. Either way, the work in each worktree has to be merged, and one on the target branch stays.

Do these four things in this order.

1. Update the Botmop that your schedule and session hooks run to 0.3.4 or later. An earlier version skips these worktrees and can save only part of the rule. `botmop status` then asks you to add the rule again.
2. Set up both [session hooks](#agent-sessions), `SessionStart` and `SessionEnd`.
3. Approve the rule. The hooks record sessions only where a rule covers the worktree.
4. End every session that started before that. Botmop has no record of those.

The [merge checks](#choose-how-you-merge) and the undo hour are the same as for other worktrees. Botmop also requires all of these.

- **The sessions are over.** At least one session was recorded in the worktree after you approved the rule, and every recorded one has ended. A worktree without such a record stays.
- **The worktree is quiet** for the number of days you chose. Three is the minimum and the default. A change or a new session starts the count again.
- **Nothing is using it.** A program that runs in the worktree or has a file open there keeps it. Codex and Claude Code can stay open for other work.
- **The Codex app is done with it.** The app keeps a record of each worktree it manages in the worktree’s folder inside `.git`. While that record is there, the worktree stays for the app to remove.

A new session or chat in the worktree during the undo hour stops the removal. [Restore the worktree](safety.md#recovery) to continue in it.

**An idle session that nobody recorded can lose its worktree.** Botmop notices it while its program runs in the worktree or has a file open there, and when [the agent’s own records](safety.md#chats) link an open or recent chat to the worktree. A chat can sit idle without any of these. If that worktree meets every other requirement, Botmop removes it and the chat loses its folder. The commits stay on the branch, and an uncommitted change keeps the worktree. Pin a worktree you want to come back to with `botmop keep <WORKTREE_ID>`.

Two things that agent tools copy from the main checkout can go along. Each has to match it exactly.

- `.claude/settings.local.json` with the same contents as the main checkout’s file
- A `node_modules` link to the main checkout’s own folder, which stays in place

Build and package folders that pass Botmop’s checks go too, as with other worktrees, and so do empty folders. Any other extra file keeps the worktree, such as `.env`, your own notes or edited settings. So does a Swift `.build` folder that holds a dependency’s repository, until you [clean that folder](#generated-files). `botmop status` gives the reason for each worktree it kept. A rule can also [copy other ignored files first](#copy-other-ignored-files) and then remove them.

**A rule keeps the scope you approved.** One without `--agents` never removes a Codex or Claude Code worktree, and one with it never removes any other.

### Copy other ignored files

Your own scripts can leave ignored files that Botmop can’t verify, such as a bundle in `dist` or a generated list of versions. They keep a merged worktree in place. Add `--copy-ignored` to either kind of rule to remove them with it.

```sh
botmop auto merged --agents --any-branch --days 3 --copy-ignored \
  --root .claude/worktrees --base main --preview
```

Botmop copies the files and reads the copy back before it deletes anything. [`botmop restore`](safety.md#local-files) brings them back with the commit. The copy stays for 30 days, unless you choose another time with `botmop config copies`. A folder that its tool marks as a cache with `CACHEDIR.TAG` goes without a copy.

These still keep the worktree.

- **A file that Git neither has nor ignores,** such as new code or notes.
- **A file named like local data or credentials,** such as `.env`, `notes.db` or anything in a `secrets` folder. The [list of names](safety.md#local-data-names) also covers logs, test results and `.wrangler`, where Wrangler keeps local databases. What Wrangler bundles in `.wrangler/tmp`, and its `.wrangler/deploy/config.json`, are copied like other files.
- **A `node_modules` folder that doesn’t pass Botmop’s checks.** Botmop makes no copy of those.
- **A Git repository** inside the worktree, with or without a `.git` folder around it.

Update the Botmop that your schedule and session hooks run to 0.3.7 or later before you approve such a rule. An earlier version keeps these worktrees and can drop the option from the rule.

## Schedule on macOS

Check `botmop status` before scheduling. **Each run processes all enabled rules and queued folders.** The job uses the path to the Botmop executable that generates it, so run these commands from a stable installation.

```sh
mkdir -p ~/Library/LaunchAgents
botmop launchd > ~/Library/LaunchAgents/dev.botmop.hourly.plist
```

If you use `XDG_STATE_HOME`, `CLAUDE_CONFIG_DIR`, `CODEX_HOME` or executables outside the standard macOS and Homebrew paths, set the matching environment variables in the plist before loading it.

```sh
plutil -lint ~/Library/LaunchAgents/dev.botmop.hourly.plist
launchctl bootstrap "gui/$(id -u)" ~/Library/LaunchAgents/dev.botmop.hourly.plist
```

The job runs hourly while you’re logged in. `botmop status` shows when it last ran, what it skipped and why it failed.

## Schedule on Linux

Check `botmop status` before scheduling. **Each run processes all enabled rules and queued folders.** These commands create a systemd service and an hourly timer. They use the path to the Botmop executable that generates them, so run them from a stable installation.

```sh
mkdir -p ~/.config/systemd/user
botmop systemd service > ~/.config/systemd/user/botmop.service
botmop systemd timer > ~/.config/systemd/user/botmop.timer
```

If you use `XDG_STATE_HOME`, `CLAUDE_CONFIG_DIR` or `CODEX_HOME`, or keep Git or `gh` outside the standard paths, add the matching `Environment=` lines to the service before starting the timer.

```sh
systemctl --user daemon-reload
systemctl --user enable --now botmop.timer
```

The timer runs hourly while you’re logged in. `botmop status` shows when it last ran, what it skipped and why it failed. Read earlier output with `journalctl --user --unit botmop`.

## Get reports in Discord or Fluxer

Botmop can post to a channel when a scheduled check cleans something, needs your review or fails. Create a webhook in the channel’s settings, copy its address and run this command.

```sh
botmop config reports
```

Paste the address when asked. Botmop sends a test message and saves the address only if the channel accepts it. Run the command again to switch channels, or add `--remove` to stop.

- **Messages contain** repository, worktree and folder names, sizes and the reason for a failure. Anyone in the channel can read them. Full paths stay on your computer.
- **Quiet checks send nothing.** A failure that repeats every hour is reported once.
- **Keep the address private.** Anyone who has it can post to the channel. Botmop stores it in its private state folder and never prints it.
- **Cleanup doesn’t wait for the message.** If you’re offline, Botmop sends the report after a later check.

Reports use `curl`, which comes with macOS and most Linux systems.

## Change or stop automation

To change one rule, find its ID in `botmop status`, run `botmop auto disable <RULE_ID>` and approve a replacement. Changing your default cleanup method leaves existing rules and queued folders unchanged.

To stop all cleanup, pause Botmop. This cancels the queue and holds staged worktrees for review.

```sh
botmop pause
```

Then unload the job on macOS. Move the plist out of `~/Library/LaunchAgents` to prevent loading at login.

```sh
launchctl bootout "gui/$(id -u)" ~/Library/LaunchAgents/dev.botmop.hourly.plist
```

On Linux, turn off the timer.

```sh
systemctl --user disable --now botmop.timer
```

Use `botmop resume` to restart observation for enabled rules. If you stopped the job, start it again on [macOS](#schedule-on-macos) or [Linux](#schedule-on-linux) to resume hourly checks.
