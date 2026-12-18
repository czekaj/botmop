# Architecture

The terminal and JSON reports share one Rust library. The same checks run during previews, one-time cleanup and scheduled jobs.

```text
Git registration ──┐
Process snapshot ──┼── inventory ── report ── terminal / JSON
Disk usage ────────┘       │
                           └── approved scope ── fresh checks
                                                       │
GitHub PR evidence ─── merged rule only ────────────────┤
                                                       ▼
                                          intent → move → recheck
                                                      │
                                          hold / Trash / remove
```

| Module | Responsibility |
| --- | --- |
| [projects](../src/projects.rs) | Find repositories in the current folder, agent storage and project folders |
| [git](../src/git.rs) | Verify both ends of a registration, inspect Git state and compare tracked bytes to the commit |
| [disk](../src/disk.rs) | Account for private storage, record outlines and manifests, anchor filesystem operations to directory handles and rename without overwriting |
| [artifact](../src/artifact.rs) | Check supported output formats and reject unfamiliar layouts |
| [activity](../src/activity.rs) | Capture local process and open-path evidence from `ps` and `lsof` on macOS or `/proc` on Linux |
| [inventory](../src/inventory.rs) | Combine checks into a report and prevent overlapping output estimates |
| [policy](../src/policy.rs) | Apply observation windows and explain reason codes |
| [provider](../src/provider.rs) | Isolate GitHub reads and check source identity |
| [journal](../src/journal.rs) | Persist grants, session observations, pins and receipts |
| [maintenance](../src/maintenance.rs) | Revalidate, stage, restore and remove approved items |
| [removal](../src/removal.rs) | Model the chosen method and ask macOS to move a staged folder to Trash |
| [report](../src/report.rs) | Describe what a scheduled check changed and post it to a chat webhook |
| [setup](../src/setup.rs) | Collect and confirm cleanup preferences and repository rules |
| [console](../src/console.rs) | Format plain reports, sizes and status explanations |
| [ui](../src/ui.rs) | Render keyboard controls, progress, method selection and review with Ratatui |

## From preview to removal

A scan reads local data without creating a journal. It checks several worktrees at a time and reports each one when its check ends, so the browser can list them before the scan is over. An approved folder is tied to the checkout, relative path, parent and directory identities, and an outline of the folder. The outline is a BLAKE3 hash of every entry’s name, inode, mode, size and times, including the change time that no program can set back. A scan doesn’t read the files themselves. Cleanup does, once before it moves the folder and once after, and the two readings have to agree. Rules identify the repository and worktree root by device and inode. A changed fingerprint restarts observation.

Only one process can write the journal at a time. It syncs a temporary snapshot, replaces the journal atomically and syncs the directory. Recording intent before each move lets later commands detect interruptions without repeating a deletion.

Queued jobs and rules keep the method approved at setup.

- **Trash** records the destination returned by [FileManager](https://developer.apple.com/documentation/foundation/filemanager/trashitem%28at%3Aresultingitemurl%3A%29). A failed move stops cleanup.
- **Permanent deletion** reads every file in the staged folder into a fresh manifest, then walks it in reverse. Botmop compares each file’s contents with the manifest before unlinking it. New entries prevent removal of their parent directory.
- **Worktree retirement** uses Git and keeps a recovery reference. Botmop never falls back to recursive force deletion.

## Trust boundary

Botmop assumes a trusted machine, Git installation, executable search path, repository and state directory. Its Git commands ignore inherited Git variables and disable hooks, filesystem monitors and lazy fetching. The only personal setting they use is the global ignore list, and only to look for local changes. Botmop rejects unsupported filters and submodules. A process with the same user privileges can still change state or race the final filesystem check.

The [integration tests](../tests/safety.rs) use temporary repositories, simulated GitHub responses, process snapshots and clocks to reproduce failures and waiting periods offline.
