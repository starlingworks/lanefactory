def main(lane):
    note = lane.design()
    repair, rejected = None, 0
    for _ in range(5):
        lane.change("implement", inputs=[note], repair=repair)
        if lane.head == lane.base:
            return lane.fail("the agent found nothing to change")
        if not lane.review_first:
            repair = lane.check("verify")                # the profile's tests
            if not repair.ok:
                continue
        repair = lane.review("review", inputs=[note])    # the profile's reviewers, side by side
        if not repair.ok:
            rejected += 1
            if rejected == 3:
                return lane.fail("three reviews rejected the change")
            continue
        if lane.review_first:                            # the profile has a quick_check
            repair = lane.check("verify")                # the tests, on the commit the review accepted
            if not repair.ok:
                continue
        return lane.finish()                             # the engine decides whether this is a pass
    lane.fail("five attempts without an accepted change")
