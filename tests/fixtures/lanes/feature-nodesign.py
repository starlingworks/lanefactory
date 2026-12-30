def main(lane):
    repair, rejected = None, 0
    for _ in range(5):
        lane.change("implement", repair=repair)
        if lane.head == lane.base:
            return lane.fail("the agent found nothing to change")
        repair = lane.check("verify")
        if not repair.ok:
            continue
        repair = lane.review("review")
        if repair.ok:
            return lane.finish()
        rejected += 1
        if rejected == 3:
            return lane.fail("three reviews rejected the change")
    lane.fail("five attempts without an accepted change")
