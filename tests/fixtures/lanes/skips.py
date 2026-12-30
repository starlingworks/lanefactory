def main(lane):
    """A lane that leaves out a part of what a pass needs: `skip` names it."""
    skip = lane.args["skip"]
    lane.change("implement")
    if skip == "review":                      # tested, never reviewed
        lane.check("verify")
    elif skip == "review-of-final":           # reviewed and tested, then changed once more
        lane.review("review")
        lane.check("verify")
        lane.change("implement")
        lane.check("verify")
    elif skip == "tests":                     # reviewed, never tested
        lane.review("review")
    elif skip == "tests-of-final":            # the tests passed on an earlier commit only
        lane.check("verify")
        lane.change("implement")
        lane.review("review")
    lane.finish()
