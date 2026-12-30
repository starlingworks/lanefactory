"""Change, tests and review, without a design step.

For: work that is already specified, where the goal file says what to do and how to see that it is done.
Not for: a goal that leaves the design open (use the built-in lane `feature`), or a tiny fix that the
tests alone can judge (use `direct`).

Start:
    lanefactory start-build --goal-file goal.md --lane examples/lanes/task.py

Needs: nothing but the `[[tests]]` of the profile.
Sessions: 2 (a change and a review), and 1 or 2 more for each repair. At most 5 changes and 3 rejecting
reviews, then the build ends `fail`.
"""
from lanefactory import accepted


def main(lane):
    accepted(lane)
    lane.finish()
