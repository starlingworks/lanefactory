//! A review step with several reviewers (`[[reviewers]]`): one session per reviewer at the
//! same time, each on its own thread around the blocking [`session::run_one`], and the join
//! of what they left into the step's one ending. The driver closes the step; the reviews
//! themselves are `review.recorded` events the MCP server of each session appended.

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::Duration;

use serde_json::json;

use crate::driver::{Retried, retry_spawns};
use crate::event::{Artifact, Finding, InterruptReason, ResultBy, ResultDetail, ResultFile, ReviewDetail, ReviewRecorded, StepRef, StepResult, Verdict};
use crate::fold::OpenStep;
use crate::gate::POLL;
use crate::launch::SessionSpec;
use crate::layout::RESULT;
use crate::runtime::UsageLimit;
use crate::session::{self, BuildCtx, Ended, SessionError, SessionOptions};
use crate::work::BlockType;

/// What one reviewer's session is started from.
pub struct ReviewerSession {
    pub name: String,
    pub spec: SessionSpec,
    pub opts: SessionOptions,
}

/// How one reviewer's session is over.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Over {
    Ended {
        ended: Ended,
        exit: Option<i32>,
        signal: Option<i32>,
    },
    /// No try to spawn it succeeded.
    NotStarted,
}

/// Runs every session at once, each with the spawn retries after `waits`, and returns when
/// all are over: how, and the usage limit its stream shows ([`session::SessionEnd::usage_limit`]),
/// in the order given. The thread that spawns a session waits for it, so
/// it lives until the session has ended (the child is terminated when that thread dies).
/// `stop`, or an error other than a spawn error in one thread, stops every session; such an
/// error is returned.
pub fn run(
    ctx: BuildCtx<'_>,
    step: &StepRef,
    sessions: &[ReviewerSession],
    waits: &[Duration],
    env: &(dyn Fn(&str) -> Option<OsString> + Sync),
    stop: &AtomicBool,
) -> Result<Vec<(Over, Option<UsageLimit>)>, SessionError> {
    let halt = AtomicBool::new(false);
    let one = |s: &ReviewerSession| -> Result<(Over, Option<UsageLimit>), SessionError> {
        let what = format!("the runtime of reviewer {}", s.name);
        let dir: &Path = &s.spec.input.step_dir;
        match retry_spawns(waits, &halt, dir, &what, || session::run_one(ctx, step, &s.spec, &s.opts, env, &halt)) {
            Retried::Done(Ok(e)) => Ok((Over::Ended { ended: e.ended, exit: e.exit, signal: e.signal }, e.usage_limit().cloned())),
            Retried::Done(Err(e)) => {
                halt.store(true, Ordering::SeqCst);
                Err(e)
            }
            Retried::Stopped => Ok((Over::Ended { ended: Ended::Stopped, exit: None, signal: None }, None)),
            Retried::GaveUp => Ok((Over::NotStarted, None)),
        }
    };
    thread::scope(|scope| {
        let one = &one;
        let threads: Vec<_> = sessions.iter().map(|s| scope.spawn(move || one(s))).collect();
        while !threads.iter().all(|t| t.is_finished()) {
            if stop.load(Ordering::SeqCst) {
                halt.store(true, Ordering::SeqCst);
            }
            thread::sleep(POLL);
        }
        threads.into_iter().map(|t| t.join().unwrap_or_else(|p| std::panic::resume_unwind(p))).collect()
    })
}

/// How a step with several reviewers closes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Joined {
    Interrupted {
        reason: InterruptReason,
        exit: Option<i32>,
        signal: Option<i32>,
    },
    /// `usage-limit`: the account of the reviewer at `index` is at its usage limit.
    UsageLimit {
        index: usize,
        exit: Option<i32>,
        signal: Option<i32>,
    },
    Result(Verdict),
}

