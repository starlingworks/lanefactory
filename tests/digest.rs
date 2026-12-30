//! The gate-failure digest (M2 contract section 7, test 6): the `cargo` kind on a test
//! failure and a compile error, the `generic` kind on Python unittest and pytest output
//! (the runners' summary lines are no failures), an empty
//! output and an output over 1 MiB, each compared with a checked-in digest in
//! `tests/fixtures/golden/digest/` (`LANEFACTORY_BLESS=1` rewrites them). The repair brief
//! carrying the digest is in `tests/e2e_gate_repair.rs`.

mod common;

use std::time::{Duration, Instant};

use common::{TempDir, check_fixture, fixture};
use lanefactory::digest::{self, Ended, FAILURES_PREFIX, MAX_FAILURES, READ_MAX};
use lanefactory::event::{GateReason, GateResult};
use lanefactory::gate::TestKind;

const FAILED: Ended = Ended { result: GateResult::Fail, exit: Some(101), signal: None, reason: Some(GateReason::Exit) };

/// Writes the digest of `out` as `kind` and returns it.
fn digest_of(tmp: &TempDir, out: &std::path::Path, kind: TestKind, untracked: &[String]) -> String {
    let path = tmp.path().join("0-tests.digest.md");
    digest::write(out, &path, kind, FAILED, untracked).unwrap();
    std::fs::read_to_string(path).unwrap()
}

fn check(name: &str, kind: TestKind) -> String {
    let tmp = TempDir::new(&format!("digest-{name}"));
    let text = digest_of(&tmp, &fixture(&format!("digest/{name}.out")), kind, &[]);
    check_fixture(&format!("golden/digest/{name}.md"), text.as_bytes());
    text
}

#[test]
fn cargo_test_failure() {
    let text = check("cargo-test-failure", TestKind::Cargo);
    assert!(text.starts_with("RESULT: fail exit 101\nTOTALS: 2 passed, 2 failed, 1 ignored\nFAILURES: 2\n"), "{text}");
    assert!(text.contains("1. tests::subtracts | src/lib.rs:21\n   assertion `left == right` failed\n"), "{text}");
    assert!(text.contains("2. tests::divides | src/lib.rs:26\n   attempt to divide by zero\n"), "{text}");
    assert!(!text.contains("error: test failed"), "cargo's own summary line is not a failure");
}

#[test]
fn cargo_compile_error() {
    let text = check("cargo-compile-error", TestKind::Cargo);
    assert!(text.contains("FAILURES: 2\n1. error[E0425]: cannot find value `y` in this scope | src/lib.rs:3\n"), "{text}");
    assert!(text.contains("2. error[E0308]: mismatched types | src/main.rs:10\n"), "{text}");
    assert!(!text.contains("warning") && !text.contains("could not compile"), "{text}");
    assert!(!text.contains("TOTALS"), "no test ran");
}

#[test]
fn generic_python_unittest() {
    let text = check("python-unittest", TestKind::Generic);
    assert!(text.contains("1. ERROR: test_divide (test_calc.TestCalc.test_divide) | /work/calc/test_calc.py:14\n"), "{text}");
    assert!(text.contains("   ZeroDivisionError: division by zero\n"), "the traceback's last line: {text}");
    assert!(text.contains("2. FAIL: test_subtract (test_calc.TestCalc.test_subtract) | /work/calc/test_calc.py:10\n"), "{text}");
    assert!(text.contains("   AssertionError: 2 != 3\n"), "{text}");
    assert!(text.contains("FAILURES: 2\n") && !text.contains("FAILED ("), "the runner's summary line is no failure: {text}");
    // The same output read as cargo finds nothing: the header only.
    let tmp = TempDir::new("digest-python-as-cargo");
    let text = digest_of(&tmp, &fixture("digest/python-unittest.out"), TestKind::Cargo, &[]);
    assert_eq!(text, "RESULT: fail exit 101\n");
}

/// Unittest's `FAILED (…)` line (above) and pytest's `===` banners are runner
/// summaries, not failures.
#[test]
fn generic_pytest_banners_are_not_failures() {
    let text = check("pytest", TestKind::Generic);
    assert!(!text.contains("==="), "{text}");
}

#[test]
fn an_empty_output_gives_the_header_only() {
    let tmp = TempDir::new("digest-empty");
    let out = tmp.path().join("0-tests.out");
    std::fs::write(&out, "").unwrap();
    for kind in [TestKind::Generic, TestKind::Cargo] {
        assert_eq!(digest_of(&tmp, &out, kind, &[]), "RESULT: fail exit 101\n");
    }
    // Untracked files are listed even when the output holds nothing.
    let text = digest_of(&tmp, &out, TestKind::Generic, &["stray.txt".to_string()]);
    assert_eq!(text, "RESULT: fail exit 101\nUNTRACKED: 1\n- stray.txt\n");
}

#[test]
fn only_the_last_mebibyte_is_read() {
    let tmp = TempDir::new("digest-big");
    let out = tmp.path().join("0-tests.out");
    // A failure at the start, then more than 1 MiB of passing lines, then one failure.
    let mut body = String::from("---- early stdout ----\nthread 'early' panicked at src/early.rs:1:1:\nboom\n\n");
    let line = "test some::passing::test ... ok\n";
    while body.len() < READ_MAX as usize + 4096 {
        body.push_str(line);
    }
    body.push_str("\nfailures:\n\n---- late stdout ----\nthread 'late' panicked at src/late.rs:9:5:\nlate boom\n\nfailures:\n    late\n");
    std::fs::write(&out, &body).unwrap();
    let text = digest_of(&tmp, &out, TestKind::Cargo, &[]);
    assert_eq!(text, "RESULT: fail exit 101\nFAILURES: 1\n1. late | src/late.rs:9\n   late boom\n");

    // More than 1 MiB of distinct failures: listed up to the cap, counted, in bounded time.
    let mut body = String::new();
    let mut n = 0;
    while body.len() < 2 * READ_MAX as usize {
        body.push_str(&format!("ERROR test_{n} at t/x_{n}.py:{n}\n"));
        n += 1;
    }
    std::fs::write(&out, &body).unwrap();
    let t0 = Instant::now();
    let text = digest_of(&tmp, &out, TestKind::Generic, &[]);
    assert!(t0.elapsed() < Duration::from_secs(20), "{:?}", t0.elapsed());
    let header = text.lines().find(|l| l.starts_with(FAILURES_PREFIX)).unwrap();
    let total: usize = header.rsplit(' ').next().unwrap().parse().unwrap();
    assert!(header.starts_with(&format!("{FAILURES_PREFIX}{MAX_FAILURES} of ")) && total < n && total > n / 3, "{header} of {n}");
    assert_eq!(text.lines().filter(|l| l.contains(" | t/x_")).count(), MAX_FAILURES);
    assert!(text.len() < 20_000, "{}", text.len());
}
