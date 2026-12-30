def main(lane):                                          # the shortest lane: change and test
    repair = None
    for _ in range(3):
        lane.change("implement", repair=repair)
        if lane.head == lane.base:
            return lane.fail("the agent found nothing to change")
        repair = lane.check("verify")
        if repair.ok:
            return lane.finish(review=False)             # recorded and shown as `review: none`
    lane.fail("three attempts without passing tests")
