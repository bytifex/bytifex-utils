---
name: code-documentation
description: Write or review code comments and doc comments, documenting only what is hard to read or not obvious. Use when asked to document, comment or explain code, or when writing code with a non-obvious reason or constraint.
---

Comment only what the code can't say. First try to make the code clearer (names, small
functions, constants, types).

Comment:
- why something is done this way, when it looks odd or a simpler way fails
- hidden constraints: invariants, units, ordering, when it panics or errors
- tricky code: bit tricks, algorithms (name or link them), regexes
- outside facts: dependency bugs, spec rules, business rules (link the source)

Describe only the item itself: what it does, and what it needs and guarantees. A comment
must stay true as long as the item itself doesn't change.

Don't:
- say who uses it or where ("views use it for their lock guards")
- make claims about the rest of the codebase ("the only `unsafe` code is here",
  "so that the common cases allocate nothing")
- restate the code or document obvious items (unless `missing_docs` requires one line)
- keep commented-out code, change history, or TODOs without a reason

When you change code, fix or delete comments that no longer match it.