/// The join, whatever the order the sessions ended in: `stopped` (the driver was stopped);
/// a `rejected` review; a session without a review, by the usage limit in its stream (the
/// first in the step's order), by timeout, then by exhausted spawn
/// retries, then for any other reason; a `failed` review; else `ok`. `over` has every
/// reviewer of the step, with whether its session ended at the usage limit. As in a step with one reviewer, a session that gave its review
/// before it ran out of time gave a result.
pub fn join(stopped: bool, over: &[(&str, Over, bool)], reviews: &BTreeMap<String, ReviewRecorded>) -> Joined {
    let interrupted = |reason, o: Option<Over>| match o {
        Some(Over::Ended { exit, signal, .. }) => Joined::Interrupted { reason, exit, signal },
        _ => Joined::Interrupted { reason, exit: None, signal: None },
    };
    let has = |v: Verdict| reviews.values().any(|r| r.verdict == v);
    if stopped {
        return interrupted(InterruptReason::DriverStopped, over.first().map(|(_, o, _)| *o));
    }
    if has(Verdict::Rejected) {
        return Joined::Result(Verdict::Rejected);
    }
    if let Some(index) = over.iter().position(|(name, _, limited)| *limited && !reviews.contains_key(*name)) {
        let (exit, signal) = match over[index].1 {
            Over::Ended { exit, signal, .. } => (exit, signal),
            Over::NotStarted => (None, None),
        };
        return Joined::UsageLimit { index, exit, signal };
    }
    let without: Vec<Over> = over.iter().filter(|(name, ..)| !reviews.contains_key(*name)).map(|(_, o, _)| *o).collect();
    let timed_out = |o: &&Over| matches!(o, Over::Ended { ended: Ended::Timeout, .. });
    if let Some(o) = without.iter().find(timed_out) {
        return interrupted(InterruptReason::Timeout, Some(*o));
    }
    if without.contains(&Over::NotStarted) {
        return interrupted(InterruptReason::SpawnFailed, None);
    }
    if let Some(o) = without.first() {
        return interrupted(InterruptReason::NoResult, Some(*o));
    }
    Joined::Result(if has(Verdict::Failed) { Verdict::Failed } else { Verdict::Ok })
}

