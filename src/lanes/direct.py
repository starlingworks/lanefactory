def main(lane):                                          # no review: a small fix, the tests decide
    repair = None
    for _ in range(4):
        lane.change("implement", repair=repair)
        if lane.head == lane.base:
            return lane.fail("the agent found nothing to change")
        repair = lane.check("verify")
        if repair.ok:
            return lane.finish(review=False)             # recorded and shown as `review: none`
    lane.fail("four attempts without passing tests")
