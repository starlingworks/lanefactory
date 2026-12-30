"""An author splits the goal; each part is made and accepted on its own, then the whole."""
from lanefactory import accepted

PARTS = {
    "type": "object",
    "required": ["parts"],
    "properties": {"parts": {"type": "array", "items": {"type": "string"}}},
}


def main(lane):
    plan = lane.author("plan", prompt="Split the goal into parts that stand alone.", schema=PARTS)
    for n, part in enumerate(plan.data["parts"], start=1):
        with lane.scope(f"part-{n}"):
            accepted(lane, prompt=f"Do only this part: {part}", inputs=[plan])
    lane.review("whole")
    lane.finish(report={"parts": len(plan.data["parts"])})
