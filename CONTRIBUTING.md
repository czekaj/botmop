# Contributing to Botmop

A useful contribution can be as small as a reproducible case where a cache was held unexpectedly. Include the expected decision and a synthetic directory layout. Replace repository names, branch names and local paths with examples.

For potential data loss, use the [private reporting instructions](SECURITY.md).

## Local development

**Botmop deletes folders. Run it and its tests only in a container, never on your own computer.** Use any Docker-compatible tool, such as OrbStack or Docker Desktop.

```sh
scripts/test.sh
```

The script copies the source into a disposable Linux container, then runs the format, lint and test checks. The container can’t see your files, and its network is off while the checks run. The image also builds small [sample projects](tests/real) with Vite, Vitest and VitePress, so the tests cover real output.

To try a command, pass it to the script.

```sh
scripts/test.sh cargo run --locked --offline -- --help
```

`cargo test` and `cargo run` refuse to start anywhere else, and so does a development build started directly. `cargo build`, `cargo clippy` and `cargo fmt` work as usual.

In a new test, get folders from `botmop::disposable::folder()`. The lint check rejects other ways to create or delete them. Keep real worktrees, network services and personal agent settings out of tests.

The container covers Linux. GitHub’s hosted macOS runners check behavior that Linux can’t, such as APFS sizes.

## Website

Open [site/index.html](site/index.html) in a browser. For a local Cloudflare preview, use Node.js 22.19 or later and run these commands from the repository root.

```sh
npm ci
npm run check
npm run dev
```

The check runs a Wrangler dry run. The local server serves only `site/`.

Check both install methods and both demo outcomes with a keyboard and on a narrow screen. Keep the demo on sample data. The site bundles its fonts and artwork and needs no build step.

## Releasing a version

Every pull request into `main` ships a release. Include the version change in the same PR. Leave the merge to the maintainer.

1. Increase the patch version in `Cargo.toml` by one. For a minor or major release, increase that number by one and reset the smaller numbers to zero.
2. Run `cargo check` and commit the updated `Cargo.lock`.
3. Add a `## X.Y.Z` section to `CHANGELOG.md` with the changes users will see.

The Release check compares the version with the base branch, reads the release notes, builds each download and tries it on an Intel Mac and on Linux. If another release lands first, update the version in all three files.

After the merge, GitHub repeats the checks, tags the commit and publishes the downloads with their checksums. It then updates the formula in [czekaj/homebrew-tap](https://github.com/czekaj/homebrew-tap) and installs the new version from there. To change the formula, edit `scripts/formula.sh`, because each release replaces the published copy. If only that last step fails, run the **Release** workflow by hand on `main`.

The Apple silicon download isn't run before a release for now. GitHub has few Apple silicon Macs and cancels a job that waits 15 minutes for one, which stopped a release until someone ran the job again. An Intel Mac checks that download's signature and that it is built for Apple silicon.

## Adding an output format

1. Describe the producer, default path, expected contents, how to regenerate the data and what could be unique.
2. Add a recognizer in [artifact.rs](src/artifact.rs). Keep discovery cheap and verify the complete selected tree before returning a target. Never run a package script or project configuration to classify files.
3. Add a positive fixture and at least one counterexample where the same folder name contains user work. Exercise changed contents, links and stale permissions when relevant.
4. Document the scope, reinstallation cost, recovery behavior and reason codes. Check the narrow terminal view and JSON report.

## Pull requests

Keep the change focused on one user outcome. Include the before and after behavior, a minimal reproduction and the checks you ran. For changes to deletion or recovery, explain what an interruption at each new step leaves on disk.

## Commit messages

Write the pull request title and each commit subject as a [conventional commit](https://www.conventionalcommits.org/en/v1.0.0/): a type, a colon and a space, then what changes.

```text
feat(ui): open a status card with Enter
fix(clean): skip a folder that changed after review
docs: explain how to verify a download
```

- **Type:** `feat` for something new, `fix` for a bug, or one of `docs`, `style`, `refactor`, `perf`, `test`, `build`, `ci`, `chore` and `revert`. Write it in lowercase.
- **Scope:** the part of Botmop the change touches, in parentheses, such as `(ui)` or `(clean)`. Leave it out when it adds nothing.
- **Breaking change:** put `!` before the colon when a command, flag, report field or saved rule stops working as before, as in `feat(report)!: rename ready_bytes`.

Pull requests are squashed when they merge, so `main` gets one commit per pull request, titled with the pull request’s title.

A check on every pull request reads the title and each commit subject. It skips merge commits. It accepts the `Revert "…"` and `Reapply "…"` subjects that Git and GitHub write for a revert.

GitHub proposes subjects such as `Update README.md` when you commit in the browser or accept a review suggestion. Replace them before you commit.

To fix a title, rename the pull request. To fix a commit subject, reword the commit and push the branch again.
