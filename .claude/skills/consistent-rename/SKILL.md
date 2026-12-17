---
name: consistent-rename
description: Rename a concept consistently across a codebase - every related identifier, type, field, function, variable, file, module, test, doc and message - while leaving external contracts alone. Use whenever something is renamed, e.g. "rename X to Y", "call it Y instead", "change the name of", or when a refactor changes what a concept is called.
---

# Consistent rename

Goal: after the rename, the old name for this concept is gone from the code, and nothing
outside the code (stored data, wire formats, public APIs, other systems) breaks.

## 1. Find every form of the name
Rename the concept, not just one string. Cover every form it takes:
- Cases: `user`, `User`, `USER`, `user_id`, `userId`, `UserId`, `user-id`, `USER_ID`.
- Plurals and compounds: `users`, `UserList`, `get_user`, `user_repo`, `is_user_active`.
- Files and folders, modules and imports, tests and fixtures, docs, comments, log and
  error messages, CLI flags, UI text.

Search with a case-insensitive grep for the root word, then sort each hit into
**this concept** or **an unrelated use** (e.g. `username` in a third-party struct, or the
same word with a different meaning). Rename only the first group.

## 2. Rename with tools, then sweep
- Use the language server's rename (rust-analyzer, tsserver, pyright...) for symbols, so
  references and imports update correctly.
- Move files with `git mv` so history follows. Update module declarations and imports.
- Then fix what the language server misses: strings, docs, comments, config, build files.

## 3. Don't change external contracts without asking
Stop and ask before renaming any of these. Offer a compatible option instead:
- **Serialized names**: JSON/YAML keys, DB columns and tables, message fields. Keep the
  old name on the wire (`#[serde(rename = "old")]`, `@JsonProperty`, column mappings), or
  write a migration if the user wants the stored name changed too.
- **Public API of a published library**: breaking. Offer a deprecated alias for the old name.
- Environment variables, URLs and routes, CLI flags users script against, feature flags,
  and names used by other repos or services.
- Existing migrations: never edit them. Add a new one.

## 4. Check
- Build and tests pass.
- Grep again for the old name in all its forms. Each remaining hit must be deliberate:
  a compatibility mapping, a deprecated alias, a changelog entry, or an unrelated use.

## 5. Report
List what was renamed (symbols, files), what was deliberately left alone and why, and any
external contract that still uses the old name.
