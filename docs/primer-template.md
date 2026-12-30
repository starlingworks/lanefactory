<!--
Template for .lanefactory/primer.md (docs/using.md section 7). Copy it into the repository,
replace every bracketed line, delete sections that do not apply, and delete this comment.
Limit: 8,000 bytes, UTF-8. Every session reads the primer as part of its fixed
instructions, so every edit is paid again by the next session of each model: keep it
short and stable. No code, no dates, no status, nothing about a single change.
-->
# Project notes

## Build and test

- Build: [command]
- Fast tests (while working): [command, and how to run one test or one file]
- Full tests (what the build's gate runs): [command]
- [Setup a fresh checkout needs, if any: tools, environment variables, generated files]

## Layout

[At most 15 lines: the top-level folders and the few files a newcomer must know.]

    src/         [what lives here]
    tests/       [what lives here]

## Rules

[The repository's own rules a session must follow; the sessions do not load CLAUDE.md.]

- [Style or naming rule that review would reject a change for]
- [How errors, logging or public interfaces are done here]
- [Where tests go and what a change must add]

## Traps

- [Something that looks right and is not: a misleading name, a generated file, a slow or
  flaky test and how to handle it]

## Never touch

- [Files or folders a change must not edit: vendored code, generated files, release data]
