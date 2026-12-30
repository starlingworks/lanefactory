import json
from pathlib import Path
from lanefactory import Failed, accepted

RECIPE = Path(__file__).with_name("recipe.md")

def main(lane):
    found = lane.run("list-parts", ["scripts/list-call-sites", "--json"])
    parts = json.loads(found.output)                     # [{"id": "...", "paths": [...]}]
    done, skipped = [], []
    for part in parts:
        with lane.scope(part["id"]):
            start = lane.head
            try:
                migrate(lane, part)
                done.append(part["id"])
            except Failed as why:
                lane.reset(start)                        # drop the half-done part; its commits stay as refs
                skipped.append(f"{part['id']}: {why}")
        if len(skipped) > max(2, len(parts) // 5):
            return lane.fail(f"too many parts failed: {skipped}")
    if lane.head == lane.base:
        return lane.done(f"nothing to migrate; skipped: {skipped}")
    with lane.scope("whole"):                            # one review of everything, not one per part
        accepted(lane, change_first=False, inputs=[RECIPE, found])
    lane.finish(report={"done": done, "skipped": skipped})

def migrate(lane, part):
    repair = None
    for _ in range(2):
        lane.change(prompt="Migrate this part only:\n" + json.dumps(part), inputs=[RECIPE], repair=repair)
        repair = lane.run("quick", ["scripts/quick-check"])   # a quick look; the full tests run at the end
        if repair.ok:
            return
    raise Failed("the quick check still fails")
