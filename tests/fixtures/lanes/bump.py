"""An upgrade that needs a session only when the tests reject it."""


def main(lane):
    update = lane.run("update", ["sh", "-c", "echo 2 >> version.txt; echo updated"], commit="Update the version")
    if not update.files:
        lane.done("already up to date")
    tests = lane.check()
    while not tests.ok:
        lane.change("adapt", prompt="The version was updated. Make the tests pass again.", inputs=[update], repair=tests)
        tests = lane.check()
    lane.finish(review=False, report={"commit": update.commit, "output": update.output})
