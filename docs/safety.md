# Safety and recovery

**Treat an approved output directory as disposable.** Botmop checks structure and contents, but a hand edit that looks like generated code can pass those checks. Keep source files, credentials, test evidence and unique assets outside enrolled paths.

## Supported outputs

Every target must be a real, ignored, untracked directory in a registered linked checkout. The package metadata must be tracked. A name alone never authorizes removal.

| Type | Recognized paths | Evidence and common holds |
| --- | --- | --- |
| Vite site | `dist`, `dist-test` inside a package | A build script, an HTML entry referencing a hashed JavaScript bundle and an allowed file layout. Additional HTML pages need indexed routes. Later writes relative to a recognized completion record block cleanup. |
| Vite dependencies | `node_modules/.vite`, `.vite-cache/deps` | Declared Vite dependency, cache index and matching optimized files. Unknown folders or entries block cleanup. |
| Vitest | `node_modules/.vitest-cache` | Declared Vitest dependency, cache signature, lockfile hash and known entry names. Temporary entries block cleanup. |
| npm | `node_modules` with `--downloads` | Tracked package lock, version 3 installation record and matching package versions and integrity metadata. Links, nested cache candidates and later file writes block the parent. |
| Playwright | Checkout-local directories ending in `playwright` under `node_modules/.cache` with `--downloads` | Known browser revisions and installation markers. A consumer directory such as `.links` blocks cleanup. |

npm package metadata does not guarantee the registry is reachable or verify every installed file against its original archive. Many npm installations have executable symlinks and will be protected. Shared package stores, global browser caches, generic build directories and other ecosystems are outside the cleanup scope.

## What blocks cleanup

- Git reports a locked checkout, an in-progress operation, untracked work, local changes, hidden index flags, submodules or unsupported configuration.
- The checkout is pinned in Botmop, a recorded session remains open, a process is using the worktree, or process inspection failed.
- A candidate contains a symlink, a multiply linked regular file, a special file, recognizable sensitive data, a different owner or a different device.
- The Git registration, approved path, parent, contents, PR or permissions changed. An approval for one target cannot be applied to a replacement.
- The private state directory is unavailable on the same volume. Botmop does not fall back to copying and deleting across devices.

Botmop uses local ownership hints, current-user process names, open files, working directories and any recorded session events. App identification is conservative for standard paths. A live app can hold several checkouts. Custom locations and external supervisors may be invisible. Botmop cannot guarantee that a remote task, another user or a concurrent process will stay idle. Avoid automation on shared machines, network mounts or untrusted checkouts.

### Estimates

Sizes use decimal units. The estimate combines available private-file sizes and allocated bytes for files without private-size information. Botmop counts hard-linked storage separately. On other filesystems a clone can still inflate the estimate. Free space after deletion depends on snapshots, open handles and unrelated filesystem activity. Staging alone receives no credit.

## Recovery

Start with

```sh
botmop pause
botmop history
```

| Receipt | What happened | Available action |
| --- | --- | --- |
| `Intent` | A durable record was saved before a move. | Check both paths. Restore can recognize an unchanged original if the move never happened. |
| `Staged` | A whole checkout is waiting for the one-hour deadline. | Restore it to the original vacant path. |
| `Held` | A move needs review or a check failed. | Inspect the staged path shown in history. Restore when the destination is vacant. |
| `Trashed` | macOS moved the folder to Trash. | Use `botmop restore` before the item is permanently deleted. |
| `Removing` | A purge started and completion is uncertain. | Preserve any remaining files. A restore may return only the surviving portion. |
| `Removed` | Removal completed. | Rebuild outputs. A retired checkout can be recreated while its recovery ref exists. |
| `Restored` | The checkout or output was returned. | It stays pinned until you explicitly unpin it. |

Use the receipt ID from your history.

```sh
botmop restore R000001
```

Restore refuses to overwrite a replacement. If a build has already recreated the directory, inspect both versions before moving the new one aside. If the registration or parent has changed, preserve both paths and recover manually.

**macOS Trash.** Botmop stages each folder under its receipt ID, then asks macOS to move it to Trash. `botmop history` shows the resulting name and original path. A Trash move counts as **0 B reclaimed**. Botmop never empties Trash or switches to permanent deletion if the move fails. If the operation was interrupted, check both staging and Trash for the receipt ID.

If macOS blocks direct recovery, locate the item in [Finder’s Trash](https://support.apple.com/guide/mac-help/delete-files-and-folders-on-mac-mchlp1093/mac). Choose **Put Back** if available. Otherwise move the original folder to the staging path printed by Botmop, using the exact receipt ID as its name. Retry `botmop restore R000001` with your receipt ID. Botmop verifies the folder’s identity before returning it to the worktree.

**Permanent deletion.** There is no backup of deleted outputs. Rebuild them from source.

**Whole worktrees.** A separate rule uses Git to retire the worktree and keeps the original branch. After removal, restore checks out the saved commit on `botmop/recover-R000001`. The extra reference lives under `refs/botmop/recovery/` for at least 30 days after removal. A later run can expire it only if a surviving local branch contains the commit and the reference is unchanged.

## State and privacy

The journal and private staging live in `$XDG_STATE_HOME/botmop` or `~/.local/state/botmop`. The journal records local paths, identities, commit IDs, content digests, rule scopes, hashed session IDs and decisions. The staging directory can temporarily hold actual files. **Do not delete the state directory while receipts are pending.**

The scanner does not send telemetry, read agent transcripts or run builds. A merged-PR rule uses the authenticated `gh` CLI to read GitHub repository and PR metadata, including the source branch name. Other rules operate locally.

To stop using Botmop, pause it, unload the [hourly job](automation.md#schedule-on-macos), remove hook entries you installed and resolve pending receipts before uninstalling the binary.
