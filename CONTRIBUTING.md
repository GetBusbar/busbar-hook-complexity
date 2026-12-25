# Contributing to busbar-hook-complexity

Thanks for your interest in improving `busbar-hook-complexity`.

## Ground rules

- Be respectful and constructive in all project spaces (see
  [CODE_OF_CONDUCT.md](CODE_OF_CONDUCT.md)).
- By contributing, you agree your contributions are licensed under the project's
  [Apache-2.0](LICENSE) license.
- Security issues go through [SECURITY.md](SECURITY.md), **not** public issues.

## Layout

Every busbar plugin repo has the same skeleton. This one is a two-crate Cargo workspace: `hook-complexity/` holds the plugin's logic and `hook-complexity-plugin/` is the thin `cdylib` that packages it as a droppable `kind: hook` plugin. `busbar` itself is a git dependency selecting the symbolic tag in `.busbar-ref` (`engine-green` in `Cargo.toml`), while the exact resolved SDK commit is pinned in `Cargo.lock` (`busbar-plugin-sdk`). The CI, release, dependency and lint configuration
are rendered by `busbar-release plugin heal` from the fleet template (example-private/busbar-release
`template/`), [busbar's plugin registry](https://github.com/GetBusbar/busbar/blob/main/plugins.yaml)
and busbar's dependency policy (`fleet/deps.toml` and the root `[workspace.dependencies]`
at the resolved SDK commit); change them there, not here.

## This repo tests itself against busbar

Internal CI tests against the symbolic tag in `.busbar-ref` (resolved to the locked SDK commit in `Cargo.lock`). It runs formatting,
strict Clippy, dependency checks, this repository's Rust tests against the linked door (`PLUGIN`)
and wire golden transcript, and the conformance suite (`testing/conformance/cases.toml`) against
the freshly built `cdylib` (`BUSBAR_PLUGIN_CDYLIB`).

Keep product assertions in this repository. Exercise both actual loading paths and retain negative
cases that distinguish a refused input or failed operation from success. There is no shared kind
script or generated host adapter. Configure any real service backends and existing test-only
features in this repository's registry entry; test-image features do not change production builds.

The plugin keeps its own `Cargo.lock`. Heal seeds its resolution from busbar's lock at the resolved SDK commit;
this does not make the two complete dependency graphs or every resolved version identical.

## Before you open a pull request

```bash
cargo fmt --all -- --check
cargo clippy --workspace --all-targets --locked -- -D warnings
CLIPPY_CONF_DIR=clippy-crate-wide cargo clippy --locked --workspace --all-targets --all-features -- -D clippy::disallowed_macros -D clippy::disallowed_methods -D clippy::disallowed_types
cargo build --release --locked -p busbar-hook-complexity-plugin --lib --features dropped-in
cargo test --release --workspace --locked
```

The second Clippy pass applies the crate-wide rules in
[clippy-crate-wide/clippy.toml](clippy-crate-wide/clippy.toml).

Add or update tests for any behavior change, and update the README when you change
behavior or config. Keep commits focused and describe what changed, why, and how it
was verified.
