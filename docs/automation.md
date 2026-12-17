# Automation

A rule authorizes cleanup under one dedicated root in one repository. The scheduler only decides **when to check**. Nothing runs on a timer until you set one up.

Start in the primary checkout. In these examples, `~/worktrees/beacon` already exists and contains only worktrees you intend to enroll.

## Generated files

```sh
botmop auto outputs --root ~/worktrees/beacon --path dist --path node_modules/.vite --preview
```

Review the repository, root and exact paths. To authorize permanent removal, repeat the command with `--enable` and type `ENABLE`.

```sh
botmop auto outputs --root ~/worktrees/beacon --path dist --path node_modules/.vite --enable
```

A path must pass its format checks, remain unchanged under observation for 72 hours and be idle when checked again. A changed fingerprint, a failed check, a backwards clock or a gap longer than two hours restarts observation. A sleeping laptop may need several more days to qualify.

Use `--downloads` when enrolling an installation path. The rule also covers future worktrees under the approved root. Limit it to folders that can always be replaced. The rule does not look up PRs.

## Agent sessions

For scheduled outputs in a Codex or Claude location, Botmop also requires a recorded session release since enrollment. Configure **both** `SessionStart` and `SessionEnd` as command hooks invoking the absolute path to `botmop hook`. Use the agent’s existing hook settings and review its trust prompts. See [Codex hooks](https://developers.openai.com/codex/hooks/) and [Claude Code hooks](https://code.claude.com/docs/en/hooks).

The hook reads JSON on stdin. These are the fields Botmop uses.

```json
{
  "hook_event_name": "SessionStart",
  "session_id": "example-17",
  "cwd": "/path/to/worktrees/beacon/example"
}
```

An observed start protects the checkout. An end must match a recorded session ID in the same checkout. Other recorded sessions still block cleanup. A release cannot override an open process, a lock or local changes. A missing end can leave a hold. A turn ending or an idle chat does not trigger cleanup.

Botmop does not install hooks, read conversations, inspect remote queues or control the desktop apps. Event delivery depends on the agent, settings and launch method. A reused session ID or an unobserved start can make local history incomplete. Reserve automation for roots where you control the session lifecycle. Use [first cleanup](first-run.md) for pre-existing outputs.

## Merged pull requests

This rule is for ordinary Git worktrees under a dedicated root **outside** Codex and Claude storage. Botmop leaves managed checkout retirement to the owning app. Use an origin hosted on github.com and sign in to `gh` with read access to the repository.

```sh
botmop auto merged --root ~/worktrees/beacon --prefix agent/ --base main --preview
```

The preview uses local data. It shows the scope before a GitHub lookup. Enable it with

```sh
botmop auto merged --root ~/worktrees/beacon --prefix agent/ --base main --enable
```

By default the rule covers future merges. Add `--include-existing` to include older PRs. Both start observing from scratch.

1. Botmop records the origin and GitHub repository ID. On each check it looks for one merged PR to the approved base whose final source commit equals the local branch tip. Squash merges can qualify.
2. An open PR on the source branch, a fork, missing history, a new branch lifetime, a failed lookup or ambiguous results block retirement. The checkout must contain only committed, ordinary files. Even ignored outputs and extra empty directories block it.
3. After 24 quiet hours, Botmop repeats the checks, writes a recovery reference and moves the checkout into private staging with Git. The original path becomes unavailable.
4. At the first successful check at least an hour later, Botmop verifies the PR, contents, branch and paths again. A failed final check freezes the receipt. A successful one removes the staged worktree through Git and keeps the local branch.

Run `botmop history` to see receipts. [Recovery](safety.md#recovery) explains what can be restored.

## Schedule on macOS

Run `botmop run` manually first to see what the rules will check. Use a stable installed binary. The generated property list embeds its current path.

```sh
mkdir -p ~/Library/LaunchAgents
botmop launchd > ~/Library/LaunchAgents/dev.botmop.hourly.plist
plutil -lint ~/Library/LaunchAgents/dev.botmop.hourly.plist
launchctl bootstrap "gui/$(id -u)" ~/Library/LaunchAgents/dev.botmop.hourly.plist
```

This installs one hourly job for your logged-in user. It uses the default state directory and standard system and Homebrew paths. If your shell sets `XDG_STATE_HOME` or uses custom executables, set matching values in the plist before loading it. Use `botmop status` to check the last run.

To stop and unload the job, run

```sh
botmop pause
launchctl bootout "gui/$(id -u)" ~/Library/LaunchAgents/dev.botmop.hourly.plist
```

Move the plist out of `~/Library/LaunchAgents` if you want to prevent loading at login. Pausing cancels queued items and freezes staged retirements. `botmop resume` restarts observation for enabled rules. Revoke a specific rule with `botmop auto disable <RULE_ID>`.
