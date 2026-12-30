"""Two ways to solve the goal from the same commit, and a session that picks the better one.

For: a goal where it is not clear beforehand which way is better, and seeing both is worth the price.
Not for: a goal with one obvious solution: this lane pays for two and throws one away.

Start:
    lanefactory start-build --goal-file goal.md --lane examples/lanes/attempts.py

Needs: nothing but the `[[tests]]` of the profile. Change the texts in WAYS to the two ways you want compared.
Sessions: 4 (two changes, the choice, the review), and 1 or 2 more for each repair of the winner, of which
there are at most 5. The attempt that lost stays under a ref that `show-build` names.
"""
from lanefactory import Failed, accepted

WAYS = {
    "small": "Make the smallest change that reaches the goal.",
    "clean": "Restructure first, then make the change.",
}


def main(lane):
    heads, seen = {}, []
    for name, way in WAYS.items():
        lane.reset(lane.base)                 # every attempt starts at the same commit
        with lane.scope(name):                # its own labels
            try:
                seen += [lane.change(prompt=way), lane.check()]
            except Failed:                    # this attempt gave up; the other may not
                continue
        if lane.head != lane.base:            # an attempt that changed nothing is none
            heads[name] = lane.head
    if not heads:
        lane.fail("no attempt made a change")
    choice = {"type": "object", "required": ["best"], "properties": {"best": {"enum": list(heads)}}}
    pick = lane.author("judge", schema=choice, inputs=seen,
                       prompt=f"Compare these commits with git, each with {lane.base}, and name the better one: "
                              + ", ".join(f"{name} is {head}" for name, head in heads.items()))
    lane.reset(heads[pick.data["best"]])      # back to the winner; the other one stays under a ref
    accepted(lane, change_first=False)        # review it, with repairs
    lane.finish(report={"best": pick.data["best"]})
