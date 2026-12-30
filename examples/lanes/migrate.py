"""The same change at many places: a command lists them, each is done and accepted on its own.

For: replacing an old call, a pattern or a file format at up to 30 places that do not depend on each other.
Not for: a change that a search and replace can do, or one that works only when all places change at once.

Start:
    lanefactory start-build "Replace old_send by send" --lane examples/lanes/migrate.py --max-sessions 70

Needs, with an example of each beside this file:
- `recipe.md` beside the lane: how one place is changed. Every session gets it.
- `scripts/list-places`, committed and executable: prints one place on each line, and nothing when all are done.
- `scripts/quick-check`, committed and executable: a fast check that exits 0 when the code is sound. It must
  pass before the start and while other places are still to do, and leave tracked files alone.
Sessions: 1 or 2 for each place and 1 for the review of the whole, so 11 to 21 for ten places; 1 or 2 more
for each repair at the end.

A place that fails twice is undone, skipped and named in the report; its commits stay under a ref. The build
ends `fail` when more places are skipped than the larger of 2 and a fifth of the list, rounded down.

What is checked: the lines of `list-places` are the output of a command. More than 30 of them, or one that is
over 200 bytes, starts or ends with a space or holds a character that cannot be printed (a tab, too), end the
build before any session. Blank lines are dropped; every other line is used exactly as it was printed. A line
goes only into prompts and the report, never into a label, a file path or a command: the labels are `part-1`,
`part-2` and so on, and both commands run without arguments.
"""
from pathlib import Path

from lanefactory import Failed, accepted

RECIPE = Path(__file__).with_name("recipe.md")
MOST = 30      # places in one build
LONGEST = 200  # bytes of one line
TRIES = 2      # changes for one place


def main(lane):
    found = lane.run("list", ["scripts/list-places"])
    if not found.ok:
        lane.fail(f"scripts/list-places failed: {found.errors}")
    places = [line for line in found.output.split("\n") if line.strip()]
    if not places:
        lane.done("nothing to migrate")
    if len(places) > MOST:
        lane.fail(f"{len(places)} places are more than {MOST}: have scripts/list-places print fewer")
    if any(len(place.encode()) > LONGEST or not place.isprintable() for place in places):
        lane.fail(f"scripts/list-places printed a line over {LONGEST} bytes or with a character that cannot be printed")
    if any(place != place.strip() for place in places):  # nobody would see it in a prompt
        lane.fail("scripts/list-places printed a line that starts or ends with a space")

    done, skipped = [], []
    for n, place in enumerate(places, start=1):
        with lane.scope(f"part-{n}"):
            start = lane.head
            try:
                migrate(lane, place)
                done.append(place)
            except Failed as why:
                lane.reset(start)  # drop the half-done place; its commits stay under a ref
                skipped.append(f"{place}: {str(why)[:100]}")  # a report has a size limit
        if len(skipped) > max(2, len(places) // 5):
            lane.fail(f"too many places failed: {skipped}")
    if lane.head == lane.base:
        if skipped:
            lane.fail(f"no place was changed; skipped: {skipped}")
        lane.done("no place needed a change")

    left = None
    if skipped:
        left = ("Judge the whole goal, but for these places. They were tried, given up and are reported to the user: "
                f"leave them as they are; that they are not migrated is no finding. {skipped}")
    with lane.scope("whole"):  # the full tests and one review of everything, not one for each place
        accepted(lane, change_first=False, prompt=left, inputs=[RECIPE, found])
    lane.finish(report={"done": done, "skipped": skipped})


def migrate(lane, place):
    repair = None
    for _ in range(TRIES):
        lane.change(prompt=f"Follow the recipe at this one place, and leave all others alone: {place}",
                    inputs=[RECIPE], repair=repair)
        repair = lane.run("quick", ["scripts/quick-check"])
        if repair.ok:
            return
    raise Failed("the quick check still fails")
