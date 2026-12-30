//! A command that appends a line, its driver ended as if it was killed at each point between the end
//! of the command and its record. Resumed, the build has the files, the returned output and the one
//! commit of a build that ran through; once there is a receipt the command does not run again.

mod common;

use common::world::*;
use common::{commit_file, git};
use lanefactory::cli::ResumeArgs;
use lanefactory::command::Point as At;
use lanefactory::driver::Point;
use serde_json::Value;

const POINTS: [At; 4] = [At::Ran, At::Committed, At::Receipt, At::Moved];

fn world(tag: &str) -> World {
    let w = World::new(tag, "[[tests]]\nrun = [\"grep\", \"-q\", \"line\", \"ledger.txt\"]\n");
    commit_file(&w.repo(), "ledger.txt", "first line\n");
    commit_file(&w.repo(), "old.txt", "old\n");
    w
}

/// Appends a line, adds and removes a file, writes an ignored one, notes that it ran, and ends
/// with `exit`.
fn lane(w: &World, exit: u32) -> String {
    let script = format!(
        "echo one more >> ledger.txt; mkdir -p new; echo n > new/n.txt; rm old.txt; echo ran >> {}; wc -l < ledger.txt; echo said >&2; exit {exit}",
        w.path("ran").display()
    );
    let end = if exit == 0 { "lane.finish(review=False, report=seen)" } else { "lane.fail(repr(seen))" };
    w.lane(
        "lane.py",
        &format!(
            "def main(lane):\n    r = lane.run('add', ['sh', '-c', {script:?}], commit='Add a line')\n    \
             seen = [r.output, r.errors, r.exit, r.ok, r.files]\n    {end}\n"
        ),
    )
}

/// What a build came to: its files, the number of the commits, the report or reason, how often the
/// command ran.
fn end(w: &World, id: &str) -> (String, String, Value, usize) {
    let branch = format!("lanefactory/{id}");
    let log = w.log(id);
    let set = log.iter().rev().find(|e| e["kind"] == "step.opened").unwrap()["data"]["ending"].clone();
    let wt = w.root().join("worktrees").join(id);
    assert_eq!(git(&wt, &["status", "--porcelain"]), "");
    assert_eq!(git(&wt, &["rev-parse", "HEAD"]), git(&w.repo(), &["rev-parse", &branch]));
    // The profile has the path of the world.
    let files = git(&w.repo(), &["ls-tree", "-r", &branch]);
    (
        files.lines().filter(|l| !l.ends_with("profile.toml")).collect::<Vec<_>>().join("\n"),
        git(&w.repo(), &["rev-list", "--count", &format!("main..{branch}")]),
        serde_json::json!([set["report"], set["origin"]["reason"]]),
        std::fs::read_to_string(w.path("ran")).unwrap().lines().count(),
    )
}

#[test]
fn a_crash_never_doubles_a_change() {
    for exit in [0, 3] {
        let w = world("run-crash-none");
        let code = i32::from(exit != 0);
        assert_eq!(w.start_here(&lane(&w, exit), None, |_| {}).0, code);
        let whole = end(&w, &w.only_build());
        assert_eq!((whole.1.as_str(), whole.3), (if exit == 0 { "1" } else { "0" }, 1));
        if exit == 0 {
            assert_eq!(whole.2[0], serde_json::json!(["2\n", "said\n", 0, true, ["ledger.txt", "new/n.txt", "old.txt"]]));
            let ledger = git(&w.repo(), &["show", &format!("lanefactory/{}:ledger.txt", w.only_build())]);
            assert_eq!(ledger, "first line\none more");
        }
        in_parallel(&POINTS, |&point| {
            if (exit, point) == (3, At::Committed) {
                return; // nothing is committed
            }
            let w = world("run-crash-at");
            let dies = |p: Point| p == Point::Run(point);
            assert_eq!(w.start_here(&lane(&w, exit), Some(&dies), |_| {}), (1, format!("{}\n", w.only_build())), "{point:?}: it died");
            let id = w.only_build();
            // Also when the driver that goes on dies at the same point: it is not reached again
            // once there is a receipt.
            let (again, _) = w.resume_here(&id, Some(&dies), |_| {});
            let stored = matches!(point, At::Receipt | At::Moved);
            if !stored {
                assert_eq!(again, 1);
                assert_eq!(w.resume_here(&id, None, |_| {}).0, code, "{point:?}");
            }
            let got = end(&w, &id);
            assert_eq!((&got.0, &got.1, &got.2), (&whole.0, &whole.1, &whole.2), "exit {exit}, {point:?}");
            assert_eq!(got.3, if stored { 1 } else { 3 }, "exit {exit}, {point:?}");
        });
    }
}

/// A receipt, or an output, that is not as it was written completes nothing.
#[test]
fn a_changed_receipt_stops_the_build_until_the_call_is_asked_for_again() {
    in_parallel(&["receipt.json", "stdout.txt"], |name| {
        let w = world("run-crash-changed");
        w.start_here(&lane(&w, 0), Some(&|p| p == Point::Run(At::Receipt)), |_| {});
        let id = w.only_build();
        let run = std::fs::read_dir(w.build(&id).join("runs")).unwrap().next().unwrap().unwrap().path();
        let file = run.join(name);
        let text = std::fs::read_to_string(&file).unwrap();
        std::fs::write(
            &file,
            if *name == "stdout.txt" {
                "3\n".into()
            } else {
                text.replace("Add", "add").replace("\"exit\": 0", "\"exit\": 1").replace("\"call\": \"add\"", "\"call\": \"x\"")
            },
        )
        .unwrap();
        for _ in 0..2 {
            assert_eq!(w.resume_here(&id, None, |_| {}).0, 1);
            let log = w.log(&id);
            let stop = &log.iter().rev().find(|e| e["kind"] == "script.stopped").unwrap()["data"];
            assert_eq!((stop["reason"].as_str(), stop["call"].as_str()), (Some("changed-file"), Some("add")), "{name}: {stop}");
        }
        let args = ResumeArgs { build: Some(id.clone()), from: Some("add".into()), json: true, ..Default::default() };
        assert_eq!(w.resume_with(args, None, |_| {}).0, 0, "{name}");
        assert_eq!((end(&w, &id).1.as_str(), end(&w, &id).3), ("1", 2));
    });
}
