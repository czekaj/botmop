# Contributing to Botmop

A useful contribution can be as small as a reproducible case where a cache was held unexpectedly. Include the expected decision and a synthetic directory layout. Replace repository names, branch names and local paths with examples.

For potential data loss, use the [private reporting instructions](SECURITY.md).

## Local development

Use a recent stable Rust toolchain and Git. The project targets macOS first. Linux CI exercises portable behavior and allocation-based estimates.

```sh
cargo build --locked
cargo fmt --all -- --check
cargo clippy --locked --all-targets -- -D warnings
cargo test --locked
```

To inspect the CLI from a checkout, use `cargo run --locked -- --help`. Specify `--repo` with a disposable repository when trying discovery. Keep real user worktrees, network services and personal agent settings out of tests.

## Website

Open [site/index.html](site/index.html) in a browser. For a local Cloudflare preview, use Node.js 22.19 or later and run these commands from the repository root.

```sh
npm ci
npm run check
npm run dev
```

The check runs a Wrangler dry run. The local server serves only `site/`.

Check both install methods and both demo outcomes with a keyboard and on a narrow screen. Keep the demo on sample data. The site bundles its fonts and artwork and needs no build step.

## Adding an output format

1. Describe the producer, default path, expected contents, how to regenerate the data and what could be unique.
2. Add a recognizer in [artifact.rs](src/artifact.rs). Keep discovery cheap and verify the complete selected tree before returning a target. Never run a package script or project configuration to classify files.
3. Add a positive fixture and at least one counterexample where the same folder name contains user work. Exercise changed contents, links and stale permissions when relevant.
4. Document the scope, reinstallation cost, recovery behavior and reason codes. Check the narrow terminal view and JSON report.

## Pull requests

Keep the change focused on one user outcome. Include the before and after behavior, a minimal reproduction and the checks you ran. For changes to deletion or recovery, explain what an interruption at each new step leaves on disk.
