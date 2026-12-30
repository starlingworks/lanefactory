"""Update one dependency; an agent repairs what broke.

For: a routine update. A command does it, the tests and a review judge it, and an agent works only when
one of them rejects it.
Not for: a move to another library, or many packages at once: start one build for each package.

Start:
    lanefactory start-build "Update serde" --lane examples/lanes/upgrade.py --arg package=serde

Needs: `scripts/update-dependency PACKAGE`, committed and executable. It updates the package and exits 0,
also when there is nothing to update; what it changed becomes a commit. An example for cargo is
in `scripts/` beside this file.
Sessions: none when there is nothing to update; 1 (the review) when the tests pass; 1 or 2 more for each
repair, of which there are at most 5.
"""
from lanefactory import accepted


def main(lane):
    package = lane.args.get("package")
    if not package:
        lane.fail("name the package: lanefactory start-build ... --arg package=NAME")
    update = lane.run("update", ["scripts/update-dependency", package], commit=f"Update {package}")
    if not update.ok:
        lane.fail(f"scripts/update-dependency failed: {update.errors}")
    if not update.files:
        lane.done(f"{package} is already up to date")
    accepted(lane, change_first=False, inputs=[update],
             prompt=f"{package} was updated. Make the code work with the new version. Do not pin the old one.")
    lane.finish()
