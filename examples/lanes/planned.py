"""An author splits the goal into parts; each part is made and accepted on its own, then the whole.

For: a goal that is too large for one session and whose parts can be made one after the other.
Not for: a goal that one session can do (use `task.py`), or the same change at many places (`migrate.py`).

Start (`most` is the largest number of parts, 1 to 10; 4 without it):
    lanefactory start-build --goal-file goal.md --lane examples/lanes/planned.py --arg most=4 --max-sessions 30

Needs: nothing but the `[[tests]]` of the profile. They run after each part, so they must be able to pass
while later parts are still missing.
Sessions: 1 for the plan, 2 for each part and 1 for the whole, so 10 for four parts; 1 or 2 more for each
repair.

What is checked: the parts are texts of an agent. An empty list, more than `most` parts, and an empty or
very long part end the build before any code changes. A text goes only into prompts and the report,
never into a label, a file path or a command: the labels are `part-1`, `part-2` and so on.
"""
from lanefactory import accepted

LONGEST = 1000  # characters of one part
PARTS = {
    "type": "object",
    "required": ["parts"],
    "properties": {"parts": {"type": "array", "items": {"type": "string"}}},
}


def main(lane):
    most = lane.args.get("most", "4")
    if most not in [str(n) for n in range(1, 11)]:
        lane.fail("most must be a whole number from 1 to 10")
    plan = lane.author("plan", schema=PARTS,
                       prompt=f"Split the goal into at most {most} parts that are made one after the other. Each part "
                              "changes something and leaves the tests passing. Describe each in a few sentences, "
                              f"in at most {LONGEST} characters.")
    parts = plan.data["parts"]
    if not 1 <= len(parts) <= int(most):
        lane.fail(f"the plan has {len(parts)} parts, not 1 to {most}")
    if any(not part.strip() or len(part) > LONGEST for part in parts):
        lane.fail(f"a part of the plan is empty or has more than {LONGEST} characters")

    for n, part in enumerate(parts, start=1):
        with lane.scope(f"part-{n}"):
            accepted(lane, prompt=f"Do only this part of the goal: {part}", inputs=[plan])
    accepted(lane, change_first=False)  # no prompt: judges the whole goal, with repairs
    lane.finish(report={"parts": [part[:200] for part in parts]})  # a report has a size limit
