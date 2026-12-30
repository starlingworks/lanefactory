//! The append protocol (contract section 4): test 6 (torn tail then append; a corrupt
//! complete line refuses reads and appends and leaves the file byte-identical), test 7
//! (30 concurrent appenders, as threads and as processes), and the close race of test 9
//! (a late result racing `step.interrupted` closes the step once).

mod common;

use std::process::Command;
use std::sync::{Arc, Barrier};

use common::*;
use lanefactory::event::*;
use lanefactory::log::{self, AppendError, GuardError, LogError, Refusal};
use lanefactory::reducer;
use lanefactory::util::SystemClock;
use lanefactory::work::BlockType;

fn started_build(tag: &str) -> Harness {
    let h = Harness::new(tag);
    h.create();
    h.driver_started();
    h.setup_ok();
    h
}

fn usage(n: u32) -> Usage {
    Usage {
        block: "implement".into(),
        attempt: 1,
        session_id: "s".into(),
        message_id: format!("m{n:03}"),
        input: n as u64,
        cache_read: 0,
        cache_write: 0,
        output: 1,
        reviewer: None,
    }
}

/// An incomplete line longer than any line an append writes, so overwriting from the end
/// of the complete lines without truncating would leave part of it behind.
fn long_torn_tail() -> Vec<u8> {
    let mut t = br#"{"v":1,"seq":5,"ts":"2026-12-19T09:00:00.000Z","kind":"usage","data":{"pad":""#.to_vec();
    t.resize(400, b'x');
    t
}

#[test]
fn torn_tail_is_ignored_by_readers_and_dropped_by_the_next_append() {
    let h = started_build("torn");
    let complete = h.bytes();
    let torn = long_torn_tail();
    let mut with_tail = complete.clone();
    with_tail.extend_from_slice(&torn);
    std::fs::write(h.paths.events(), &with_tail).unwrap();

    let snap = log::read(&h.paths.events()).unwrap();
    assert_eq!(snap.events.len(), 4);
    assert_eq!(snap.torn_len, torn.len() as u64);
    assert_eq!(h.bytes(), with_tail, "a reader never truncates");

    // A refused guard does not truncate either.
    let err = h.try_append(|_| Err(Refusal("no".into()))).unwrap_err();
    assert!(matches!(err, AppendError::Refused(_)));
    assert_eq!(h.bytes(), with_tail);

    let a = h.append(|f| reducer::driver_released(f, 4242, ReleaseReason::Error));
    assert_eq!(a.events[0].seq, 5);
    assert!(a.events[0].to_line().len() < torn.len());
    let after = h.bytes();
    assert_eq!(&after[..complete.len()], &complete[..], "only the suffix was dropped");
    assert_eq!(&after[complete.len()..], a.events[0].to_line().as_bytes());
    let snap = log::read(&h.paths.events()).unwrap();
    assert_eq!((snap.events.len(), snap.torn_len), (5, 0));
}

#[test]
fn torn_tail_is_dropped_before_a_two_event_append() {
    let h = started_build("torn-two");
    let s = h.open_step("implement");
    let complete = h.bytes();
    let mut with_tail = complete.clone();
    with_tail.extend_from_slice(&long_torn_tail());
    std::fs::write(h.paths.events(), &with_tail).unwrap();
    let step = StepRef { block: s.block.clone(), attempt: s.attempt };
    let a = h.append(|f| reducer::interrupt(f, &step, InterruptReason::Timeout, None, Some(15), 20));
    let lines: String = a.events.iter().map(Event::to_line).collect();
    assert_eq!(a.events.len(), 2);
    let after = h.bytes();
    assert_eq!(&after[..complete.len()], &complete[..]);
    assert_eq!(&after[complete.len()..], lines.as_bytes());
    assert_eq!(log::read(&h.paths.events()).unwrap().torn_len, 0);
}

#[test]
fn a_guard_io_error_is_not_a_refusal_and_writes_nothing() {
    let h = started_build("guard-io");
    let before = h.bytes();
    let e = h.try_append(|_| Err::<Vec<EventData>, _>(GuardError::Io(std::io::Error::other("no space for the step folder")))).unwrap_err();
    assert!(matches!(e, AppendError::Log(LogError::Io(_))), "{e}");
    assert!(!e.to_string().starts_with("refused"), "{e}");
    assert_eq!(h.bytes(), before);
}

