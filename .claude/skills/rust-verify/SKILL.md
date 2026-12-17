---
name: rust-verify
description: Verify a Rust change before reporting it done - formatting, lints, tests, doc tests, docs, benches, the supported platforms (browser wasm32, Android, iOS, Linux, Windows, macOS), MSRV, Miri for unsafe code and unused dependencies. Use after every phase or change to Rust code, before saying it builds or passes, and when asked to verify, check or test a change.
---
Goal: every check below that applies has run on the final state of the change, and the report
says exactly what ran, what passed and what was skipped.

Always
- Format: `cargo fmt --check`. If files the change didn't touch are unformatted already, check
  only the touched ones (`rustfmt --edition <edition> --check <files>`) and don't reformat the
  others; list them as a follow-up.
- Lints: `cargo clippy --all-targets --all-features -- -D warnings`.
- Tests: `cargo test --all-features` (unit, integration and doc tests).
- Benches build: `cargo bench --no-run`; examples too, if there are any: `cargo build --examples`.
- Docs: `RUSTDOCFLAGS="-D warnings" cargo doc --no-deps --document-private-items` (catches
  broken intra-doc links, also from private items).

When it applies
- Features: if `[features]` exists, also check `--no-default-features` and each feature alone
  when the change touches feature-gated code.
- MSRV: if `rust-version` is set and the change uses a newer std or language feature, run
  `cargo +<rust-version> check --all-targets`.
- `unsafe` code added or changed: `cargo +nightly miri test <filter>` for the affected modules.
  Install Miri only after asking. Miri can't run FFI, inline assembly or real I/O; say which
  tests had to be skipped.
- Dependencies added, removed or no longer needed: `cargo machete` or `cargo udeps`. If neither
  is installed, grep each dependency's crate name in `src/`, `tests/`, `benches/` and
  `examples/`, and say it was a manual check.
- Removed or renamed items: grep for the old names in code, docs, README and config; nothing
  may refer to them (no orphaned tests, docs, re-exports or features).
- Performance claims: measure before and after on the same machine (release build, several
  alternating rounds, median); never state a speed-up that wasn't measured.

Platforms (as CLAUDE.md lists them)
- The code must build and work on wasm32 in the browser (wasm32-unknown-unknown), Android,
  iOS, Linux, Windows and macOS. WASI targets are not supported.
- Check each of them compiles: `cargo clippy --target <target> -- -D warnings` for
  wasm32-unknown-unknown, aarch64-linux-android, aarch64-apple-ios, x86_64-unknown-linux-gnu,
  x86_64-pc-windows-msvc and aarch64-apple-darwin. Add `--all-targets` only if the
  dev-dependencies support that target (tests and benches pull them in). Install a missing
  target only after asking.
- wasm32-unknown-unknown has no threads, no blocking, no `std::fs`, no `std::process`, and
  `std::time::Instant` panics. Code compiled for it must not use them, unless they are behind a
  cfg or feature with a portable fallback.
- Dependencies, and the features enabled on them, must support all of these targets (e.g. tokio
  on wasm).
- `unsafe` or layout-dependent code: also run Miri for a 32-bit target
  (`--target i686-unknown-linux-gnu`), since wasm32 has a 32-bit `usize` and Miri can't run
  wasm32-unknown-unknown itself.
- Don't assume the size of `usize`, path separators or line endings.
- Say which platforms only compiled and which ran tests: tests on other operating systems
  need CI or a device, and tests in the browser need `wasm-bindgen-test` with
  `wasm-pack test --headless`.

Rules
- Run the checks on the final state: after the last edit, not before a later rustfmt or fix.
- A failing check is fixed or reported with its output, never hidden. Pre-existing failures are
  reported as such, with proof they also fail without the change.
- Don't weaken a check to make it pass (no new `#[allow]`, `#[ignore]` or deleted assertions)
  unless the user agrees; a justified `#[allow]` gets a comment saying why.

Report: one line per check with its result (passed / failed / skipped and why), plus test
counts, e.g. "cargo test: 90 unit + 4 doc tests passed; Miri: 56 sbo_vec tests passed; MSRV:
skipped, no new std APIs".