/// The joined `step.result` of the open step `o` with `verdict`, and the bytes of its
/// `result.json`: the findings of every recorded review in the step's reviewer order, each
/// with its reviewer, and one summary line start per review. No finding is dropped or merged.
/// `files` has the reviewers' own `result.json` files as they were recorded, then the step's.
pub fn joined_result(o: &OpenStep, verdict: Verdict) -> (StepResult, Vec<u8>) {
    let reviews: Vec<&ReviewRecorded> = o.reviewers.iter().filter_map(|n| o.reviews.get(n)).collect();
    let lines = |of: &dyn Fn(&&&ReviewRecorded) -> bool| {
        reviews.iter().filter(|r| of(r)).map(|r| format!("{}: {}", r.reviewer, r.summary.trim_end())).collect::<Vec<_>>().join("\n")
    };
    let summary = lines(&|_| true);
    let findings: Vec<Finding> = reviews.iter().flat_map(|r| r.findings.iter().map(|f| Finding { reviewer: Some(r.reviewer.clone()), ..f.clone() })).collect();
    let failed = verdict == Verdict::Failed;
    let json = json!({
        "schema": 1,
        "block": o.block,
        "attempt": o.attempt,
        "status": if failed { "fail" } else { "ok" },
        "summary": summary,
        "commit": null,
        "question": null,
        "findings": findings,
        "data": null,
    });
    let mut bytes = serde_json::to_vec(&json).expect("JSON values serialise");
    bytes.push(b'\n');
    let artifacts = if failed { vec![] } else { reviews.first().map(|r| Artifact::at_snapshot("diff-findings", &r.snapshot)).into_iter().collect() };
    let path = format!("{}/{RESULT}", o.dir);
    let mut files: Vec<ResultFile> = reviews.iter().map(|r| r.file()).collect();
    files.push(ResultFile::of(&path, &bytes));
    let result = StepResult {
        block: o.block.clone(),
        kind: BlockType::Review,
        attempt: o.attempt,
        verdict,
        by: ResultBy::Driver,
        reason: failed.then(|| lines(&|r| r.verdict == Verdict::Failed)),
        artifacts,
        files,
        detail: ResultDetail::Review(ReviewDetail { summary, findings, result: path }),
    };
    (result, bytes)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::event::{Severity, Snapshot};

    fn review(name: &str, verdict: Verdict) -> ReviewRecorded {
        let finding = |severity| Finding { severity, text: format!("from {name}"), location: None, reviewer: None };
        ReviewRecorded {
            block: "review".into(),
            attempt: 1,
            reviewer: name.into(),
            snapshot: Snapshot::of_only_repo("c1"),
            verdict,
            summary: format!("{verdict}\n"),
            findings: vec![finding(if verdict == Verdict::Rejected { Severity::Blocking } else { Severity::Minor })],
            result: format!("steps/05-review-a1/{name}/result.json"),
            result_sha256: crate::sha256::hex(name.as_bytes()),
        }
    }

    fn ended(ended: Ended) -> Over {
        Over::Ended { ended, exit: Some(0), signal: None }
    }

    /// The join of two reviewers in both orders; both must agree.
    fn both(a: (Over, Option<Verdict>), b: (Over, Option<Verdict>)) -> Joined {
        let run = |x: (Over, Option<Verdict>), y: (Over, Option<Verdict>)| {
            let reviews = [("p", x.1), ("q", y.1)].into_iter().filter_map(|(n, v)| Some((n.to_string(), review(n, v?)))).collect();
            join(false, &[("p", x.0, false), ("q", y.0, false)], &reviews)
        };
        assert_eq!(run(a, b), run(b, a));
        run(a, b)
    }

    #[test]
    fn the_join_in_its_order_of_precedence() {
        let (exited, late, limit) = (ended(Ended::Exited), ended(Ended::Timeout), ended(Ended::OutputLimit));
        let verdict = |v| (exited, Some(v));
        let interrupted = |reason| Joined::Interrupted { reason, exit: Some(0), signal: None };
        let none = |reason| Joined::Interrupted { reason, exit: None, signal: None };
        use Verdict::*;
        assert_eq!(both(verdict(Ok), verdict(Ok)), Joined::Result(Ok));
        assert_eq!(both(verdict(Ok), verdict(Failed)), Joined::Result(Failed));
        for other in [verdict(Ok), verdict(Failed), verdict(Rejected), (exited, None), (late, None), (Over::NotStarted, None)] {
            assert_eq!(both(verdict(Rejected), other), Joined::Result(Rejected), "{other:?}");
        }
        for other in [verdict(Ok), verdict(Failed), (exited, None), (Over::NotStarted, None)] {
            assert_eq!(both((late, None), other), interrupted(InterruptReason::Timeout), "{other:?}");
        }
        for other in [verdict(Ok), verdict(Failed), (exited, None), (limit, None)] {
            assert_eq!(both((Over::NotStarted, None), other), none(InterruptReason::SpawnFailed), "{other:?}");
        }
        for other in [verdict(Ok), verdict(Failed), (limit, None)] {
            assert_eq!(both((exited, None), other), interrupted(InterruptReason::NoResult), "{other:?}");
        }
        // A review given before the timeout or the stop after the result counts.
        assert_eq!(both((late, Some(Ok)), (ended(Ended::AfterResult), Some(Ok))), Joined::Result(Ok));
        // A stopped driver wins over everything.
        let reviews = BTreeMap::from([("p".to_string(), review("p", Rejected))]);
        assert_eq!(join(true, &[("p", exited, true), ("q", late, false)], &reviews), interrupted(InterruptReason::DriverStopped));
    }

    #[test]
    fn a_usage_limit_decides_over_everything_but_a_stop_and_a_rejection() {
        use Verdict::*;
        let (exited, late) = (ended(Ended::Exited), ended(Ended::Timeout));
        let at = |index| Joined::UsageLimit { index, exit: Some(0), signal: None };
        let run = |x: (Over, bool, Option<Verdict>), y: (Over, bool, Option<Verdict>)| {
            let reviews = [("p", x.2), ("q", y.2)].into_iter().filter_map(|(n, v)| Some((n.to_string(), review(n, v?)))).collect();
            join(false, &[("p", x.0, x.1), ("q", y.0, y.1)], &reviews)
        };
        let limited = (exited, true, None);
        for other in [(exited, false, Some(Ok)), (exited, false, Some(Failed)), (exited, false, None), (late, false, None), (Over::NotStarted, false, None)] {
            assert_eq!((run(limited, other), run(other, limited)), (at(0), at(1)), "{other:?}");
        }
        assert_eq!(run(limited, limited), at(0), "the first in the step's order");
        let rejected = (exited, false, Some(Rejected));
        assert_eq!((run(limited, rejected), run(rejected, limited)), (Joined::Result(Rejected), Joined::Result(Rejected)));
        // A recorded review wins over a limit in the same stream.
        assert_eq!(run((exited, true, Some(Ok)), (exited, false, Some(Ok))), Joined::Result(Ok));
    }

    #[test]
    fn the_joined_result_names_each_reviewer() {
        let mut o = OpenStep::for_tests("review", &["q", "p"]);
        o.reviews = [review("p", Verdict::Rejected), review("q", Verdict::Failed)].map(|r| (r.reviewer.clone(), r)).into();
        let (r, bytes) = joined_result(&o, Verdict::Rejected);
        let ResultDetail::Review(d) = &r.detail else { panic!() };
        assert_eq!(d.summary, "q: failed\np: rejected");
        let who: Vec<_> = d.findings.iter().map(|f| (f.reviewer.as_deref().unwrap(), f.text.as_str())).collect();
        assert_eq!(who, [("q", "from q"), ("p", "from p")], "the step's order, nothing dropped");
        assert_eq!((r.reason.as_deref(), r.artifacts.len()), (None, 1));
        let own = ResultFile::of(format!("{}/{RESULT}", o.dir), &bytes);
        assert_eq!(r.files, [o.reviews["q"].file(), o.reviews["p"].file(), own]);
        let v: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!((v["status"].as_str(), v["findings"][1]["reviewer"].as_str()), (Some("ok"), Some("p")));
        let (r, _) = joined_result(&o, Verdict::Failed);
        assert_eq!((r.reason.as_deref(), r.artifacts.len()), (Some("q: failed"), 0));
    }
}
