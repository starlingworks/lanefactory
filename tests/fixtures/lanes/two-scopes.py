def main(lane):
    for part in ("app", "lib.core"):
        with lane.scope(part):
            lane.change("fix")
            tests = lane.check()
            while not tests.ok:
                lane.change("fix", repair=tests)
                tests = lane.check()
    lane.check("whole")
    if lane.review().ok:
        lane.finish()
    lane.fail("the review rejected the change")
