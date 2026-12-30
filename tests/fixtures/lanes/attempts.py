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
                heads[name] = lane.head
            except Failed:                    # this attempt gave up; the other may not
                pass
    if not heads:
        lane.fail("no attempt made a change")
    choice = {"type": "object", "required": ["best"], "properties": {"best": {"enum": list(heads)}}}
    pick = lane.author("judge", schema=choice, inputs=seen,
                       prompt=f"Compare these commits with git, each with {lane.base}, and name the better one: "
                              + ", ".join(f"{name} is {head}" for name, head in heads.items()))
    lane.reset(heads[pick.data["best"]])      # back to the winner; the other one stays under a ref
    accepted(lane, change_first=False)        # review it, with repairs
    lane.finish(report=pick.data)
