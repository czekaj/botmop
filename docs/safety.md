# Safety and recovery

**Only approve folders you can replace.** A hand edit that looks like generated code can pass Botmop’s checks. Keep source files, credentials, test results and unique assets outside these folders.

## Supported outputs

Botmop checks ignored, untracked directories in registered Git worktrees. Each package needs a tracked `package.json`, and a Swift package a tracked `Package.swift`.

| Output | Path | What Botmop checks |
| --- | --- | --- |
| Vite build | `dist`, `dist-test` | Build script, HTML entry, hashed bundle and known file layout. Extra pages need indexed routes or [Vite’s own list of the build](#files-your-build-adds). When the folder holds a build record, writes after it block cleanup: after the build run that Vite’s list is in, or else after `indexnow-manifest.json`. |
| VitePress build | `.vitepress/dist`, `dist` | Build script, the page record in `hashmap.json`, and a page or loaded file behind every name. Writes after that record block cleanup, except the sitemap. |
| Swift package build | `.build` | Tracked `Package.swift` beside it, SwiftPM’s marker and its record of what it fetched. Each dependency has to be the commit in that record, with nothing added, edited or committed in it, and its Git folders hold only what Git keeps there. Names SwiftPM doesn’t use, and writes after its last run, block cleanup. |
| Vite cache | `node_modules/.vite`, `.vite-cache/deps` | Dependency declared by the package or a package below it, cache index and matching optimized files. Vitest results can sit beside them. Unknown entries and the record a running Vite server keeps block cleanup. |
| Vitest cache | `node_modules/.vitest-cache` | Dependency declared by the package or a package below it, cache signature, lockfile hash and known entries. Temporary files block cleanup. |
| npm packages | `node_modules` | Tracked `package-lock.json` and matching version 3 installation record, package versions, integrity metadata and command links. Vite, Vitest and Playwright folders inside must pass their own checks. Other later writes block cleanup. |
| Playwright browsers | `node_modules/.cache/*playwright` | Known browser revisions and installation markers. Cleanup stops if Playwright’s `.links` folder names another checkout. |

**Files copied from `public` are fine when Git tracks an identical original.** Botmop compares the contents of every file in the build that has an original in a tracked `public` folder, whatever its name. An edited copy blocks the whole build folder, and so does a copy that a build step rewrites.

<a id="files-your-build-adds"></a>**Files your build adds under any name are fine when Vite lists the build.** Turn on [`build.manifest`](https://vite.dev/config/build-options#build-manifest) so Vite writes `.vite/manifest.json` into the folder. Every file the list names has to be in the folder: each chunk, its styles and the other files it loads. Botmop then accepts every file written in the same build run as that list, including files from your own plugins and from steps that follow `vite build`. A run is the stretch of file writes around the list, and it ends when a minute passes without one. Removing or renaming a file in that last minute is part of the run, and doesn’t keep it going. Botmop goes by when each file was written. It can’t tell which program wrote it, so a file you add by hand during the run counts as the build’s. A script is the exception, because a browser can run one as a service worker: a `.js` or `.mjs` file needs a name Botmop knows or has to pass the check for `vite-plugin-pwa` below, whenever it was written. A file from before the run under a name Botmop doesn’t know blocks the whole build folder, and so does any change after the run ended, including a second record such as `indexnow-manifest.json` from a later run. An edited copy of a tracked `public` file blocks the folder whenever it was written. Without the list, a file under an unknown name blocks the folder.

**A cache belongs to the project when one of its packages lists the tool.** In a project of several packages, the cache sits in the first package while another one lists Vite or Vitest. Botmop reads the `package.json` files Git tracks below the cache’s package. It never runs them.

**Service workers from `vite-plugin-pwa` are fine.** The package must declare the plugin, and the service worker must list this build’s own files and be at least as new as them. A handwritten `sw.js` blocks the build folder unless Git tracks the original in `public`, also when it was written during the build run. So does a service worker that differs from a tracked original in `public`, whatever it lists.

**A Swift package’s `.build` folder holds the build and everything SwiftPM fetched for it.** Botmop reads `workspace-state.json`, SwiftPM’s record of the dependencies and prebuilt files it fetched, and never runs `Package.swift`. Git says whether each dependency under `checkouts` is still the commit in that record. A file added or edited in one blocks the folder, and so does a commit or a stash made there. Before it asks, Botmop checks the dependency’s own Git settings the way it checks a worktree’s: a filter or another setting that could start a program blocks the folder, and so does a file marked for Git to skip. Git’s own folders, in a dependency and in SwiftPM’s copy of its repository, may hold only what Git keeps there, and a copy counts only when a dependency in the record uses it. A copy in a cache kept inside `.build` has to match that copy file for file. In Git’s folders Botmop goes by the names Git uses: it reads a branch, a tag and their logs, whose names are free, and no other file there. A dependency with submodules blocks the folder. So does a dependency or a prebuilt file that the record doesn’t name. While the folder is blocked, a dependency’s repository holds back the worktree’s other folders as any repository inside a worktree does. SwiftPM keeps no list of the files a build writes. For those Botmop goes by name and by time: a file named like local data, such as `.env` or `notes.sqlite`, blocks the folder, and so does any file written after SwiftPM last finished. An older file under an ordinary name passes there, so keep your own files out of `.build`. A build that was stopped partway reads as changed after the build until a SwiftPM command, such as `swift build`, runs to its end. A build can keep SwiftPM’s cache and the compiler’s module cache inside `.build` instead of your home folder, as an agent does when it can’t write there. Such a folder goes along under any name when it holds nothing else: compiled modules, or SwiftPM’s database of package files and its copies of the dependencies in the record. Dependencies from a package registry block the folder. After a cleanup the next build starts from nothing and fetches each dependency again, from SwiftPM’s cache on your computer or from the network.

**npm and Playwright are cleaned only when you choose them.** They start unselected on the cleanup screen, where `i` checks them and adds the ones that pass. `--downloads` checks and selects them from the start, and a [scheduled rule](automation.md#generated-files) needs it. Botmop can’t verify that a package is still available or compare every installed file with its original archive. The command links npm creates in `.bin` are fine. A link to anything else, such as a workspace package, blocks the whole folder. **Cleaning `node_modules` also removes the caches inside it.** Shared package stores and global browser caches stay in place.

## What blocks cleanup

- **Git** reports local changes, untracked work, a lock, an operation in progress, hidden index flags, submodules or unsupported settings. Files on your [global ignore list](https://git-scm.com/docs/gitignore), such as `.DS_Store`, don’t count as untracked work. They still keep the [merged PR rule](automation.md#merged-pull-requests) from removing the worktree, and only the project’s own rules can mark a folder as generated.
- **Activity** includes a recorded open session and a program using the worktree, such as a running agent. Botmop also skips pinned worktrees and those it can’t inspect.
- **Files** include unexpected symlinks and hard links, special files, potentially sensitive data, another owner or a different volume.
- **Something changed** after review, such as the checkout, folder, parent directory, permissions, contents or PR.
- **Staging failed.** Botmop needs private storage on the same volume. It won’t copy files across devices and delete the originals.

**Codex and Claude Code can stay open during a one-time cleanup.** A worktree that has been idle long enough is eligible unless a program is using it or a session recorded there is still open. [Scheduled cleanup](automation.md#agent-sessions) of an agent’s worktree also needs a record that every session there ended. Botmop checks local processes, open files, working directories and recorded session events. It can’t see an agent that waits in a worktree without an open file there, so read the list before you confirm. It can also miss custom app locations, other users and remote jobs. On Linux, it also finds your own programs in a container that shares the worktree. If Codex or Claude Code hides its open files on Linux, Botmop holds every worktree until it quits. Other programs that hide their files can go unnoticed. Avoid automation on shared machines, network mounts and untrusted repositories.

## Estimates

A file can share disk space with another copy on APFS. Botmop uses the file’s private size when available. Otherwise it uses allocated space, which can overstate the savings. Hard links count separately. Sizes use decimal units.

Shared space returns when the last copy is deleted. Totals include it once, and only when every full copy is part of the same cleanup. A copy that Botmop can’t clean keeps it out of the total. Each folder’s own size leaves it out, so a total can be larger than the sizes above it. macOS doesn’t report copies kept in a snapshot or copies edited later, so the total can still overstate the savings for those.

After permanent deletion, the receipt says how much it removed. It says “freed” when the disk’s free space grew by about that much. Otherwise it shows the change the disk reported. Snapshots, shared copies, open files and other disk activity can affect it. Moving files to staging or Trash counts as zero reclaimed bytes.

## Recovery

Cleaning generated files on Linux is always permanent, because Botmop doesn’t support Trash there.

Before rebuilding, pause cleanup and look up the receipt. Pausing also cancels your queue and holds staged worktrees.

```sh
botmop pause
botmop history
```

| Receipt | What you can do |
| --- | --- |
| `Intent` | Check the original and staging paths. Restore can recognize an unchanged original if the move never happened. |
| `Staged` | Restore the worktree during the one-hour undo window. |
| `Held` | Inspect the staging path in history, then restore the folder or [finish the cleanup](#finish-an-interrupted-cleanup). |
| `Trashed` | Restore the folder while it remains in Trash. |
| `Removing` | Restore what remains, which may be only part of the folder, or [finish the cleanup](#finish-an-interrupted-cleanup). |
| `Removed` | Rebuild generated files. You can recover a whole worktree while its Git recovery reference exists. |
| `Restored` | The worktree stays pinned until you run `botmop unkeep <ID>`. |

Replace `R000001` with the receipt ID from your history.

```sh
botmop restore R000001
```

Restore won’t overwrite a new folder. If a build recreated the path, inspect both copies before moving the new one aside. If the parent or Git registration changed, preserve both paths and recover manually.

### Finish an interrupted cleanup

A held folder keeps its worktree out of later cleanups. If you don’t need the folder, delete Botmop’s copy.

```sh
botmop discard R000001
```

**This permanently deletes the copy, including any edits.** Type `DISCARD R000001` to confirm. The folder in your worktree stays as it is.

Botmop refuses while a program uses the copy, or if the copy contains something Botmop doesn’t delete, such as a link to another folder. It never discards a whole worktree. Restore that and remove it with `git worktree remove`.

### If macOS blocks access to Trash

Botmop stages each folder under its receipt ID before moving it to Trash. It never empties Trash or switches to permanent deletion if the move fails.

1. Look up the name in `botmop history`. If the move stopped midway, check both staging and [Finder’s Trash](https://support.apple.com/guide/mac-help/delete-files-and-folders-on-mac-mchlp1093/mac) for the receipt ID.
2. Choose **Put Back** in Finder. If unavailable, move the original folder to the staging path Botmop printed. Use the exact receipt ID as its name.
3. Retry `botmop restore` with that ID. Botmop verifies the folder before returning it to the worktree.

### After Git removes a worktree

The [merged PR rule](automation.md#merged-pull-requests) keeps the original branch. Restore checks out the saved commit on a new branch such as `botmop/recover-R000001`. Botmop keeps the reference under `refs/botmop/recovery/` for at least 30 days. A later run can remove it only if it’s unchanged and a local branch still contains the commit.

## State and privacy

**Keep the state directory while receipts are pending.** It can contain staged files. The default is `~/.local/state/botmop`, or `$XDG_STATE_HOME/botmop` when set. The journal stores paths, file identities, commit IDs, content hashes, rules, hashed session IDs and decisions.

The scanner runs locally without telemetry, agent transcripts or builds. Only the merged PR rule contacts GitHub. It uses `gh` to read repository and PR metadata, including source branch names.

Before uninstalling, [stop the hourly job](automation.md#change-or-stop-automation), remove hooks you configured and resolve pending receipts.
