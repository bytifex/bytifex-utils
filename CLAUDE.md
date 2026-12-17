## Change size

- Make the smallest change that fully solves the task. Don't fix, rename, reformat or refactor code
  the task doesn't need; list anything you noticed under "Follow-ups" in your report instead.
- A task is too big for one step if it touches more than ~5 files or ~300 lines. Then propose
  numbered phases first, each with its goal and the files it touches, and wait for approval.

How to cut phases
- A phase is one complete change to one unit (module, type, feature, public API), plus everything
  that exists only for that unit: its dependencies, feature flags, tests, docs, re-exports, config
  and CI entries. Never split those into separate phases.
  Example: removing a module that is the only user of a dependency removes the module, the
  dependency, its tests and its re-exports in one phase.
- Units that must change together to stay consistent belong in the same phase (e.g. a trait and
  its only implementation).
- Cohesion beats size: a phase may exceed the thresholds if splitting it would leave a unit
  half-changed. Say so in the plan.
- Don't mix refactoring, behaviour changes and mechanical changes (renames, moves, formatting,
  unrelated dependency bumps) in one phase, unless the mechanical part only exists because of
  this unit's change.
- Order phases so the code works after each one: add new → migrate callers → remove old.

After each phase
- It builds and passes the verify checks (rust-verify) on its own.
- No orphans: no unused dependencies, dead code, stale re-exports, unused features or tests for
  removed code. `cargo machete` or `cargo udeps` can confirm no dependency is left unused.
- Stop and report before starting the next phase.

## Renames

- When renaming a concept, rename all related identifiers, types, fields, functions, variables,
  files and docs consistently. Follow the consistent-rename skill.

## Platform support

The code must build and work on wasm32 in the browser, Android, iOS, Linux, Windows and macOS.
- No API that is missing or panics on wasm32-unknown-unknown (threads, blocking, std::fs,
  std::time::Instant, std::process) unless it is behind a cfg or feature with a portable fallback.
- New dependencies must support all of these targets; check their features (e.g. tokio on wasm).