#[test]
fn only_the_create_path_makes_a_missing_log() {
    let h = Harness::new("missing");
    let path = h.paths.events();
    let e = h.try_append(|f| reducer::driver_released(f, 1, ReleaseReason::Error)).unwrap_err();
    assert!(matches!(&e, AppendError::Log(LogError::Io(io)) if io.kind() == std::io::ErrorKind::NotFound), "{e}");
    assert!(!path.exists(), "a failed append leaves no empty log behind");
    h.create();
    assert_eq!(h.fold().last_seq, 1);
}

/// Run as a child process by `a_short_write_leaves_no_event_behind`; a no-op otherwise.
/// Limits the file size so that the write of a two-event append stops exactly after the
/// first line, then checks the append fails and the log is unchanged.
#[test]
fn short_write_child() {
    let Some(path) = std::env::var_os("LANEFACTORY_TEST_SHORT_LOG") else {
        return;
    };
    let path = std::path::Path::new(&path);
    let before = std::fs::read(path).unwrap();
    let snap = log::scan(&before).unwrap();
    let open = snap.fold.open.clone().unwrap();
    let step = StepRef { block: open.block.clone(), attempt: open.attempt };
    let data = reducer::interrupt(&snap.fold, &step, InterruptReason::Timeout, None, Some(15), 20).unwrap();
    assert_eq!(data.len(), 2);
    let ts = lanefactory::util::rfc3339_ms(std::time::SystemTime::now());
    let first = Event { v: 1, seq: snap.fold.last_seq + 1, ts, data: data[0].clone() }.to_line();
    let limit = (before.len() + first.len()) as libc::rlim_t;
    // SAFETY: plain libc calls in a single-purpose child process.
    unsafe {
        libc::signal(libc::SIGXFSZ, libc::SIG_IGN);
        let rl = libc::rlimit { rlim_cur: limit, rlim_max: limit };
        assert_eq!(libc::setrlimit(libc::RLIMIT_FSIZE, &rl), 0);
    }
    let e = log::append(path, &SystemClock, |f| reducer::interrupt(f, &step, InterruptReason::Timeout, None, Some(15), 20)).unwrap_err();
    assert!(matches!(e, AppendError::Log(LogError::Io(_))), "{e}");
    assert_eq!(std::fs::read(path).unwrap(), before, "no event of a failed append stays in the log");
}

#[test]
fn a_short_write_leaves_no_event_behind() {
    let h = started_build("short-write");
    h.open_step("implement");
    let before = h.bytes();
    let out = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "short_write_child", "--test-threads=1", "--nocapture"])
        .env("LANEFACTORY_TEST_SHORT_LOG", h.paths.events())
        .output()
        .unwrap();
    assert!(out.status.success(), "{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
    assert_eq!(h.bytes(), before);
    assert!(h.fold().open.is_some(), "the step is still open");
}

fn assert_refused_everywhere(h: &Harness, bytes: &[u8], check: impl Fn(&LogError)) {
    std::fs::write(h.paths.events(), bytes).unwrap();
    let e = log::read(&h.paths.events()).unwrap_err();
    check(&e);
    let e = h.try_append(|f| reducer::driver_released(f, 1, ReleaseReason::Error)).unwrap_err();
    match e {
        AppendError::Log(e) => check(&e),
        other => panic!("expected a log error, got {other}"),
    }
    assert_eq!(h.bytes(), bytes, "the file stays byte-identical");
}

