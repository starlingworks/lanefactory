from lanefactory import accepted

def main(lane):
    package = lane.args["package"]
    update = lane.run("update", ["cargo", "update", "-p", package], commit=f"Update {package}")
    if not update.ok:
        return lane.fail(f"cargo update failed: {update.errors}")
    if not update.files:
        return lane.done(f"{package} is already up to date")
    accepted(lane, change_first=False, inputs=[update],
             prompt=f"{package} was updated. Make the code pass again. Do not pin it back.")
    lane.finish()
