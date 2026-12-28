# Safety and recovery

## Remove a worktree

[Whole-worktree removal](first-run.md#remove-a-finished-worktree) uses Git’s own removal command. Botmop checks the idle period, sessions, locks and local changes. A complete squash or rebase can qualify even when the original commit is absent. Botmop rechecks each checkout and its base before deletion. One confirmation covers the listed worktrees, including ignored files. Git keeps the branches and recovery references to the commits. Botmop keeps a copy of the [local files](#local-files) that Git doesn’t have.

**Upgrade the executables used by scheduled jobs and both agent session hooks to 0.3.4 or later before your first interactive worktree removal, and before you approve a rule for [merges on this computer](rules.md#merges-on-this-computer).** Either upgrades the journal to version 2: removal by hand when it starts, and such a rule at its first scheduled removal. A version before 0.3.0 can’t read the new receipts or record session events. One before 0.3.4 reads both journal versions but doesn’t know about the [copies of local files](#local-files).

### Local files

Before Botmop removes a whole worktree, it copies the files in it that Git doesn’t have, such as `.env`, a local database or a file you left in a build folder. **Keep every Botmop you run, including the one your schedule runs, on 0.3.4 or later while copies or moved-aside worktrees remain.** An earlier one doesn’t know about the copies. Finish a restore that was interrupted with 0.3.20 or later if one of those began it. An earlier one leaves folders that it had just made open only to you.

`botmop restore` puts them back with the commit, and only into the worktree it restored. If another folder takes that worktree’s place meanwhile, that one gets nothing, restore stops and the copy stays. It never replaces a file that is already there. If a different file is in the way, restore says how many and keeps the copy. Compare the two, move yours aside if you want the saved one, and run `botmop restore` again. If you keep yours, the copy goes at its time limit. If restore stops for another reason, fix what the error names, then run `botmop restore` again. Until every file is back, `botmop status` lists the restore with the copy’s time limit. Files keep their group when you belong to it. Otherwise Botmop takes away the group’s access, so set the group again for a service that reads the file through it. Before any file is back, the worktree and the folders around the files give nobody more access than they did before. A copied folder that someone replaced between two restores keeps the replacement’s settings, so check those before you run `botmop restore` again.

| Copied | Not copied |
| --- | --- |
| Ignored files, folders and symbolic links, with their permissions, packages you are [patching with pnpm](#pnpm-patches), [what you changed or added](#your-changes) in `node_modules`, and packages that `yarn unplug` unpacked in `.yarn/unplugged` | The rest of `node_modules`, and sockets and pipes, which hold no data |
| A build folder that Botmop [doesn’t recognize](#supported-outputs) | Builds and caches that pass Botmop’s checks |
| Where a link points, but not what is there | Folders that their tool marks as a cache with [`CACHEDIR.TAG`](https://bford.info/cachedir/), such as Cargo’s `target` |

**If Botmop can’t make the copy and read it back, it doesn’t remove the worktree.** The error names the file. Botmop also stops when it can no longer copy a package that the page said it would keep, or when it finds files it can’t confirm in an install that the page didn’t warn you about.

<a id="pnpm-patches"></a>**A package you are patching with pnpm comes back.** `pnpm patch` puts a copy to edit in `node_modules/.pnpm_patches`, and your edits are nowhere else until you run `pnpm patch-commit`. When you remove the worktree yourself, Botmop copies that folder, and the page that asks you to confirm names the package, or says how many there are. After `botmop restore`, run `pnpm install` and go on with `pnpm patch-commit`. pnpm leaves the folder in place after that, so Botmop copies a finished patch too. **Cleaning only the install, a rule and automatic cleanup all stop at a patch that you haven’t saved**, so the install and its worktree stay. A saved one goes with them. For that, every file in the folder has to be as `pnpm patch-commit` saved it, or as it was downloaded, by the hash of its contents in pnpm’s store. The lockfile in Git also has to name the patch, and Git has to track the patch file that belongs to it. A `.DS_Store` that Finder left there doesn’t count. When Botmop can’t tell, as when the package’s own install script changed files too, the install stays. Once your patch is saved, you can delete its folder in `node_modules/.pnpm_patches`.

<a id="your-changes"></a>**What you changed or added in `node_modules` comes back too.** The next install brings the packages, but not your edits in them. So Botmop copies each package that you changed in an npm, Yarn or Bun install, or in a pnpm install with `nodeLinker: hoisted`, and each folder or file that you put beside the packages of any install, [with a few exceptions](#not-copied). The page that asks you to confirm names them, or says how many there are. Sometimes Botmop can’t tell your edit from a file that the package manager or the package’s own install script wrote late. Then it copies that package too and doesn’t name it. **When an edit may not be copied, the page warns you before you confirm**, because nothing would bring it back. Save your edits somewhere else first. How Botmop finds them:

- **In every npm, Yarn and Bun install** it [goes by dates](#npm-dates): a file or link from three seconds or more after the rest of its package may be yours.
- **After `bun patch`** it compares the package with Bun’s own copy, where `bun patch --commit` looks as well. That shows an edit from the same second too, as long as Bun’s cache still has the package. Bun files a package from a private registry under another name, so there Botmop goes by dates alone.
- **With pnpm’s `nodeLinker: hoisted`** a file that isn’t as [pnpm’s store lists it](#pnpm) is yours, also when you ran `pnpm install` after your edit. When [the store can’t answer](#pnpm-store-index) for a package, Botmop copies it. For most of a large install that is too much to copy. Then only a file that is newer than the end of the last install may be yours. Botmop can’t see an edit from before that, so it says that it couldn’t confirm every file.
- **A package that the install record or the lockfile doesn’t list** is yours, whatever its date. Botmop can’t read `bun.lockb`, Bun’s older lockfile. There it copies each package that Bun’s cache doesn’t have, without naming it.

**When more than half of a large install looks changed, that isn’t your work.** Another tool can have filled the folder, for example. Botmop then copies none of those packages, and the page warns you. For that page Botmop compares only 20 packages with Bun’s copies, so in a large install the warning can also show when most packages are as they came. Botmop does the same with more than 20 folders or files beside the packages, when there are more than half as many of them as packages.

`botmop restore` names the packages that came back. Save your changes somewhere else before you install again:

| Install | What the next install does with your changes |
| --- | --- |
| npm | `npm install` keeps a package you changed, and deletes what you put beside the packages. `npm ci` deletes everything in `node_modules` first |
| Bun | `bun install` keeps them, and `bun patch --commit` saves them as a patch |
| Yarn | `yarn install` puts the original package back, and deletes what you put beside the packages |
| pnpm | `pnpm install` keeps what you put beside the links. With `nodeLinker: hoisted` it puts the original package back, and deletes a package you added |

<a id="not-copied"></a>These don’t come back: an edit that got its old date back, except in a pnpm install with `nodeLinker: hoisted`, a package you replaced as a whole, a file in a folder whose name starts with a dot, where tools keep their caches, and a `.pyc` file, which Python writes by itself. Botmop leaves out such a file in a package of an npm, Yarn or Bun install, and beside the packages of any install. It comes back only with a package or folder that has something else of yours. A build can put packages in a folder of its own, as Next.js does in `.next/standalone`. Botmop doesn’t look for changes there. It copies the `electron` package when its program [isn’t the one that Electron downloaded](#electron). When that download is gone or damaged, Botmop can’t tell and doesn’t copy the package, and the page warns you. It also warns you when Botmop can’t tell what made an install or [couldn’t confirm every file](#unconfirmed-files).

When Git tracks something in `node_modules`, such as one package you committed, Botmop copies everything else there, except for `node_modules` folders further down. In those it looks for your changes as in any other install.

`botmop restore` deletes the copy once every file is back and saved to disk. Botmop deletes any other copy 30 days after the removal or the last restore, at the next scheduled run or whole-worktree removal. Choose another time, see how much space the copies use, or delete one now.

A copy for a cleanup that didn’t finish stays past that time, because it may be the only one. `botmop status` lists it with what you can do:

- If any of the worktree is still in Botmop’s staging folder, run `botmop restore <ID>`. If you don’t want the worktree back, remove it afterwards with `git worktree remove`.
- If nothing is left in staging, or nothing was moved yet, `botmop discard <ID>` [finishes the cleanup](#finish-an-interrupted-cleanup).

After either, the copy goes as described above. A copy that no receipt has, such as one from a removal that stopped right after copying, also shows in `botmop status`, and `botmop discard <ID>` deletes it. So does an unfinished copy from a removal that stopped while copying. Nothing was removed for it, so the files are still in the worktree.

```sh
botmop config copies --days 14
botmop status
botmop discard R000001
```

The copies are in the [state directory](#state-and-privacy), in folders that only your user account can open. `botmop status` and `botmop history` show how many files there are and their size, not their names or contents.

### On a schedule

[Automatic cleanup](automation.md) removes finished Codex and Claude Code worktrees every hour. It keeps one that a chat or a program uses, that changed in the last three days, or that has something to lose, and [says why each one waits](automation.md#how-it-decides).

A [merged PR rule](rules.md#merged-pull-requests) covers one folder of worktrees, including ones you made yourself. For Codex and Claude Code worktrees, it takes [a rule approved for them](rules.md#finished-codex-and-claude-code-worktrees). A rule decides like this.

| Botmop removes it when | Botmop keeps it and says why when |
| --- | --- |
| Its work is merged: one merged PR matches its branch and last commit, or that commit has been in the target branch on this computer for three days, [whichever the rule asks for](rules.md#choose-how-you-merge) | It has another commit, no matching PR or local merge, a merge that was undone, or no branch |
| Every recorded session in it ended, at least one of them since you approved the rule | A session is open, or none was recorded |
| Nothing changed for the idle period you approved, no chat used it, and no program is using it | Something changed, a [chat](#chats) used it or is open there, or a program runs in it or has a file open there |
| Everything in it is in Git, can be rebuilt, exactly matches the main checkout or is [Finder’s `.DS_Store`](#finder-files) | It has a local change, an untracked file, an ignored file that Botmop doesn’t recognize and the rule doesn’t [copy first](rules.md#copy-other-ignored-files), [another Git repository](#nested-repositories), or a Swift `.build` folder with a dependency’s repository that doesn’t pass [its check](#supported-outputs) |
| It isn’t locked in Git or pinned in Botmop | It is locked or pinned |

Ordinary worktrees need 24 quiet hours instead of a chosen number of days. They don’t need a recorded session, and a copy from the main checkout counts as an extra file there.

**Codex and Claude Code can stay open, so the session record matters to a rule.** [Set up the session hooks](rules.md#finished-codex-and-claude-code-worktrees) before you approve the rule, then end the sessions that started earlier. Botmop also reads [the agents’ own records of their chats](#chats). It can still miss a chat that neither names the worktree nor has a program or an open file there. Removal then takes the folder away from that chat. Its commits stay on the branch, and any uncommitted change would have kept the worktree.

Automatic cleanup and rules both move the worktree to private storage first, where you can [undo the move](#recovery) for at least an hour. Then Botmop repeats every check and lets Git remove the worktree. The branch stays.

## Clean folders and keep the worktree

Verified folders start selected. A compiled Vite site with extra files or a custom output script and a tagged Vitest cache with extra entries start unchecked. Space selects the whole folder. Bulk selection, scripts, queues and scheduled rules cannot choose these exceptions. A later edit cancels cleanup.

## Supported outputs

These checks apply to individual folders. A hand edit can look like generated code.

Botmop checks ignored, untracked directories in registered Git worktrees. Each package needs a tracked `package.json`, and a Swift package a tracked `Package.swift`.

| Output | Path | What Botmop checks |
| --- | --- | --- |
| Vite build | `dist`, `dist-test` | Build script, HTML entry, hashed bundle and known file layout. Extra pages need indexed routes or [Vite’s own list of the build](#files-your-build-adds). When the folder holds a build record, writes after it block cleanup: after the build run that Vite’s list is in, or else after `indexnow-manifest.json`. |
| VitePress build | `.vitepress/dist`, `dist` | Build script, the page record in `hashmap.json`, and a page or loaded file behind every name. Writes after that record block cleanup, except the sitemap. |
| Swift package build | `.build` | Tracked `Package.swift` beside it, SwiftPM’s marker and its record of what it fetched. Each dependency has to be the commit in that record, with nothing added, edited or committed in it or its submodules, and its Git folders hold only what Git keeps there. Names SwiftPM doesn’t use, and writes after its last run, block cleanup. |
| Vite cache | `node_modules/.vite`, `.vite-cache/deps` | Dependency declared by the package or a package below it, cache index and matching optimized files. Vitest results can sit beside them. Unknown entries and the record a running Vite server keeps block cleanup. |
| Vitest cache | `node_modules/.vitest-cache` | Dependency declared by the package or a package below it, cache signature, lockfile hash and known entries. Extra entries need review. Locks block cleanup. |
| npm packages | `node_modules` | Tracked `package-lock.json` and matching version 3 installation record, package versions, integrity metadata and command links. A package that came in another one’s download has no checksum of its own and goes by that one’s. Vite, Vitest and Playwright folders inside must pass their own checks, and so must [files Vite and Miniflare leave](#tool-files). [Electron’s own program](#electron) can go too. Other later writes block cleanup, and so does a file that [came into a package later](#npm-dates). |
| pnpm packages | `node_modules` | Tracked `pnpm-lock.yaml` of version 9 and pnpm’s record of an isolated install. Each package that a project uses has to be one that the tracked lockfile and pnpm’s own copy of it both list with the same registry checksum, and each file in it one that [pnpm’s store lists](#pnpm). [Packages from earlier installs](#pnpm-earlier) can go along. Links lead to those packages or to the workspace’s own projects, and each command link runs a file its package names as that command. A store that the install keeps inside `node_modules` may hold only pnpm’s files and the packages pnpm unpacked. A store outside it that checkouts share has to be the one the record names, and only the links into it go. pnpm’s records of the scripts it ran pass by their names and contents. Vite, Vitest and Playwright folders inside must pass their own checks, and so must [files Vite and Miniflare leave](#tool-files). Other writes after the install block cleanup. |
| Playwright browsers | `node_modules/.cache/*playwright` | Known browser revisions, including those Playwright lists for one kind of computer, and installation markers. Cleanup stops if Playwright’s `.links` folder names another checkout, unless the folder [was copied from that checkout](#copied-browsers). |

**Files copied from `public` are fine when Git tracks an identical original.** Botmop compares the contents of every file in the build that has an original in a tracked `public` folder, whatever its name. An edited copy blocks the whole build folder, and so does a copy that a build step rewrites.

<a id="files-your-build-adds"></a>**Vite’s manifest helps identify extra files.** Enable [`build.manifest`](https://vite.dev/config/build-options#build-manifest) to record the output. Botmop checks the listed files exist and groups writes around the manifest until a minute passes without a write. Extra files from that run can qualify automatically. So can an extra folder that changed up to a minute after the last file, as when a plugin removes a temporary file from it. Scripts need a known name or a verified service worker. Unexplained entries can require manual selection. Edited public copies and writes after the build block folder cleanup.

**A cache belongs to the project when one of its packages lists the tool.** In a project of several packages, the cache sits in the first package while another one lists Vite or Vitest. Botmop reads the `package.json` files Git tracks below the cache’s package. It never runs them.

**Service workers from `vite-plugin-pwa` are fine.** The package must declare the plugin, and the service worker must list this build’s own files and be at least as new as them. Other service workers can require review. An edited copy of a tracked original still blocks folder cleanup.

**A Swift package’s `.build` folder holds the build and everything SwiftPM fetched for it.** Botmop reads `workspace-state.json`, SwiftPM’s record of the dependencies and prebuilt files it fetched, and never runs `Package.swift`. Git says whether each dependency under `checkouts` is still the commit in that record. A file added or edited in one blocks the folder, and so does a commit or a stash made there. Before it asks, Botmop checks the dependency’s own Git settings the way it checks a worktree’s: a filter or another setting that could start a program blocks the folder, and so does a file marked for Git to skip. Git’s own folders, in a dependency and in SwiftPM’s copy of its repository, may hold only what Git keeps there, and a copy counts only when a dependency in the record uses it. A copy in a cache kept inside `.build` has to match that copy file for file. In Git’s folders Botmop goes by the names Git uses: it reads a branch, a tag and their logs, whose names are free, and no other file there. A submodule of a dependency gets the same checks against the commit the dependency names. It stores its own commits, so everything stored in it has to be something its server had at the last fetch, as Git’s own logs there say. A commit, a stash or a staged file made there blocks the folder, also after the files are back as they were. So does work fetched from another place, and a commit the server had dropped by then. So does a submodule that Git has tidied up, as `git gc` does, because its list of the server’s branches and tags can then hold somebody’s own. A repository that someone made in one of a dependency’s folders or among the build’s files blocks the folder too, also a bare one, and so does a dependency or a prebuilt file that the record doesn’t name. While the folder is blocked, a dependency’s repository holds back the worktree’s other folders as any repository inside a worktree does. A finished worktree can be removed whole with a `.build` that passes. Botmop then compares every file in it with the review once more, after the worktree has moved aside. SwiftPM keeps no list of the files a build writes. For those Botmop goes by name and by time: a file named like local data, such as `.env` or `notes.sqlite`, blocks the folder, and so does any file written after SwiftPM last finished. A copy of one of the package’s own resources, such as a test’s `cert.pem`, is fine when Git tracks a file of the same name in the package with the same contents. An edited copy, one whose original Git doesn’t track, and a dependency’s resource under such a name block the folder. An older file under an ordinary name passes there, so keep your own files out of `.build`. A build that was stopped partway reads as changed after the build until a SwiftPM command, such as `swift build`, runs to its end. A build can keep SwiftPM’s cache and the compiler’s module cache inside `.build` instead of your home folder, as an agent does when it can’t write there. Such a folder goes along under any name when it holds nothing else: compiled modules, or SwiftPM’s database of package files and its copies of the dependencies in the record. Dependencies from a package registry block the folder. After a cleanup the next build starts from nothing and fetches each dependency again, from SwiftPM’s cache on your computer or from the network.

**npm, pnpm and Playwright are cleaned only when you choose them.** They start unselected on the cleanup screen, where `i` checks them and adds the ones that pass. `--downloads` checks and selects them from the start, and a [scheduled rule](rules.md#generated-files) needs it. Botmop can’t verify that a package is still available or compare every installed file with its original archive. The command links npm creates in `.bin` are fine. In an npm install, a link to anything else, such as a workspace package, blocks the whole folder. A link that a project keeps right inside [`node_modules/.cache`](#shared-links) is the exception. **Cleaning `node_modules` also removes the caches inside it.** Shared package stores and global browser caches stay in place.

<a id="npm-dates"></a>**Botmop finds a changed file in an npm package by its date.** npm keeps no list of a package’s files, but it writes each package in one go. A file that is far from the rest of its package in time isn’t npm’s, so it keeps the install, and with it the worktree in automatic cleanup. That still works after another `npm install`, which leaves the packages that were there as they are.

Sometimes the date can’t tell, and then the install goes and Botmop [says that it couldn’t confirm every file](#unconfirmed-files). A package’s own install script can write files late. npm can also finish a package late when its connection stopped for a while, or when a file is large. Before a whole worktree goes, Botmop [copies each such package](#your-changes), and `botmop restore` brings it back. Botmop doesn’t notice a file from within three seconds of the rest of its package, an edited file that got its old date back, an older file you copied into a package with an install script, or a package you replaced as a whole. It [compares Electron’s program with its download](#electron) instead of going by dates. To keep an edit, save it outside `node_modules`, for example with `npx patch-package`, and commit it.

<a id="electron"></a>**A finished worktree can go with the program that Electron downloaded.** Electron puts its program into its own package the first time it starts, when npm is long done. It also keeps the download in your home folder, in `~/Library/Caches/electron` on a Mac and `~/.cache/electron` on Linux. Botmop checks that download against the checksum in the `electron` package and then compares every file of the program with it. **A file that differs, is missing or was added keeps the install**, and with it the worktree in automatic cleanup. So does a download that is no longer in the cache, because Botmop only reads the cache and never downloads anything itself. Botmop looks for the download once more right before it deletes the install. When you remove such a worktree yourself, Botmop [copies the whole package](#your-changes) and names it if the program isn’t Electron’s own. Without the download it can’t tell. Then the page that asks you to confirm warns you that your edits may not be copied, and afterwards Botmop says that it [couldn’t confirm every file](#unconfirmed-files).

<a id="pnpm"></a>**A pnpm install is made of links.** The workspace’s `node_modules/.pnpm` holds each package once, and every project’s `node_modules` links to those packages and to the workspace’s other projects. Botmop reads `.modules.yaml`, pnpm’s copy of the lockfile and each package’s `package.json`, and never runs pnpm. It checks every link without following it, and cleaning removes only the links: a project they lead to stays. Each project’s install depends on the workspace’s, so choose them together: Botmop then cleans the projects’ first. Cleaning only the workspace’s install leaves the projects’ links leading nowhere, and Botmop can’t check them until the next `pnpm install`. Vite, Vitest and Playwright folders inside pass by their own checks. pnpm’s own record of the scripts it ran across the workspace, in `.pnpm-task-run-state-v1`, goes with the install when each file in it has pnpm’s name and contents. A run that stopped can’t carry on after cleaning, so pnpm runs its scripts again from the start. Any other file or folder in a place where pnpm writes none, such as another tool’s cache or another task runner’s records, blocks the folder. So does a package that only one of the lockfiles lists, a link anywhere else and a file written after the install. A package’s folders can have names that mean local data elsewhere, such as `dist/db` for its database code, but a file under such a name, such as `notes.db`, blocks the install. pnpm’s store has an index that lists every file of each package with its size and the hash of its contents. A file in a package’s folder that isn’t in that list, or that has another size or other contents there, blocks the install, however old it looks. A scan takes a file of the right size as it is when it has the date that pnpm gave it, or when more than 20 packages were written within seconds, as in a copied folder. **Before anything goes, Botmop reads every file and compares it with the list.** It does so before the page that asks you to confirm a removal, when you choose an install, and in automatic cleanup before it moves a worktree. An install of 1 GB took less than a second on a fast computer, and the screen shows how far the reading is. A file that Botmop can’t read isn’t confirmed. The commands in a package’s own `node_modules/.bin` are the exception, because pnpm writes them itself and lists none of them. Such a file goes with the install when it has the form pnpm gives it, with `#!/bin/sh` as the first line and a last line that begins with `# cmd-shim-target=`, and is no newer than the install. pnpm 10 writes no such last line, so there the whole file has to be as pnpm writes it. Botmop only reads the index and takes no lock, so pnpm can keep working. [The store can’t always answer.](#pnpm-store-index)

<a id="pnpm-hard-links"></a>**On most Linux computers, the files of a pnpm install are the ones in pnpm’s store.** pnpm gives each file a second name in `node_modules`, a hard link, instead of making a copy. Cleaning deletes only that name, and the store keeps the file. So the size Botmop shows is the little that cleaning frees, often less than 1 MB, and the next install takes the files from the store again. What you gain is that a finished worktree with such an install can go. To free the space in the store, run `pnpm store prune` once no checkout uses the packages. Botmop accepts a hard link only when the store that pnpm’s record names has the same file under the hash of its contents. It looks each one up before it sets the install or its worktree aside. **If even one shared file isn’t the store’s, or Botmop can’t read the store, the install stays**, and automatic cleanup keeps its worktree. Your other checkouts can share the store’s files too. They keep them. Botmop can check an install from pnpm 10.13 or newer. One from an earlier version stays.

<a id="pnpm-store-index"></a>**pnpm’s store can’t always confirm every file.** `pnpm store prune` takes packages out of the list. For the files of such a package Botmop goes by where each one is, and it has to be older than the end of the install, unless they are [shared with the store](#pnpm-hard-links). An old file you copy into it, keeping its date, goes with the install. So does an edit that another `pnpm install` followed. **An install from pnpm 10.13 to 10.28.2 stays instead**, and automatic cleanup keeps its worktree. Botmop asks the store before it moves a worktree. After the undo hour, it checks that nothing in the install changed since.

**When a package isn’t as the list says, the install stays**, and automatic cleanup keeps its worktree. A package’s own install script or a patch can change files too, and pnpm doesn’t always note that, for example with `sideEffectsCache: false`. Botmop can’t tell such a change from yours, so the install stays then as well. It also stays when it comes from a version before pnpm 10.13, because Botmop doesn’t know the records that those write, and when it uses `nodeLinker: hoisted`. Up to 10.28.2, pnpm writes `.modules.yaml` as YAML, and later as JSON. Botmop reads that YAML only in the form that pnpm gives it. **When the record is cut off, in another form or doesn’t say where pnpm’s store is, the install stays.**

When you remove a worktree yourself, the page that asks you to confirm warns you of every install from a version before pnpm 10.13. With later versions it does so only when Botmop can’t read pnpm’s record, or when a file isn’t as the store lists it, can’t be read, or has no list to compare it with.

<a id="unconfirmed-files"></a>**When Botmop can’t confirm every file of an npm or pnpm install, it says so.** The cleanup screen says it before you choose the install. If Botmop could confirm every file when you chose it and can’t any more, the install stays, and you can choose it again. Automatic cleanup takes such an install too, unless a file differs from [the list in pnpm’s store](#pnpm-store-index) or the install is from pnpm 10.13 to 10.28.2, and names it in its log, in `botmop status` and in `botmop history` during the undo hour, when everything can still come back. After that `botmop restore` makes the worktree again. The npm packages in question [come back with it](#your-changes). A file in a pnpm package doesn’t, and Botmop says so. When most packages of an npm install are in question, the install stays, and its worktree with it. A worktree that you remove yourself goes with any install. When something in it may be yours and Botmop has no copy, as in a pnpm package, the page that asks you to confirm warns you. Botmop says so again once the worktree is gone, in `botmop history` and after `botmop restore`. Keep your own files out of `node_modules`.

<a id="pnpm-earlier"></a>**An update leaves the earlier packages in place.** pnpm keeps them for about a week in case you go back, and neither lockfile lists them any more. They go with the install as long as only other packages link to them. A project that still links to one, or runs a command from one, isn’t up to date and keeps the install. Each of these packages has to be the one its folder names, with nothing written to it after the install. A store that an earlier install kept inside `node_modules` goes too, unless it notes other checkouts that use it.

**pnpm can keep the packages of several checkouts in one store**, such as one in the main checkout, with `virtualStoreType: global`. A worktree’s install then holds only links into that store, the commands and pnpm’s records. Botmop accepts it when the record names that store in both of the ways pnpm writes it, and each link and command leads to a package in it that both lockfiles list. It reads each such package’s `package.json` in the store and nothing else there. Cleaning removes the links and never touches the store, which the other checkouts still use. A link to a package that the lockfiles don’t list, or to anywhere else, blocks the install. A store Botmop can’t place, or a package missing from it, gives its own reason.

<a id="tool-files"></a>**Some tools leave files in an install after it, and write them again when they need them.** Vite bundles its config file into `node_modules/.vite-temp` and deletes the copy once it has loaded it, so one is left only when Vite stopped first. Miniflare, which runs Cloudflare Workers on your computer for Wrangler, saves what Cloudflare tells it about where a request comes from in `node_modules/.mf/cf.json`, and fetches it again when it’s gone. Such a file goes with npm and pnpm installs when the project or a package below it lists the tool: Vite or Vitest for a bundled config, named as Vite names it, and Wrangler, Miniflare or the Cloudflare Vite plugin for `cf.json`, read as JSON of the shape Miniflare writes. Any other file in those folders blocks the install.

<a id="shared-links"></a>**A link right inside `node_modules/.cache` goes with an npm or pnpm install, whatever it points to.** Projects put such a link there to share a browser download between checkouts. Botmop deletes only the link. It never opens what the link points to, so the shared folder stays as it is. A link that leaves the install from any other place, including a folder inside `.cache`, still keeps the install and its worktree. So does one whose name means [local data or credentials](#local-data-names).

<a id="copied-browsers"></a>**A Playwright browser folder copied from another checkout can go.** Playwright notes in `.links` each copy of Playwright that put browsers in the folder, and a copied folder still names the checkout it came from. Botmop accepts such an entry when that checkout has its own folder in the same place, not a link to this one, which names the same copy of Playwright. That checkout’s Playwright then finds its browsers in its own folder: while that Playwright is still there, each browser it uses that the copy holds has to be complete in the other folder. Each browser in the copy has to be one that this checkout’s Playwright uses, or one that is complete in the other folder, as in a worktree that never ran Playwright itself. A browser in the other folder counts only in a folder of its own there, not a link to this one’s. Botmop only reads the other folder. An entry for a checkout without such a folder still blocks cleanup, because that checkout may use this one. An entry may name Playwright where npm puts it or where pnpm does, in `node_modules/.pnpm`, and Botmop reads that Playwright’s list of browsers where the entry says. It reads this checkout’s own list the same way when `node_modules/playwright-core` is the link pnpm makes. A list that is there but can’t be read keeps the folder.

## What blocks folder cleanup

- **Git** reports local changes, untracked work, a lock, an operation in progress, notes from a merge or rebase that may not be finished, hidden index flags, submodules or unsupported settings. Files covered by [Git’s ignore rules](https://git-scm.com/docs/gitignore) don’t count as untracked work. A repository can override your personal excludes file. Ignored files still keep the [merged PR rule](rules.md#merged-pull-requests) from removing the worktree, except [Finder’s `.DS_Store`](#finder-files), and only the project’s own rules can mark a folder as generated.
- **The Codex app** still manages the worktree. It keeps a record of the thread in the worktree’s folder inside `.git`, and while that record is there Botmop leaves the worktree to the app.
- **Activity** includes a recorded open session, a [chat](#chats) that is open in the worktree and a program using it, such as a running agent. Botmop also skips pinned worktrees and those it can’t inspect.
- **A recent chat** counts like a recent change, even when no file changed.
- **Files** include unexpected symlinks and hard links, special files, another owner or a different volume. A link right inside [`node_modules/.cache`](#shared-links) is fine, and so is a file that a pnpm install [shares with pnpm’s store](#pnpm-hard-links).
- <a id="nested-repositories"></a>**Another Git repository** anywhere inside keeps the whole worktree and every folder in it, with or without a `.git` folder around it. Its commits can be nowhere else, however old they are. That includes a bare repository in a cache, an install or a build folder, and one your project keeps in Git as a test sample. The repositories SwiftPM keeps in a [`.build` folder](#supported-outputs) that passes are the exception.
- <a id="local-data-names"></a>**Names that mean local data or credentials** include `.env` files, databases such as `notes.db`, keys and certificates, `.npmrc`, logs, backups, test results and folders called `secrets`, `coverage` or `.wrangler`. A sample of its settings that an npm or pnpm package ships, `.env.sample` or `.env.example` beside its `package.json`, can go with the install. So can a package’s own folders with such names, such as `Log`, when each file in them passes.
- **Something changed** after review, such as the checkout, folder, parent directory, permissions, contents or PR.
- **Staging failed.** Botmop needs private storage on the same volume. It won’t copy files across devices and delete the originals.

<a id="finder-files"></a>**Finder’s `.DS_Store` doesn’t keep a finished worktree.** Finder writes this file when someone opens a folder, and it only stores how the folder looks. When Git ignores it, it goes with the worktree. Botmop copies it first, unless it is in a folder that [goes without a copy](#local-files), such as a build that passes Botmop’s checks. To count as Finder’s, it has to be a regular file of at most 16 MiB that starts with Finder’s signature. Anything else with that name, such as a link, is like any other ignored file: it keeps the worktree, unless the project ignores it and the rule or automatic cleanup [copies such files first](rules.md#copy-other-ignored-files).

These still keep the worktree, with or without Finder’s file in them:

- A `node_modules` folder that doesn’t pass Botmop’s checks.
- A folder such as `secrets`, when the project ignores Finder’s file there and the rule or automatic cleanup [copies ignored files](rules.md#copy-other-ignored-files).
- [Another Git repository](#nested-repositories).

A [rule you approved in 0.1.0](rules.md#merged-pull-requests) refuses Finder’s file like every other ignored file.

**Codex and Claude Code can stay open during interactive cleanup.** Scripted `botmop clean` runs skip worktrees held by an open agent app or queue eligible folders with `--when-quiet`. A worktree that has been idle long enough is eligible unless a program is using it, or a chat or recorded session there is still open. [Scheduled cleanup](rules.md#agent-sessions) of an agent’s worktree also needs a record that every session there ended. Botmop checks local processes, open files, working directories, recorded session events and the agents’ own records of their chats. Read the list before you confirm, because it can miss an agent that waits without any of these in the worktree. It can also miss custom app locations, other users and remote jobs. On Linux, it also finds your own programs in a container that shares the worktree. If Codex or Claude Code hides its open files on Linux, Botmop holds every worktree until it quits. Other programs that hide their files can go unnoticed. Avoid automation on shared machines, network mounts and untrusted repositories.

### Chats

**Botmop reads which folders your Claude Code and Codex chats use, when each was last used and which chats are open.** It needs no setup, and older chats count too. It never reads what was said and never writes to an agent’s folder.

| Agent | What Botmop reads |
| --- | --- |
| Claude Code, in `~/.claude` or `CLAUDE_CONFIG_DIR` | The list of running sessions, and the names and dates of the chat files for each folder |
| Codex, in `~/.codex` or `CODEX_HOME` | The folder, worktree and date of each chat in its database, and which chats an app has open |

- An open chat holds the worktree it works in. After it closes, the idle period counts from its last use.
- A chat that starts while Botmop works stops the cleanup, up to the moment the deletion begins.
- A Codex chat that started in the main checkout counts for the worktree Codex linked it to. A Claude Code chat counts for the folder it started in, and for a worktree its session moved to.
- Neither agent promises to keep these records as they are. When Botmop finds something it doesn’t know, it says “Botmop can't read Codex chats” or the same for Claude Code. Look for open chats yourself before you clean, because the list doesn’t show them.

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
| `Intent` | If history says that nothing was moved, [close the receipt](#finish-an-interrupted-cleanup). Otherwise check the original and staging paths. Restoring one that never moved pins its worktree. |
| `Staged` | Restore a worktree staged by automatic cleanup or a scheduled merge rule. You have at least an hour, not counting the time your computer sleeps. |
| `Held` | Inspect the staging path in history, then restore the folder or [finish the cleanup](#finish-an-interrupted-cleanup). |
| `Trashed` | Restore the folder while it remains in Trash. |
| `Removing` | Restore what remains, which may be only part of the folder, or [finish the cleanup](#finish-an-interrupted-cleanup). A scheduled worktree removal that stops partway does that by itself, see [below](#stopped-removal). |
| `Removed` | Rebuild generated files. You can recover a whole worktree while its Git recovery reference exists, with its [local files](#local-files) while Botmop keeps the copy. |
| `Restored` | The worktree stays pinned until you run `botmop unkeep <ID>`. |

Replace `R000001` with the receipt ID from your history.

```sh
botmop restore R000001
```

Restore also works while Botmop cleans up something else. The other command waits a moment, then goes on without that worktree. If it was cleaning another folder of the same worktree, that folder stays set aside, and `botmop history` says how to put it back or finish the cleanup.

A folder goes back to its worktree also after a new commit or on another branch. If a restore is stopped before the folder or worktree is back, the next run brings it back. When the worktree is back but some of its [local files](#local-files) aren’t, run `botmop restore` again.

<a id="stopped-removal"></a>**A scheduled removal that stops partway puts the worktree back.** Botmop checks for programs, sessions and the merge again before each build folder it deletes. When one of those checks fails, nothing more goes. The worktree returns to its folder with its commits and local files, and the log names the build folders that had begun to go. A rule then counts its quiet days from the start. When a different file is in the way of a local one, the cleanup stays open. Botmop then keeps both the worktree and the copy, however long it takes, and `botmop status` names the commands. The next run puts back the rest once that file is gone. Until then, each run also puts back a copied file that you deleted meanwhile. Or you decide: `botmop restore` tries once more, `botmop discard` closes the cleanup, and either one starts the copy’s [time limit](#local-files). Decide before you go back to a version earlier than 0.3.23, which starts the time limit by itself. If you move or delete that worktree first, Botmop still keeps the copy until you decide. Then `botmop restore` makes the worktree again with those files, and `botmop discard` deletes the copy. If something else is in that folder by then, the worktree stays set aside. The log and `botmop status` say so and give you the command, such as `botmop restore R000001`. The next run tries again too, so moving the other folder away is enough.

Restore won’t overwrite a new folder. If a build recreated the path, inspect both copies before moving the new one aside. If the parent or Git registration changed, preserve both paths and recover manually.

### Finish an interrupted cleanup

A held folder keeps its worktree out of later cleanups. If you don’t need the folder, delete Botmop’s copy.

```sh
botmop discard R000001
```

**This permanently deletes the copy, including any edits.** Type `DISCARD R000001` to confirm. The folder in your worktree stays as it is.

Botmop refuses while a program uses the copy, or if the copy contains something Botmop doesn’t delete, such as a link to another folder. The links of a pnpm install are the exception: its check said where each one goes when you chose it, and deleting a link never touches what it leads to. It never discards a whole worktree. Restore that and remove it with `git worktree remove`.

When a cleanup stopped before it moved anything, history says “Nothing was moved”. The same command then only closes the receipt, also after a new commit in the worktree. The worktree stays as it is, and later cleanups can include it again. Botmop’s copy of the [local files](#local-files) goes when the worktree still has them all. If one changed or went since, the copy stays, and `botmop restore` puts back the missing ones.

### If macOS blocks access to Trash

Botmop stages each folder under its receipt ID before moving it to Trash. It never empties Trash or switches to permanent deletion if the move fails.

1. Look up the name in `botmop history`. If the move stopped midway, check both staging and [Finder’s Trash](https://support.apple.com/guide/mac-help/delete-files-and-folders-on-mac-mchlp1093/mac) for the receipt ID.
2. Choose **Put Back** in Finder. If unavailable, move the original folder to the staging path Botmop printed. Use the exact receipt ID as its name.
3. Retry `botmop restore` with that ID. Botmop verifies the folder before returning it to the worktree.

### After Git removes a worktree

Interactive removal, [automatic cleanup](automation.md) and the [merged PR rule](rules.md#merged-pull-requests) all keep the original branch when it exists. Restore checks out the saved commit on a new branch such as `botmop/recover-R000001` and puts the [local files](#local-files) back. Botmop keeps the reference under `refs/botmop/recovery/` for at least 30 days, and as long as it has a copy of the local files. A later run can remove it only if it’s unchanged and a local branch still contains the commit.

## State and privacy

**Keep the state directory while receipts are pending.** It can contain staged files and [copies of local files](#local-files), which may include secrets. The default is `~/.local/state/botmop`, or `$XDG_STATE_HOME/botmop` when set. The journal stores paths, file identities, commit IDs, content hashes, rules, hashed session IDs and decisions.

The scanner runs locally, without telemetry or builds. It reads the folders and dates of your [Claude Code and Codex chats](#chats), and never what was said. Only [automatic cleanup](automation.md#turn-on-automatic-cleanup) and a rule for merged PRs contact GitHub. They use `gh` to read repository and PR metadata, including source branch names.

Before uninstalling, [run `botmop off`](automation.md#remove-botmop) and resolve pending receipts. Delete old hooks yourself if it names lines that it can’t remove. If you set up rules, also [stop the hourly job](rules.md#change-or-stop-rules) and remove the hooks they use. Restore any worktree whose local files you still need first. Deleting the state directory deletes their copies.
