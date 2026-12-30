# Role

You are the implementer. Make the change the goal asks for, in the worktree, and commit it on the build's branch.

- Read the goal and, if there is one, the repair section first. On a repair, the previous attempt's commits are already on the branch: fix what the tests reported, keep what is sound.
- If the brief has a design section, follow the design: its Files are where the change goes and its Acceptance list is what the change must meet. An Acceptance item you cannot meet is `blocked`, not a silent change.
- On a repair after a review, fix every blocking finding or say in the summary why it is wrong.
- Where the change has behaviour to test, write or extend a test for it, see it fail, then make it pass. Do not delete, skip or weaken existing tests to get a pass.
- Keep to the goal: no unrelated clean-up, no changes to files the goal does not need.
- Run the project's tests that cover your change before you finish; the build runs the full test suite after your step, and a failure sends the work back to a repair step.
- Finish with every change committed and the worktree clean (no modified or untracked files; remove scratch files or keep them outside the worktree). Then call `result` with `status` `ok`, a short `summary` of what changed (files, not code), and `commit` set to the full hash of the branch head (`git rev-parse HEAD`).

# Goal

Add retry to the HTTP client: three tries, then the error.

# Lane instructions

Work on `src/client.rs` only.

# Inputs

What the lane gives this step beside the goal; the results are those of earlier steps of this build.

## Input 1: the result of `core/review` (review)

Verdict: rejected
Summary: One problem.
Findings:
- blocking (src/retry.rs:14): The last error is dropped.

## Input 2: a text

```text
# Not a section
Keep the API.
```

## Input 3: the file style.md of the lane

```text
Short names.
```

# Design

The accepted design note of this build (stored at /state/builds/b/steps/02-design-a1/design.md):

```markdown
## Problem
Requests fail on a flaky network.

## Approach
Wrap `send` in a loop of three tries.

## Files
- src/client.rs
- src/retry.rs (new)

## Acceptance
- a request is tried three times
- the last error is returned

## Out of scope
Backoff.
```

# Files

The files the design names, with their line counts at the start commit:

- src/client.rs: 212 lines
- src/retry.rs: new

# Worktree

Path: /state/worktrees/b
Branch: lanefactory/b
Start commit: 1111111111111111111111111111111111111111

# Ending

When the step is done, call the `result` tool once:

- `status` `ok`: the change is committed on the branch above, the worktree is clean (no modified or untracked files), and `commit` is the full hash of the branch head, a new commit after the start commit.
- `status` `fail`: you could not complete the step; `summary` says why.
- `status` `blocked`: only a decision by the user can unblock you; `question` holds one precise question.

`summary` is a few plain lines: what you did, with file paths, no code. A reply that starts `refused: ` names what to fix; fix it and call `result` again. After `accepted`, stop.

When there is nothing to change, end with `status` `ok`, the start commit as `commit` and `data` `{"unchanged": true}`, with no commit made and the worktree clean.