#[test]
fn corrupt_complete_lines_refuse_reads_and_appends() {
    let h = started_build("corrupt");
    let good = String::from_utf8(h.bytes()).unwrap();
    let lines: Vec<&str> = good.lines().collect();
    let corrupt_at = |n: usize| {
        move |e: &LogError| match e {
            LogError::Corrupt { line, .. } => assert_eq!(*line, n, "{e}"),
            other => panic!("expected corruption at line {n}, got {other}"),
        }
    };
    let replace = |i: usize, with: &str, tail: &str| {
        let mut v: Vec<String> = lines.iter().map(|s| s.to_string()).collect();
        v[i] = with.to_string();
        format!("{}\n{tail}", v.join("\n")).into_bytes()
    };
    // Unknown kind, a torn tail after it does not matter.
    let bad = r#"{"v":4,"seq":3,"ts":"t","kind":"bogus","data":{}}"#;
    assert_refused_everywhere(&h, &replace(2, bad, "{\"v\""), corrupt_at(3));
    // Not JSON.
    assert_refused_everywhere(&h, &replace(1, "garbage", ""), corrupt_at(2));
    // A missing required field.
    let missing = lines[3].replace(r#","reason":null"#, "");
    assert_refused_everywhere(&h, &replace(3, &missing, ""), corrupt_at(4));
    // A sequence gap.
    let gap = lines[3].replace(r#""seq":4"#, r#""seq":5"#);
    assert_refused_everywhere(&h, &replace(3, &gap, ""), corrupt_at(4));
    // A line the fold rejects: a step.result with no step open.
    let mut v = good.clone();
    v.push_str(&lines[3].replace(r#""seq":4"#, r#""seq":5"#));
    v.push('\n');
    assert_refused_everywhere(&h, v.as_bytes(), corrupt_at(5));
    // A newer log version.
    let newer = r#"{"v":5,"seq":3,"ts":"t","kind":"later.kind","data":{}}"#;
    assert_refused_everywhere(&h, &replace(2, newer, ""), |e| {
        assert!(matches!(e, LogError::Newer { line: 3, v: 5 }), "{e}");
        assert!(e.to_string().contains("written by a newer lanefactory"));
    });
    // An older log version: refused, not decoded.
    for old in [1, 2, 3] {
        let older = lines[2].replacen(r#"{"v":4,"#, &format!(r#"{{"v":{old},"#), 1);
        assert_refused_everywhere(&h, &replace(2, &older, ""), |e| {
            assert!(matches!(e, LogError::Older { line: 3, v } if *v == old), "{e}");
            assert!(e.to_string().contains("written by an older lanefactory"), "{e}");
        });
    }
    // A reopen the fold refuses: an answer to a build that asked nothing.
    let reopened = r#"{"v":4,"seq":3,"ts":"t","kind":"reopened","data":{"reason":"answer","block":"setup","answer":"yes","after":"blocked"}}"#;
    assert_refused_everywhere(&h, &replace(2, reopened, ""), corrupt_at(3));
    assert!(LogError::Corrupt { line: 7, detail: "x".into() }.to_string().starts_with("log corrupt at line 7"));
}

#[test]
fn thirty_concurrent_appenders_threads() {
    let h = Arc::new(started_build("threads"));
    let before = h.fold().last_seq;
    let start = Arc::new(Barrier::new(30));
    let handles: Vec<_> = (0..30)
        .map(|i| {
            let (h, start) = (h.clone(), start.clone());
            std::thread::spawn(move || {
                start.wait();
                log::append(&h.paths.events(), &SystemClock, |f| reducer::usage(f, usage(i))).unwrap();
            })
        })
        .collect();
    for t in handles {
        t.join().unwrap();
    }
    check_thirty(&h, before);
}

fn check_thirty(h: &Harness, before: u64) {
    let snap = log::read(&h.paths.events()).unwrap();
    assert_eq!(snap.events.len() as u64, before + 30);
    for (i, e) in snap.events.iter().enumerate() {
        assert_eq!(e.seq, i as u64 + 1, "contiguous seq");
    }
    let mut ids: Vec<String> = snap
        .events
        .iter()
        .filter_map(|e| match &e.data {
            EventData::Usage(u) => Some(u.message_id.clone()),
            _ => None,
        })
        .collect();
    ids.sort();
    ids.dedup();
    assert_eq!(ids.len(), 30);
    assert_eq!(snap.torn_len, 0);
}

/// Run as a child process by `thirty_concurrent_appenders_processes`; a no-op otherwise.
#[test]
fn appender_child() {
    let (Some(path), Some(n)) = (std::env::var_os("LANEFACTORY_TEST_APPEND_LOG"), std::env::var("LANEFACTORY_TEST_APPEND_N").ok()) else {
        return;
    };
    let n: u32 = n.parse().unwrap();
    log::append(std::path::Path::new(&path), &SystemClock, |f| reducer::usage(f, usage(n))).unwrap();
}

#[test]
fn thirty_concurrent_appenders_processes() {
    let h = started_build("procs");
    let before = h.fold().last_seq;
    let exe = std::env::current_exe().unwrap();
    let children: Vec<_> = (0..30)
        .map(|i| {
            Command::new(&exe)
                .args(["--exact", "appender_child", "--test-threads=1", "--quiet"])
                .env("LANEFACTORY_TEST_APPEND_LOG", h.paths.events())
                .env("LANEFACTORY_TEST_APPEND_N", i.to_string())
                .stdout(std::process::Stdio::null())
                .spawn()
                .unwrap()
        })
        .collect();
    for mut c in children {
        assert!(c.wait().unwrap().success());
    }
    check_thirty(&h, before);
}

fn result_for(s: &StepOpened, n: u32) -> StepResult {
    StepResult {
        block: s.block.clone(),
        kind: BlockType::Change,
        attempt: s.attempt,
        verdict: Verdict::Ok,
        by: ResultBy::Mcp,
        reason: None,
        artifacts: vec![Artifact::at_snapshot("commit", &Snapshot::of_only_repo(C1))],
        files: vec![ResultFile::of(format!("{}/result.json", s.dir), b"")],
        detail: ResultDetail::Change(ChangeDetail { summary: format!("caller {n}"), question: None, result: format!("{}/result.json", s.dir) }),
    }
}

fn closing_events(h: &Harness) -> usize {
    log::read(&h.paths.events()).unwrap().events.iter().filter(|e| matches!(e.data, EventData::StepResult(_) | EventData::StepInterrupted(_))).count()
}

#[test]
fn late_result_racing_interruption_closes_the_step_once() {
    for round in 0..10 {
        let h = Arc::new(started_build(&format!("race{round}")));
        let s = h.open_step("implement");
        h.session(&s);
        let closes_before = closing_events(&h);
        let start = Arc::new(Barrier::new(2));
        let (h1, s1, b1) = (h.clone(), s.clone(), start.clone());
        let result = std::thread::spawn(move || {
            b1.wait();
            let r = result_for(&s1, 1);
            h1.try_append(|f| reducer::close_result(f, Some(&s1.token), r)).is_ok()
        });
        let (h2, s2, b2) = (h.clone(), s.clone(), start.clone());
        let interrupt = std::thread::spawn(move || {
            b2.wait();
            let step = StepRef { block: s2.block.clone(), attempt: s2.attempt };
            h2.try_append(|f| reducer::interrupt(f, &step, InterruptReason::NoResult, Some(0), None, 30)).is_ok()
        });
        let (a, b) = (result.join().unwrap(), interrupt.join().unwrap());
        assert!(a ^ b, "exactly one closes the step (result {a}, interrupt {b})");
        assert_eq!(closing_events(&h), closes_before + 1);
        assert!(h.fold().open.is_none());
    }
}

#[test]
fn two_results_for_one_open_step_exactly_one_accepted() {
    let h = Arc::new(started_build("two-results"));
    let s = h.open_step("implement");
    h.session(&s);
    let start = Arc::new(Barrier::new(2));
    let handles: Vec<_> = (0..2)
        .map(|n| {
            let (h, s, start) = (h.clone(), s.clone(), start.clone());
            std::thread::spawn(move || {
                start.wait();
                let r = result_for(&s, n);
                h.try_append(|f| reducer::close_result(f, Some(&s.token), r))
            })
        })
        .collect();
    let outcomes: Vec<_> = handles.into_iter().map(|t| t.join().unwrap()).collect();
    assert_eq!(outcomes.iter().filter(|r| r.is_ok()).count(), 1);
    let refused = outcomes.iter().find_map(|r| r.as_ref().err()).unwrap();
    assert!(matches!(refused, AppendError::Refused(Refusal(m)) if m.contains("not open")), "{refused}");
}

#[test]
fn a_result_with_the_wrong_token_is_refused() {
    let h = started_build("token");
    let s = h.open_step("implement");
    let before = h.bytes();
    let e = h.try_append(|f| reducer::close_result(f, Some("ff"), result_for(&s, 1))).unwrap_err();
    assert!(matches!(e, AppendError::Refused(Refusal(m)) if m == "token mismatch"));
    assert_eq!(h.bytes(), before);
}

#[test]
fn a_result_the_fold_would_reject_is_refused_not_an_internal_error() {
    let h = started_build("ok-no-commit");
    let s = h.open_step("implement");
    let before = h.bytes();
    let mut r = result_for(&s, 1);
    r.artifacts.clear();
    let e = h.try_append(|f| reducer::close_result(f, Some(&s.token), r)).unwrap_err();
    assert!(matches!(e, AppendError::Refused(_)), "{e}");
    assert!(e.to_string().starts_with("refused: "), "{e}");
    assert_eq!(h.bytes(), before);
    assert!(h.fold().open.is_some(), "the step stays open");
}
