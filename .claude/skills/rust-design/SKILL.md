---
name: rust-design
description: Use when creating or restructuring Rust modules, types, traits or functions; adding pub items or lib.rs re-exports; choosing function parameter types; adding a dependency between modules; or reviewing a change for coupling, responsibilities or API surface.
---
Goal: every unit has one clear responsibility, a narrow boundary, and can be reused or replaced without knowing its callers.

Responsibilities and boundaries
- One responsibility per module/type/function; if its doc line needs "and", split it.
- Dependencies point one way; no module cycles. Core logic does no I/O, logging or global state: pass inputs in, return results (I/O stays at the edges).
- Library code doesn't print, exit or panic on bad input; it returns errors.

Narrow interfaces (interface segregation)
- Accept the least capability needed: &[T] not &Vec<T>, &str not &String, impl Read/Write not File, AsRef<Path>, impl IntoIterator.
- Traits stay small and focused; split a trait when some implementors or callers need only part of it.
- Put trait bounds on functions/impls, not on struct definitions.

Hiding (replaceability)
- Default private; pub(crate) before pub. Give a reason for every new pub item in the report.
- Invariants: private fields + constructor returning Result/Option. Use newtypes for IDs, units and validated values.
- Expose the API via lib.rs re-exports; #[non_exhaustive] on public types likely to grow.

When not to
- No trait or generic until there's a second implementation or a real test seam (I/O, time, storage).
- Don't extract "for reuse" on the first use; extract when a second caller appears.
- Plain data without invariants (config, serde DTOs) may have pub fields; no getter/setter boilerplate.
- Never narrow or split an existing pub item without asking: it's breaking (see rust-release).

Check: skim `cargo doc --no-deps` for the public surface; look for `use` cycles between modules.
Report: new or widened pub items and new traits, each with a one-line reason; responsibilities you split or merged.