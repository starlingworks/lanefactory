"""Two parts of one goal, each made and accepted on its own, then a last look at the whole."""
from pathlib import Path

from lanefactory import accepted
from parts_list import PARTS


def main(lane):
    for name, files in PARTS:
        with lane.scope(name):
            accepted(lane, prompt=f"Work on {files} only.", inputs=[Path("style.md")], tries=3)
    lane.review("whole")
    lane.finish(report={"parts": [name for name, _ in PARTS]})
