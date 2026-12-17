# Working on Botmop

**Botmop deletes folders. Never run it or its tests on the user's computer.** That includes temp folders, a fake home folder and an agent sandbox.

- Run the checks with `scripts/test.sh`. It uses a disposable container with no host folders and no network.
- To run one command, pass it to the script, such as `scripts/test.sh cargo test --locked --offline accented`.
- `cargo build`, `cargo clippy` and `cargo fmt` are fine on the computer because they don't start Botmop.
- Never mount a host folder into the container.

## Writing tests

- Get folders from `botmop::disposable::folder()`. In `tests/safety.rs`, start with `Fixture::new()`.
- Test cleanup rules against the sample projects in `tests/real` when a build tool's real output matters.
- Use fixtures for GitHub, Trash and agent sessions. Don't use the real ones.

## Gates

These stop accidents. Don't weaken, bypass or imitate them to make a command work. If a gate blocks something you need, ask the user.

- `.cargo/config.toml` refuses `cargo test` and `cargo run` outside a container or GitHub's hosted runners.
- Development builds refuse to open the journal there, so they can't change files even when started directly.
- `clippy.toml` rejects tests that create or delete files without the approved helper.
