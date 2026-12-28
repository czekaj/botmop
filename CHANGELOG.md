# Changelog

## 0.3.25

- **Let a finished worktree go with an install from pnpm 10.13 to 10.28.** Up to 10.28.2, pnpm writes its record of the install in another form, and Botmop couldn’t read that. So each such worktree stayed in automatic cleanup, and the page that asks you to confirm a removal always warned you. Botmop now reads this record too and [compares every file](https://github.com/czekaj/botmop/blob/main/docs/safety.md#pnpm) with the list in pnpm’s store before anything goes, as it does for newer versions. When that list lacks a package, the install stays. The page warns you only when Botmop can’t read the record or a file gives it a reason. With `nodeLinker: hoisted`, a removal brings back [the packages you changed](https://github.com/czekaj/botmop/blob/main/docs/safety.md#your-changes), and automatic cleanup still keeps such an install. An install from an earlier version stays as before.
- Keep an install when someone changed one of its pnpm 10 commands to start another program. Botmop missed that when the file that the command runs has no first line that names its program.
- Keep a finished worktree when pnpm’s record of its install doesn’t say where pnpm’s store is. Without the store, Botmop can’t find your edit in a package, and automatic cleanup used to take the worktree and only noted that it couldn’t confirm every file.
- Hear in your chat that the hourly check failed, also when a long report had no room for it. Botmop took it for told and said nothing more while the same failure went on. A long report now comes in more than one message, and up to five messages wait when there is no connection. When there are more reasons than fit in a message, you now get the first ones, and a new message when any of them changes. The message used to leave out all of them. And when the check fails because Botmop can’t write one of its files, you hear that once and no longer every hour, as long as it can still note that it told you.
- Hear in your chat about a worktree that came back without all of its files, also when an earlier report that it was set aside is still waiting to be sent.

## 0.3.24

- **Stop automatic cleanup from deleting your edit in a pnpm package that has an install script, such as `esbuild`.** Versions up to 0.3.23 had this fault, with pnpm 11 and newer. pnpm runs such a script only when the project allows it, but Botmop took any changed or added file in the package for the script’s work. After another `pnpm install` it deleted the edit with the finished worktree and kept no copy. Its log only said that it couldn’t confirm every file. Any package that [isn’t as pnpm’s store lists it](https://github.com/czekaj/botmop/blob/main/docs/safety.md#pnpm-store-index) now keeps the worktree. So does one that its script really changed when pnpm made no note of it, as with `sideEffectsCache: false`. You can still remove such a worktree yourself, and the page warns you first.
- Keep an edit in a pnpm package that didn’t change the file’s size. After another `pnpm install`, Botmop used to miss it: automatic cleanup deleted it with the finished worktree, and the page that asks you to confirm a removal didn’t warn you. Botmop now [reads every file and compares it](https://github.com/czekaj/botmop/blob/main/docs/safety.md#pnpm) with the list in pnpm’s store before anything goes, whatever its date. For your own removals it does that before the page asks you, and shows how far it is.
- Get what you changed in a pnpm install with `nodeLinker: hoisted` back when you remove its worktree, also when you installed again after your edit. With pnpm 10.29.1 or newer, Botmop now asks pnpm’s store about each file. The page used to warn you about every such install. It now [names the packages you changed](https://github.com/czekaj/botmop/blob/main/docs/safety.md#your-changes), and says nothing when you changed none.
- Let a finished worktree go with an install from pnpm 10.29.1 or a later pnpm 10. Botmop now reads the store of those versions and the command files they write, so it can tell what is pnpm’s. Nearly every worktree with a pnpm 10 install used to stay in automatic cleanup, and the page that asks you to confirm a removal always warned you. That is still so for an install from an earlier version, because Botmop can’t read its record. An install with `nodeLinker: hoisted` still stays in automatic cleanup too, whatever the version.
- Let a finished worktree go when only a saved patch is left in it. `pnpm patch-commit` leaves the folder that you edited in `node_modules`, and automatic cleanup used to keep the worktree because of it. Botmop now [checks that the patch is saved](https://github.com/czekaj/botmop/blob/main/docs/safety.md#pnpm-patches) and that Git tracks its file. A patch that you haven’t saved still keeps the worktree.
- Remove a worktree on a Mac when a folder with an accent in its name holds a `node_modules` that you changed something in. Git and the disk can spell such a name in two ways. So the page didn’t name your change, though the removal copied it. When Botmop couldn’t confirm every file there either, the removal stopped every time.
- Close a cleanup for good with `botmop discard` when automatic cleanup put a worktree back without all of its files. For a day, each check used to go on with it.
- Hear in your chat about a worktree that came back without all of its files, also when Botmop was stopped right after it put it back.

## 0.3.23

- Get more of what you added or changed in `node_modules` back when you remove a worktree. Botmop now also copies a package you added yourself to a Bun install with the older lockfile, `bun.lockb`, and what you changed deeper in an install that has some of its packages in Git. Both used to go without a warning. When Bun’s cache lacks more than half of a large install’s packages, Botmop can’t tell which ones are yours, and the page that asks you to confirm warns you instead.
- Keep your version of a local file when automatic cleanup stops partway and a different file is in its place. Botmop puts the worktree back but never overwrites that file. It used to delete its copy of your version after 30 days, though nobody had chosen between the two. It now [keeps the worktree and the copy](https://github.com/czekaj/botmop/blob/main/docs/safety.md#stopped-removal) until every file is back or you decide, as it already does for rules. The screen and `botmop status` now say that the worktree is back without all of its local files, and `botmop status` names the commands.
- Know before you remove a worktree when you put more of your own folders beside pnpm’s packages than Botmop copies. The page that asks you to confirm now [warns you](https://github.com/czekaj/botmop/blob/main/docs/safety.md#your-changes).
- Keep a worktree when Electron’s download leaves its cache while Botmop copies your files. Without the download, Botmop can’t tell whether you changed the program. It now stops and removes nothing, and the page warns you the next time.
- Remove a worktree with a changed Electron program when a second download of the same version is damaged. Botmop now skips the damaged one. It used to stop every time.
- Read that nothing was removed when Botmop can’t check its copy of your files. The error used to name only the cause.

## 0.3.22

- Get a package you are patching back when you remove its worktree. `pnpm patch` keeps your edits in `node_modules` until you save them, and Botmop used to delete them with the packages. It now [copies them](https://github.com/czekaj/botmop/blob/main/docs/safety.md#pnpm-patches) like your other local files, says so before you confirm, and `botmop restore` brings them back.
- Get what you changed or added in `node_modules` back when you remove a worktree. Botmop used to delete an edited package, or a folder you put beside the packages, with the rest. It now [copies what may be yours](https://github.com/czekaj/botmop/blob/main/docs/safety.md#your-changes) in npm, Yarn and Bun installs, also after `bun patch` and in each project of a workspace. It names what you changed before you confirm. `botmop restore` brings it back and reminds you to save it before you install again, because most package managers undo it.
- Get a package that you edited after `yarn unplug` back when you remove its worktree. Botmop copied the rest of `.yarn` and left out the packages in `.yarn/unplugged`. It now copies them like your other local files, and `botmop restore` brings them back.
- Read on the page that asks you to confirm a removal that everything in `node_modules` goes. It used to say “packages”.
- Keep a finished worktree when you changed a file in one of its npm packages. After another `npm install`, automatic cleanup used to delete the change with the worktree and say nothing. Botmop now [finds the file by its date](https://github.com/czekaj/botmop/blob/main/docs/safety.md#npm-dates), keeps the worktree and says why. When it can’t tell your change from the work of npm or the package’s own install script, it says so in its log and in `botmop history` while you can undo it, and copies the package, so `botmop restore` brings it back after that too.
- Let a finished worktree go after you started Electron in it. Electron downloads its program into `node_modules` after the install, and automatic cleanup used to keep the worktree because of that. In an npm install, Botmop now [compares every file of that program](https://github.com/czekaj/botmop/blob/main/docs/safety.md#electron) with the download that Electron keeps in its cache. A file you changed or added there still keeps the worktree, and so does a download that is gone from the cache.
- Know before you remove a worktree when an edit in its packages may be gone for good. Botmop has no copy of a file it can’t confirm, such as an edit in a pnpm package. The page that asks you to confirm now warns you, and Botmop says so again after the removal, in `botmop history` and after `botmop restore`, as it already does for automatic cleanup.

## 0.3.21

- Open the cleanup review even when one project’s disk has stopped answering. Botmop gives each Git command there a minute, names the worktrees whose commits it couldn’t read, and shows its answers for all the others.
- See a commit that a chat made after the scan. The review now lists each project’s commits again when it opens, so its warning about unmerged commits includes the newest ones. When Git can’t list them, the review says that Botmop couldn’t check for newer ones.
- Keep a file you edited when your project tells Git to compare less. With `core.checkStat=minimal` or `core.trustctime=false`, a file swapped for another one of the same size and time used to pass as unchanged.
- Keep a file you wrote in the last second of a build or install. Botmop used to compare whole seconds, so such a file passed as part of the npm install or the Vite, VitePress or Swift build.
- Get local files back only in the worktree they came from, also on Linux. Linux can give a new folder the number of a deleted one, and restore could take a worktree made again at the same path for the old one. Botmop now also notes when each folder was made.
- Go back to an earlier version and keep using Botmop. One entry about a folder type from a newer version used to stop every command. From this version on, Botmop leaves such an entry and its folder as they are, names the version to install for it, and goes on with the rest.
- Change your mind about an install on the cleanup screen. Unselect it, and the caches inside it come back as you had them. They used to be gone from the list until you opened the screen again.
- Clean a Vite build when a folder that a plugin added to it changed up to a minute after the last file. It used to stay protected. A file written after the build still protects it.
- Keep a pnpm install that holds a file you copied into one of its packages, however old the file looks. Botmop now checks each file against the list in pnpm’s store. One that isn’t there, or has another size, keeps the install. When [the store can’t confirm every file](https://github.com/czekaj/botmop/blob/main/docs/safety.md#pnpm-store-index), such as with pnpm 10, the cleanup screen says so. Automatic cleanup still takes such an install. It now says so in its log and in `botmop history` while you can undo it, and `botmop restore` says so too.
- Let finished worktrees go on Linux when their packages are shared with the store of pnpm 11 or newer. On most Linux disks pnpm doesn’t copy its files into `node_modules`: the install and the store in your home folder share them. Automatic cleanup used to keep every such worktree. Now only the install goes, and the files [stay in pnpm’s store](https://github.com/czekaj/botmop/blob/main/docs/safety.md#pnpm-hard-links). Cleaning the install alone frees little space, and Botmop shows that size. An install still stays, with its worktree in automatic cleanup, when even one of its shared files isn’t the store’s or Botmop can’t read the store.
- Look up [what a version number promises](https://github.com/czekaj/botmop/blob/main/CONTRIBUTING.md#versions) to your scripts, and [where to ask](https://github.com/czekaj/botmop/blob/main/CONTRIBUTING.md#questions) about Botmop.

## 0.3.20

- Get local files back only in the worktree that `botmop restore` checked. If another folder takes its place meanwhile, that one gets nothing, restore stops and the copy stays.
- Restore thousands of local folders without slowing down. Each new folder used to take longer than the one before. A folder also gets its own settings back when restore was stopped just as it made it.
- Get a worktree back when its scheduled removal stops partway. It used to stay set aside as “Held”, and the log didn’t say how to bring it back. Botmop now puts it back in its folder and names the builds and packages that had begun to go. When something else is in that folder, the log and `botmop status` say so and give you the command, such as `botmop restore R000001`.
- Use a removed worktree’s path again without its last session in the way. A session that started just before the removal used to hold every new worktree there until you ran `botmop clear-sessions`.
- Let a finished worktree go when its `node_modules/.cache` holds a link to a shared folder. Projects put one there to share a browser download between checkouts, and it used to keep the worktree and its install. Botmop deletes only the link and never opens what it points to, so the shared folder stays as it is. A link that leaves the install from any other place still keeps it.

## 0.3.19

- Remove a finished worktree that Finder left a `.DS_Store` in. Finder writes one when someone opens the folder, and a rule without `--copy-ignored` used to keep the worktree because of it. Automatic cleanup and every other rule did too when only your personal Git settings ignore the file. Botmop checks that the file starts the way Finder’s does, and copies it like your other local files. It treats a link or another file with that name as before. Rules you approved in 0.1.0 still refuse every ignored file.

## 0.3.18

- Keep every Git repository inside a worktree. Botmop didn’t notice a bare one, which has no `.git` folder around it. A cleanup could delete it with the worktree, an install or a build folder, along with commits that were nowhere else. Botmop now keeps the worktree and its folders and says “Holds another Git repository”.
- Cut the output of a command short, such as `botmop status | head`, without a crash.
- Get your full hour to undo when your computer sleeps. The hour counts only the time the computer was awake.
- Keep the rest of the queue when Botmop has to stop partway through one folder. It used to drop the folders after it, and now says how many stay queued.
- Close a cleanup that stopped before it moved anything with `botmop discard`, also after a new commit. Such a worktree was left out of every later cleanup.
- Bring a folder back after a new commit or a branch change in its worktree. Restore used to say “checkout changed”.
- Bring a folder back even if `botmop restore` was stopped halfway. The cleanup that was on that folder, or the next run, finishes it. `botmop discard` stops for it too, instead of deleting the rest.
- See the right history on Linux when Botmop was stopped just after it deleted a folder. A new build in that place could look like the old folder, and restore said that it was back.

## 0.3.17

- Undo at any time during the undo hour, also while the hourly run is at work. Press `u` or run `botmop restore`, and the worktree is back within a few seconds. The run goes on without it, and Botmop keeps it from then on.
- Bring back one worktree while others are still being set aside. Choose it with `↑` `↓` and press `u`.
- Stop a deletion that has begun. Your commits and local files come back, and Botmop names the folders that were already going, such as `node_modules`. When the worktree has just been deleted, Botmop makes it again from its last commit and says so.
- Wait less for the hourly run on a Mac. Botmop asked macOS for its slowest kind of background work, which made the same work take at least four times as long. It now runs at normal speed and lets your other programs go first. The first run after the update changes the background job by itself.
- Wait less for a deletion too. Botmop asks GitHub while it compares the files, and stays in a folder until all its files are gone. It used to find its way there again for each file. Every check is still there.
- Get everything back when Botmop was stopped just as a worktree or folder moved back. Its history then said that it was deleted. The next run or `botmop restore` now finishes that, with the worktree’s local files.

## 0.3.16

- See what Botmop does while it sets worktrees aside. A list shows each worktree with its size, what happens to it now and how far that is, such as `Comparing files  1.2 of 2.7 GB`. One that stays has the reason beside it. The list stays as the result.
- Leave while the work goes on. Esc takes you back to the worktree list, and `a` brings the work back. `q` or closing the window finishes the worktree that is being moved. The rest goes on at the next hourly run, and Botmop says at what time.
- See which worktrees were left when you come back after quitting early.
- Wait less after the `y`. Botmop reads every file in full twice for each worktree, once before the move and once after. It used to read them three times. It also asks GitHub while it reads, and looks at the next worktrees while one is moved. Every check is still there.
- See the same list when you remove finished worktrees, clean folders, undo, or turn automatic cleanup off. A scan names the worktree it is on.
- Follow a command that takes a while, such as `botmop on`, `clean`, `restore` or `run`. The current step shows below your prompt, or as one line for each worktree with `--plain` or `--no-motion`. Scripts and `--json` get the same output as before.
- Read that undo has to wait while another Botmop command is at work, instead of an error after pressing `u`.
- Stop `botmop run` with Ctrl-C without losing anything. It finishes what it is moving, keeps the queued folders it didn’t reach, and leaves the rest to the next run.

## 0.3.15

- Remove a finished worktree in one step when it holds a Swift build folder. Before, you had to clean `.build` first and then remove the worktree. Automatic cleanup and rules take such a worktree too. They used to keep it until you cleaned `.build` yourself.
- Clean a Swift package’s `.build` when a dependency uses Git submodules, as packages around a C library often do. Botmop checks each submodule the way it checks the dependency, and keeps the folder if someone changed a file or made a commit in one.
- Keep a `.build` when someone made a Git repository inside one of a dependency’s own folders, or a bare one among the build’s files. Botmop missed those and cleaned the folder with them.
- See what is wrong with a Swift build folder when it keeps a worktree from automatic cleanup or a rule, such as a dependency that was changed.
- Read in the command guide what `ignored` in `--json` means when Git couldn’t be asked.

## 0.3.14

- Nothing changes in how Botmop works. This version comes with a new guide.
- Turn on automatic cleanup from the README alone. It has the three steps, a picture of the list you say yes to, and how to undo or stop it.
- Read about automatic cleanup on one short page: what goes, what waits, moving over from an older setup, and removing Botmop. Rules for build folders and your own worktrees have a page of their own.
- See the current screens in the pictures and the video. The old ones said that removing a worktree deletes ignored files for good, but since 0.3.4 Botmop copies local files first.

## 0.3.13

- Move over from rules and session hooks with the same `y`. When you turn automatic cleanup on, it replaces your rules for the agents’ worktrees in the projects you choose, and the list says which. A longer wait stays. Rules for some branches, for build folders or for your own worktrees stay as they are.
- Let Botmop remove its old hooks from Claude Code and Codex, once no rule needs them. It takes out only entries that run `botmop hook`, keeps a private copy of the file and leaves everything else in its place and form. If the file is a link into a repository, the link stays and Botmop says that there is a change to commit.
- See which lines to delete yourself when Botmop can’t edit a settings file, such as one that isn’t valid JSON or that the agent changed meanwhile. Botmop leaves the file alone then.
- Stop waiting for sessions that a hook reported as open, once the hooks are gone. Nobody would report their end, and the agents’ own records show which chats are open.

## 0.3.12

- Turn automatic cleanup on, off and check on it from the command line with `botmop on`, `botmop off` and `botmop status`. They do what the screens do. `botmop on` shows the same list and asks once, `--project` and `--days` narrow it, and `botmop off` never asks.
- See in `botmop status` whether automatic cleanup works, who turned it on, when it runs next, what it removed and why each worktree waits. The command fails when automatic cleanup does, so a script notices. `botmop status --json` has the same under `automatic`.
- Decide whether agents and scripts may turn it on. `botmop on --yes` refuses there until you run `botmop config scripts allow` in your own terminal. Until then they can only look at the list. They can always turn cleanup off.
- Delete everything Botmop keeps with `botmop off --everything`, after you type `DELETE`. It leaves files that aren’t Botmop’s, and refuses while a worktree is still set aside or came back without all of its local files.
- See after a Homebrew install or upgrade how to turn automatic cleanup on, and that `botmop off` comes before uninstalling.
- Find out about `botmop on` from `botmop init`, `botmop auto merged --agents`, `botmop launchd` and `botmop systemd`. They keep working as before.

## 0.3.11

- Turn on automatic cleanup with three keys. Press `a` in `botmop`, choose your projects with Enter, look over the list and press `y`. Botmop then checks every hour and removes Codex and Claude Code worktrees that are merged, unused and quiet for three days. Your branches stay.
- Leave the setup to Botmop. It installs its own background job, repairs it with `r` when it stops, and removes it when you turn automatic cleanup off with `x`. It needs no session hooks and no rule for each folder. On Linux without systemd, you add one line with `crontab -e` and delete it when you turn cleanup off.
- See when it last ran, what it removed and what waits, with `a` again. `u` brings worktrees back: all of them in the first hour, and later one at a time with the local files Botmop copied.
- Keep a worktree with a `.env` file, a key or a database until you decide. Test reports, coverage and logs are copied for 30 days, or the time you chose, and then go.
- Say yes yourself. When Codex or Claude Code opens Botmop, it can look at the list but can’t turn automatic cleanup on.
- Hear about a new project once. It waits until you add it.
- Show more worktrees in the list. The gaps between lines go away when the list needs the room.
- Show “In use” or “Open chat” for a worktree that was also used recently. The list said “0 of 3 days idle” before.
- Clean large installs in less time. Botmop reads several files at once when it checks what they hold.
- Say “Has packages that Botmop can’t verify” when a worktree stays because of files in `node_modules` that no install accounts for. It read “Extra files or directories” before.
- Say “Git tracks a file over 128 MB, which Botmop doesn’t check” for such a worktree. It read “metadata file too large” before.
- Stay on this version or a later one while automatic cleanup is on. Botmop 0.3.8 and earlier refuse to open a journal with this setting, and 0.3.9 and 0.3.10 have no screen to see it or turn it off. Rules you approved before keep working, and the new background job runs them too.

## 0.3.10

- Nothing changes in how Botmop cleans up. This version prepares the background job for automatic cleanup, and no command or screen installs it yet.
- On Linux with Homebrew, `botmop systemd service` now prints a path that stays the same after an upgrade. It printed the folder of one version before, which Homebrew deletes later, so the hourly check could stop. If you set up the timer with an earlier version, run `botmop systemd service` and copy its `ExecStart=` line into `~/.config/systemd/user/botmop.service`. Keep the other lines, such as an `Environment=` you added. Then run `systemctl --user daemon-reload`.
- `botmop systemd` and `botmop launchd` warn when Botmop runs from a download, a temporary folder or a build, because the job stops when that folder goes.

## 0.3.9

- Nothing changes for you in this version. It prepares automatic cleanup, one setting that will remove finished Codex and Claude Code worktrees without rules or session hooks. No command or screen turns it on yet, and rules you approved work as before.

## 0.3.8

- Hold a worktree while a Claude Code or Codex chat is open in it, and count a recent chat like a recent change. Botmop reads this from the records both agents keep, so it needs no hooks and covers older chats. It reads folder names, dates and which chats are open, never what was said, and it never writes to an agent’s folder. The list shows “Open chat” for such a worktree.
- Stop a cleanup or a scheduled removal when a chat starts in the worktree meanwhile, including during the undo hour.
- Say so when Botmop can’t read an agent’s chats, such as after an update changed how the agent keeps them. Cleanup works as before then, so look for open chats yourself.
- Rules you approved for agent worktrees still need the session hooks. A chat now restarts their quiet period too.
- If you schedule Botmop, check that the job runs this version. If you set `CLAUDE_CONFIG_DIR` or `CODEX_HOME`, add it to the job too, or the job looks for chats in the usual folder. Then load the job again: on a Mac with `launchctl bootout gui/$(id -u)/dev.botmop.hourly` followed by the `launchctl bootstrap` command from the guide, and on Linux with `systemctl --user daemon-reload`.

## 0.3.7

- Clean a pnpm install that still holds packages from an earlier one. pnpm leaves them for about a week after an update, and neither lockfile lists them. They go with the install when only other packages link to them. A project that still links to one, a package that only one lockfile lists, and a write after the install keep the folder. So does a store in the install that notes other checkouts using it. Such an install read “Installed packages differ from the lockfile” before.
- Remove a finished worktree that holds other ignored files, once Botmop has copied them. Your own scripts can leave some that Botmop can’t verify, such as a bundle in `dist`. Add `--copy-ignored` to `botmop auto merged`. `botmop restore` brings the files back with the commit while Botmop keeps the copy, which is 30 days unless you change it. A file named like local data or credentials, such as `.env` or one in `.wrangler/state`, still keeps the worktree. So do an untracked file, an install that Botmop can’t verify and a Git repository inside. Rules you approved earlier keep refusing every such file. Update the Botmop that your schedule and session hooks run before you approve such a rule.
- Let empty folders go with a finished worktree. A rule used to keep a worktree for an empty folder that an agent or a tool left behind.
- Remove a finished worktree in a project that asks Git for Windows line endings in some files, such as `*.ics text eol=crlf`. A rule used to keep every such worktree with “Tracked files changed”. A file with both kinds of line ending still does.
- Clean an npm install whose packages have folders named like local data, such as `Log` or `key`. A file named like that, such as `notes.db`, still keeps the install.
- Clean an npm install with packages that another package brings in its own download. npm records no checksum for those, so the install read “Installed packages differ from the lockfile”.
- Let a sample of its settings that a package ships, `.env.sample` or `.env.example`, go with an npm or pnpm install. It used to keep the install with “Local data or credentials inside”. It has to be beside the package’s `package.json` and no newer than the install. Any other `.env` file still keeps the install.
- Read the browser list of a Playwright that pnpm installed when its `node_modules/playwright-core` link leads into `.pnpm`. A list that is there but can’t be read now keeps the browser folder with “No Playwright browser list”.

## 0.3.6

- Clean a pnpm install whose packages are in a store that several checkouts share, as pnpm keeps them with `virtualStoreType: global`, such as in the main checkout. The worktree’s install then holds only links into that store, commands and pnpm’s records. The store has to be the one pnpm’s record names, and each link and command has to lead to a package in it that both lockfiles list. Cleaning removes the links and leaves the store. Such an install read “The install record is empty or from a version Botmop can’t read” before. A store Botmop can’t place, or a package missing from it, now has a reason of its own.
- Let pnpm’s records of the scripts it ran across a workspace go with the install. `pnpm --recursive run` keeps them in `node_modules/.pnpm-task-run-state-v1`. Each file there has to have pnpm’s name and contents, and any other file in that folder keeps the install. A run that stopped can’t carry on after cleaning, so pnpm runs its scripts again from the start.
- Let a config file that Vite bundled and didn’t get to delete go with an npm or pnpm install, in a project that lists Vite or Vitest. Vite writes it to `node_modules/.vite-temp` and leaves it there when it stops partway.
- Let Miniflare’s `node_modules/.mf/cf.json` go with an npm or pnpm install, in a project that lists Wrangler, Miniflare or the Cloudflare Vite plugin. It holds what Cloudflare told Miniflare about where its requests come from, and Miniflare fetches it again.
- Clean a Playwright browser folder copied from another checkout, such as the main one. A copy still names that checkout’s Playwright in `.links`. It passes when that checkout has its own folder in the same place, which names the same Playwright. While that Playwright is still there, each browser it uses that the copy holds has to be complete in the other folder. Each browser in the copy has to be one that this checkout’s Playwright uses, or one that is complete in the other folder. A browser there counts only in a folder of its own, not a link to this one’s. Botmop only reads the other folder. An entry for a checkout without such a folder still keeps this one.
- Recognize the entries that Playwright installed with pnpm writes in `.links`, which name it inside `node_modules/.pnpm`, and read its list of browsers there. Such an entry for this checkout’s own Playwright used to keep the folder.
- Recognize the folder Playwright names for a browser built for one kind of computer, which its list gives under `revisionOverrides`, such as `webkit_mac13_arm64_special-2140`. Such a folder used to keep the browser folder. A list with a browser that has no name or revision now keeps it with “No Playwright browser list”.

## 0.3.5

- Clean pnpm installs. Botmop reads pnpm’s record of the install and its copy of the lockfile, and never runs pnpm. Each package in `node_modules/.pnpm` has to be one that the tracked `pnpm-lock.yaml` lists with the same registry checksum. Links have to lead to those packages or to the workspace’s own projects, and each command in `.bin` has to run a file its package names. Cleaning removes the links and leaves the projects they lead to. A store that pnpm keeps inside `node_modules` goes with it. A file in a place where pnpm writes none, a package the lockfile doesn’t list or a write after the install keeps the folder, down to the nanosecond. So does a file named like local data, such as `notes.db`, though a package’s folder may be called `db`. Inside a package’s folder Botmop goes by where and when each file was written, as it does for npm. An old file you copy into a package, keeping its date, can pass and be deleted with the install, so keep your own files out of `node_modules`.
- Clean a pnpm project’s install before its workspace’s when you choose both, so the project’s check can still read the workspace’s record. Like npm installs, they start unselected, and `--downloads` checks them. A scheduled rule can now remove a finished worktree that holds one.
- Leave a pnpm install alone when its files are hard links to a store in your home folder, as pnpm usually makes them on Linux. On macOS pnpm copies the files, and those pass.
- Keep a worktree that the Codex app still manages. The app keeps a record of the thread in the worktree’s folder inside `.git`. While it is there, Botmop leaves the worktree and the folders in it to the app. Update the Botmop that your schedule runs to keep such worktrees.
- Keep a worktree where Git left notes from a merge or rebase that may not be finished, such as a merge message still waiting for its commit. Its folders stay too, as during a merge in progress.
- Name pnpm in the reasons Botmop gives for an install it can’t verify.

## 0.3.4

- Remove finished worktrees on a schedule when you merge on your own computer, with no pull request. `botmop init` asks how you merge, and `botmop auto merged` takes `--local`. The worktree’s exact last commit has to stay in the local target branch for three days. A squashed or rebased copy, an undone merge or a branch log that doesn’t show the merge keeps the worktree. Update the Botmop that your schedule and session hooks run before you approve such a rule.
- Remove finished worktrees on a schedule in projects that keep symbolic links in Git, such as `CLAUDE.md` pointing to `AGENTS.md`. Botmop never follows a link, so a file outside the worktree that one points to stays. A changed link, or one Git doesn’t track, keeps the worktree.
- Cover agent worktrees on every branch with one rule, whatever the agent called the branch. `botmop init` asks, and `botmop auto merged --agents` takes `--any-branch` in place of `--prefix`. The work in each worktree still has to be merged, and one on the target branch stays. Rules you approved with a prefix keep it.
- Recover local files such as `.env` or a database with a removed worktree. Botmop copies them before it removes anything, and `botmop restore` brings them back with the commit. It makes no copy of `node_modules`, builds it recognizes or caches that carry the standard `CACHEDIR.TAG`. If it can’t make and check the copy, the worktree stays.
- Keep those copies for 30 days, or choose another time with `botmop config copies --days 14`. A restore that puts every file back deletes the copy. One that doesn’t finish starts the time again. `botmop status` shows how much space they use, and `botmop discard <RECEIPT>` deletes one right away.
- Stay on this version or a later one while Botmop keeps copies or has worktrees moved aside. An earlier Botmop doesn’t know about the copies. Its `botmop restore` brings back only what Git has, and this version then only says where the copy of the local files is. Its schedule can remove a worktree that was moved aside without copying its local files, and can delete a removed worktree’s commit after 30 days even when you keep copies longer.
- Fix a Linux test of how Botmop sees running programs, which failed now and then and stopped a release. It now waits for a brief copy of the test program to go before it looks. Botmop itself works as before.

## 0.3.3

- Clean a Swift `.build` folder whose package ships a resource named like local data, such as a test’s `cert.pem` or `fixtures.sqlite`. Such a folder used to stay with “Local data or credentials inside”. A copy in the build passes when Git tracks a file of the same name in the package with the same contents. An edited copy, one whose original Git doesn’t track, and any other file under such a name still keep the folder.

## 0.3.2

- Remove finished Codex and Claude Code worktrees on a schedule, also while the apps are open. Run `botmop init` and choose the merge option for the agent’s worktree directory, or add `--agents` to `botmop auto merged`. A worktree goes after its PR merges, every recorded session in it ends and at least three quiet days pass. You have an hour to undo it, and the branch stays. Update the Botmop that your schedule and session hooks run, and set up the hooks, before you approve the rule.
- Let Claude settings and a `node_modules` link go with an agent’s worktree when they match the main checkout exactly. Build and package folders that pass Botmop’s checks go too, as with other worktrees. Any other extra file keeps the worktree.
- Show how long each worktree under such a rule has been quiet, or why Botmop kept it, in `botmop status`.
- Keep a worktree under every merged PR rule while its Swift `.build` folder holds a dependency’s repository, as interactive removal does. Clean `.build` first.
- Count the undo hour from when the worktree has moved. It used to start with the check, so a long check could cut it short.
- Rules you approved earlier keep their scope. They never remove a Codex or Claude Code worktree.

## 0.3.1

- Clean the `.build` folder SwiftPM writes beside a `Package.swift`. It is listed as a Swift build and starts selected, like a Vite build. Botmop checks SwiftPM’s marker and its record of what it fetched, and asks Git whether each dependency is still the commit in that record. A name SwiftPM doesn’t use, a file named like local data, a change inside a dependency or a write after SwiftPM’s last run keeps the folder. Inside the folders the build system fills, an older file under an ordinary name passes, so keep your own files out of `.build`. A module cache or a SwiftPM cache that a build keeps inside `.build` goes with it. The next build starts from nothing and fetches the dependencies again. Filter with `--kind swift`.
- Stop holding back a worktree’s other folders because a Swift dependency’s checkout has a Git repository of its own, once its `.build` folder passes as SwiftPM’s. Such a worktree read “Incomplete inventory” before, and still does while that folder doesn’t pass. Clean `.build` before removing the whole worktree: one that still holds a dependency’s repository isn’t offered for removal.

## 0.3.0

- Run `botmop` to see the count and estimated space of finished worktrees. Press `w` to review them together and `y` to remove them. Filter with `/`, omit with Space or open one with Enter. Git branches stay. Ignored files are permanently deleted.
- Botmop recognizes complete squash merges and rebased changes against the last fetched base. A partial match or uncertain result keeps the worktree out of the batch.
- Press `p` to compare space by project and worktree state. Enter narrows the list to one project. Press `s` to sort by size, state or age while checks continue.
- The list adapts to your terminal width. A worktree opens with its available actions and savings. Folder details and commit messages are a keypress away.
- Repeat visits reuse Git comparisons when neither side has moved. Botmop checks again before removal.
- Press `c` to clean folders while keeping the checkout. You can select unfamiliar build outputs and Vitest cache entries individually. Press `d` on a card for the full report.
- `botmop clean` now runs without prompts. It previews unless you pass `--yes`, `--repo` and a removal method. An incomplete scan stops an unattended cleanup.
- Upgrade scheduled jobs and the executables for Codex and Claude Code session hooks before removing a whole worktree interactively. The first such removal upgrades the journal to version 2. Botmop 0.3.0 reads both versions.

## 0.2.7

- Say “Nothing to clean” again for a worktree that holds only the project’s own files, such as one Botmop has just cleaned. 0.2.6 called every worktree with none of the folders Botmop cleans “Nothing supported”. That now shows only where the worktree holds a folder of 1 MB or more that Git ignores, which another tool most likely generated.
- In `--json`, each entry of `other_folders` gains `ignored`.

## 0.2.6

- Say what the space a cleanup leaves in place is. The list and the card call it “Not cleaned” instead of “Protected”. A worktree with none of the folders Botmop cleans reads “Nothing supported” instead of “Nothing to clean”, and its card says which folders Botmop cleans. One whose folders `--kind` or `--path` leaves out reads “Filtered out”.
- Name the largest folders outside the ones Botmop cleans, such as a Swift or Rust build folder, with their sizes. The card lists them under “Other files”, and the panel under the list and `botmop explain` name them too. In `--json`, each row gains `other_bytes` and `other_folders`.
- Say that an install “failed a check” when the cleanup screen can’t add it.

## 0.2.5

- Mark a worktree whose commits aren’t in the main branch with ↑ and their number, whatever its cleanup status. The card says whether a branch on a remote has them or how many only this computer has, and the review names such a worktree before you confirm. `botmop scan`, `botmop explain` and `--json` report the same.
- Recognize a squash merge when the main branch changed the lines around it. Such a worktree read “Not found in main” before. A commit counts as the squash only when it makes the same edits, to the letter, at the same lines. Where the main branch moved those lines first, the card says Botmop couldn’t tell. Rebased and cherry-picked commits are compared the same way.
- Open `botmop clean` on the live list, as `botmop` does, with its options applied. It no longer waits for every worktree to be checked before it shows anything.
- Offer npm packages and Playwright browsers on the cleanup screen. They start unselected, and `i` checks them and adds the ones that pass. `--downloads` still selects them from the start.
- Clean a Vite build that holds files under names Botmop doesn’t know, when Vite’s own list of the build is in the folder and those files were written in the same stretch of writes as the list. Botmop goes by when each file was written, not by which program wrote it. Turn on `build.manifest` for that. A script still needs a name Botmop knows, or has to pass the check for a `vite-plugin-pwa` service worker.
- Compare every file of a Vite or VitePress build that has an original in a tracked `public` folder with that original. An edited copy blocks the build folder under any name.
- Accept a Vite or Vitest cache when a package below the cache’s own lists the tool, as in a project of several packages.
- Name what is protected when almost nothing in a worktree can be cleaned. Such a worktree no longer reads “Can clean now”, and the card shows each folder’s whole reason.
- Stop showing a folder that shares all of its space with copies as something to clean by itself.

## 0.2.4

- Clean worktrees while Codex or Claude Code is open. A one-time cleanup no longer holds every worktree of a running app. It still skips a worktree that a program is using, one with a recorded open session and one that hasn’t been idle long enough.
- Say whether a worktree’s changes were merged into the main branch, for example as a squash. The status card and `botmop explain` no longer list those commits as missing from main.
- Lead a receipt with what was removed, such as “2 folders removed · 1.26 GB freed”. When the disk reports less free space than that, the receipt says so and why. On Linux, Botmop now waits for the disk to count the deleted files before it reads the free space.
- Show the steps a cleanup has. On Linux, where permanent deletion is the only method, they are Folders and Review.
- Show the “After apps quit” total only when something waits for an app.
- Show less on each screen. The list’s preview keeps the path, the last change and what can be cleaned. A worktree with nothing to clean reads “Nothing to clean”.
- Print reasons in words in `botmop explain` and `botmop plan`. Use `--json` for the codes.

## 0.2.3

- Open a status card with Enter. It says whether a worktree can be cleaned now, has to wait or is protected, and marks each check behind that answer.
- List the messages of a worktree’s commits that the main branch doesn’t have, on the card and in `botmop explain`.
- Move between cards with ← and →.

## 0.2.2

- Stop a cleanup with `q` or Ctrl-C. Botmop finishes a folder it has already moved and leaves the others as they were.
- Show which folder a cleanup is on and how many there are.

## 0.2.1

- Scan hundreds of worktrees in a fraction of the time. A scan no longer reads every file in the folders it could clean, and it checks several worktrees at once. Cleanup still reads every file before it deletes one.
- Open the list as soon as the worktrees are found. Each row fills in when its check ends.
- Quit with `q` or Ctrl-C while Botmop finds and checks worktrees.
- Show how many repositories and worktrees Botmop has found so far.
- Refuse a folder when a file in it changed after your review, even if the file kept its size and modification time.
- Review folders again if you queued them with 0.2.0. A queued cleanup from that version is cancelled, and a scheduled rule waits its quiet days again.
- Install with one command, `brew install czekaj/tap/botmop`.
- Accept Vite builds with the service worker and other files that `vite-plugin-pwa` adds.

## 0.2.0

- Install the latest version with Homebrew on macOS and Linux without building it or installing Rust.
- Support Linux with permanent deletion. Botmop reads open files from `/proc`, including those of your own programs in a container that shares the worktree.
- Print a systemd service and hourly timer with `botmop systemd`.
- Send scheduled cleanup reports to a Discord or Fluxer channel with `botmop config reports`.
- Clean ordinary npm installations with `--downloads`, including their command links, esbuild’s hard-linked program and the Vite and Vitest caches inside `node_modules`.
- Accept Playwright browsers that only the same checkout uses.
- Count sleep as quiet time in scheduled cleanup.
- Clean Codex and Claude Code worktrees on a schedule while the app is open, once every recorded session there has ended.
- Record sessions that start together or while a cleanup runs. A session that starts during cleanup stops it.
- List open sessions in `botmop status` and clear crashed ones with `botmop clear-sessions`.
- Remove merged worktrees that still contain verified build and package folders. Rules approved in 0.1.0 still refuse every ignored file until you approve them again.
- Keep the other folders in a worktree ready after cleaning one of them.
- Clean approved copies that share disk space on APFS in one batch. Deleting one no longer blocks the others.
- Include disk space that copies share on APFS in the totals when every copy is selected. Folders full of shared copies no longer add up to 0 B.
- Scan more than `~/dev`. Save your project folders with `botmop config folders`. The first run offers common ones such as `~/Code`.
- Find ordinary Git worktrees in project folders, not only those with `.claude/worktrees`.
- Keep scanning when a folder or repository can’t be read, and say which one was skipped.
- Set up rules in a repository that still lists a deleted worktree.
- Stop treating files you ignore in every project, such as `.DS_Store`, as local changes. A worktree that contains one still isn’t removed after a merge.
- Show when the last scheduled check failed and why in `botmop status`, along with the folders it skipped.
- Finish an interrupted cleanup with `botmop discard`. If Botmop stopped just after deleting the last file, it closes the receipt itself.
- Explain every reason a folder is held or a queued cleanup is cancelled.
- Notice programs using a worktree whose path contains accented or other non-English letters, including during scheduled cleanup.
- Accept Vite builds with a dash in a generated file name and files copied from a tracked `public` folder.
- Recognize VitePress builds in `.vitepress/dist`.
- Accept Vitest results inside Vite’s cache, and hold the cache while its record of a running Vite server exists.
- Run tests and development builds only in a container or on GitHub’s hosted runners.

## 0.1.0

Initial source release.

- Inspect linked Codex, Claude Code and Git checkouts in the terminal or JSON.
- Filter and select worktrees, see what blocks cleanup, then review eligible folders with `c`.
- Follow scans with live progress or use `--no-motion` to skip animation.
- Estimate private storage on APFS and review generated files by repository and type.
- Review a one-time batch with `botmop clean` or queue waiting paths for up to 24 hours.
- Choose macOS Trash or permanent deletion during setup and change the default with `botmop config deletion`.
- Set up a repository rule with `botmop init`.
- Enable output cleanup and merged-PR retirement independently.
- Inspect receipts, pin a checkout, pause cleanup and restore staged worktrees.
