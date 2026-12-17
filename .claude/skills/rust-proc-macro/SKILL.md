---
name: rust-proc-macro
description: Use when writing or changing a procedural macro (derive, attribute or function-like), editing a crate with `proc-macro = true`, touching syn/quote/proc-macro2 code, debugging a macro's expansion or error messages, or deciding whether a macro is needed at all.
---
Goal: macros that give precise compile errors, expand to hygienic code, and are tested like normal code.

Structure
- Macro crate (`<name>-macros`, proc-macro = true) is separate from the runtime crate; users depend only on the runtime crate, which re-exports the macro.
- `#[proc_macro*]` fns are thin wrappers: convert to proc_macro2 and call a `fn expand(input: proc_macro2::TokenStream) -> syn::Result<TokenStream>`. All logic lives there so it can be unit-tested.
- Parse into typed structs (syn::parse / DeriveInput / custom `Parse` impls), never by string matching on tokens.

Errors
- Never panic or unwrap on user input. Return syn::Error with the span of the offending tokens (`Error::new_spanned`) and convert with `to_compile_error()`.
- Collect multiple errors with `Error::combine` instead of stopping at the first one.

Generated code
- Absolute paths only: `::core::`, `::std::`, and runtime items via `::<runtime_crate>::…` (or a `#[doc(hidden)] pub mod __private` re-export); support renamed deps only if asked.
- Handle generics with `split_for_impl()`; add needed bounds to the where clause, not by hand-building `<T>`.
- Output must pass clippy in user crates: add `#[automatically_derived]` on impls; allow lints narrowly on generated items, never crate-wide.
- No I/O, env reads or nondeterminism at expansion time unless that's the macro's stated purpose.

When not to
- If macro_rules! can do it, use macro_rules!. If a trait + generic fn or a builder can do it, don't write a macro.
- Keep syn features minimal (`default-features = false` + what's used); don't enable "full" or "extra-traits" by default.

Check
- Unit tests on `expand()` with quote!-built inputs; trybuild for compile-pass and compile-fail cases (commit the .stderr files); look at the expansion with `cargo expand` on a sample.
Report: the macro's input grammar, the errors it emits, and the test cases added (pass and fail).