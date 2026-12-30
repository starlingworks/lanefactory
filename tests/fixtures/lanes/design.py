def main(lane):                                          # a design, one change after it, the tests
    note = lane.design()
    lane.change(inputs=[note])
    if lane.check().ok:
        return lane.finish(review=False)
    lane.fail("the change does not pass the tests")
