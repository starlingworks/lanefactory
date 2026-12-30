# Example lanes

Five lanes to use as they are or to copy and change. A lane is a Python file that says what a build does next; no Rust is needed.
How lanes work, and all calls they have: ["Write your own lane"](../../docs/using.md#write-your-own-lane) in the guide.

| Lane | What it is for | Arguments | Needs in your repository | Sessions without repairs |
|:-|:-|:-|:-|:-|
| [`task.py`](task.py) | work that is already specified: change, tests, review, no design step | none | nothing | 2 |
| [`upgrade.py`](upgrade.py) | update one dependency; an agent repairs what broke | `package=NAME` | [`scripts/update-dependency`](scripts/update-dependency) | 1, or none when there is nothing to update |
| [`planned.py`](planned.py) | a large goal: an author splits it into parts, each is made and accepted on its own, then the whole is reviewed | `most=N`, the largest number of parts (1 to 10, default 4) | nothing | 2 for each part, and 2 |
| [`migrate.py`](migrate.py) | the same change at many places, which a command lists; a place that fails is undone, skipped and reported | none | [`recipe.md`](recipe.md) beside the lane, [`scripts/list-places`](scripts/list-places), [`scripts/quick-check`](scripts/quick-check) | 1 for each place, and 1 |
| [`attempts.py`](attempts.py) | two ways to solve the goal from the same commit, and a choice between them | none | nothing | 4 |

Every lane needs a repository with a profile and `[[tests]]` ([guide, section 1](../../docs/using.md#1-once-per-repository)). A build has 12 sessions unless
the profile or `--max-sessions N` says otherwise; the start of each file has a command that fits. Every loop has a limit.

## Use one

Without copying the lane, from inside your repository:

    lanefactory start-build --goal-file goal.md --lane path/to/examples/lanes/task.py

Or copy it, with the files it needs, and commit them. With `EXAMPLES` as the path of this folder:

    mkdir -p .lanefactory/lanes scripts
    cp "$EXAMPLES/migrate.py" "$EXAMPLES/recipe.md" .lanefactory/lanes/
    cp "$EXAMPLES/scripts/list-places" "$EXAMPLES/scripts/quick-check" scripts/
    git add .lanefactory/lanes scripts && git commit -m "Add the lane migrate"
    lanefactory start-build "Replace old_send by send" --lane migrate --max-sessions 70

The scripts always belong in `scripts/` of your repository, committed and executable, also when the lane is not copied. They are
small examples: write your own commands into them.

## Check one

    lanefactory check-lane .lanefactory/lanes/migrate.py
    lanefactory check-lane path/to/examples/lanes/upgrade.py --arg package=serde

This runs the lane without agents, tests or git and prints its calls. A made-up command prints nothing, so for `migrate.py`
the check ends with `nothing to migrate`.

## Adapt one

- Change the texts in `prompt=`, the limits at the top of the file, or `recipe.md`; then run `check-lane` again.
- `accepted(lane, tries=3, rounds=2)` allows fewer changes and rejecting reviews than the usual 5 and 3.
- `lane.finish(merge=False)` leaves the merge to you.
- Between two calls a lane must do the same in every run: no clock, no random numbers, no reading of the worktree. Whatever does
  work goes through `lane`.

## What is checked of outside texts

In `planned.py` the parts come from an agent, in `migrate.py` the places from a command. Both lanes refuse a list that is too long
and texts that are too long; `migrate.py` also refuses characters that cannot be printed and a space at either end of a line,
and `planned.py` an empty list or part.
The texts go only into prompts and the report. They never become a label, a file path or an argument of a command: the labels are
`part-1`, `part-2` and so on, and the commands of `migrate.py` run without arguments. Keep it so when you adapt them.
