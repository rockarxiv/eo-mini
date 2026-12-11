# Working on EO Mini

EO Mini (`eom`) is a single Rust binary. The design is in `docs/plan.md`, the build order in `docs/slices.md`. Slice 1 (the binary, the store and the validator) is built; later slices add to it.

## Commands

```sh
cargo build
cargo test --locked            # unit tests and tests/*.rs
cargo fmt --check
cargo clippy --all-targets -- -D warnings
cargo run -- validate --builtin   # the shipped pipelines and actions must stay clean
```

CI (`.github/workflows/ci.yml`) runs all of these on Linux and macOS on every push, then builds `eom` for x86_64 Linux (musl), arm64 macOS and x86_64 macOS as artifacts.

Tests never touch your real EO Mini data: set `EOM_DATA_DIR` and `EOM_CONFIG_DIR` to temporary folders when you run `eom` by hand.

## Layout

- `src/main.rs`: the command line.
- `src/validate.rs`: every `eom validate` rule. Each finding has a code; `docs/pipelines.md` lists them, and `tests/validate.rs` has a test for each.
- `src/pipeline.rs`, `src/actions.rs`, `src/scripts.rs`: the pipeline format, actions and the shipped script manifests.
- `src/store.rs`: the SQLite store and its migrations. Migrations only add; never edit one that has shipped, add the next one.
- `src/contract.rs`: the contract number and `--contract-range`. Bump the contract only for a change the plugin must know about.
- `src/init.rs`, `src/doctor.rs`, `src/commands.rs`: `eom init`, `eom doctor`, and install, migrate, status and log.
- `templates/`: the pipelines and actions `eom init` writes and `eom validate --builtin` checks.

## Rules

- Each slice adds its own checks to `eom doctor`.
- Exit codes: 0 fine, 1 problems found, 2 can't run here (not a project, no store), 3 contract outside the caller's range.
- Messages to people are plain sentences that say what to do next.
