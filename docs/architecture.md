# Architecture

Botmop is one Rust package. The CLI handles interaction and the library evaluates local evidence and executes changes. The same output verifier runs for previews, first cleanup and scheduled rules.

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
| [git](../src/git.rs) | Discover repositories, verify both ends of a registration, inspect Git state and compare tracked bytes to the commit |
| [disk](../src/disk.rs) | Account for private storage, hash manifests, anchor filesystem operations to directory handles and rename without overwriting |
| [artifact](../src/artifact.rs) | Check supported output formats and reject unfamiliar layouts |
| [activity](../src/activity.rs) | Capture local process and open-path evidence |
| [inventory](../src/inventory.rs) | Combine checks into a report and prevent overlapping output estimates |
| [policy](../src/policy.rs) | Apply observation windows and explain reason codes |
| [provider](../src/provider.rs) | Isolate GitHub reads and check source identity |
| [journal](../src/journal.rs) | Persist grants, session observations, pins and receipts |
| [maintenance](../src/maintenance.rs) | Revalidate, stage, restore and remove approved items |
| [removal](../src/removal.rs) | Model the chosen method and ask macOS to move a staged folder to Trash |
| [setup](../src/setup.rs) | Collect and confirm cleanup preferences and repository rules |
| [console](../src/console.rs) | Format plain reports, sizes and status explanations |
| [ui](../src/ui.rs) | Render keyboard controls, progress, method selection and review with Ratatui |

## Execution boundaries

A scan reads local data and creates no journal. Approval records a bounded scope. An output target binds its checkout, relative path, parent identity, directory identity and BLAKE3 manifest. A scheduled rule binds a repository and root by device and inode. New observations restart the clock if the fingerprint changes.

One exclusive writer locks the private journal. A snapshot is written to a temporary file, synchronized, atomically replaced and followed by a directory sync. An intent precedes each move. A later command can identify a possible interruption without replaying deletion.

The selected method is stored with each queued job and output rule. A later settings change cannot redirect an approved job. For Trash, Botmop records the destination returned by [FileManager](https://developer.apple.com/documentation/foundation/filemanager/trashitem%28at%3Aresultingitemurl%3A%29). A failed Trash move stops the operation.

Permanent deletion walks a fresh staged manifest in reverse. Each regular file is checked again before unlinking. Newly introduced entries keep their parent directory from being removed. Checkout retirement goes through Git and keeps its own recovery reference. No operation falls back to recursive force deletion.

## Trust boundary

Use a trusted machine, Git installation, executable search path, repositories and state directory. The tool ignores inherited Git variables, disables hooks, filesystem monitors and lazy fetching for its Git commands, and rejects unsupported filters and submodules. It cannot defend against another program with the same user privileges changing state or racing the last filesystem check.

The [integration suite](../tests/safety.rs) creates local repositories. Synthetic providers, process observations and clocks make failures and waiting periods reproducible without network access or real agent data.
