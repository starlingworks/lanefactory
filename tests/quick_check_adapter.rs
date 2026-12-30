//! The example adapter of `docs/using.md` ("A quick test command") against a stand-in tool: for
//! each verdict it prints a report that keeps every rule of `docs/selecting-gate.md`, and a crash
//! prints none.

mod common;

use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::{Command, Output};

use common::TempDir;
use serde_json::{Value, json};

/// The one `py` block of the guide.
fn adapter() -> String {
    let guide = std::fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("docs/using.md")).unwrap();
    let blocks: Vec<&str> = guide.split("```py\n").skip(1).map(|rest| rest.split_once("```\n").unwrap().0).collect();
    assert_eq!(blocks.len(), 1);
    blocks[0].to_string()
}

/// Holds `v` to the rules of the report.
fn check_report(v: &Value) {
    let mut keys: Vec<&str> = v.as_object().expect("an object").keys().map(String::as_str).collect();
    keys.sort_unstable();
    assert_eq!(keys, ["findings", "gate_schema", "summary", "tests", "verdict"], "{v}");
    assert_eq!(v["gate_schema"], 1);
    let verdict = v["verdict"].as_str().unwrap();
    assert!(["pass", "fail", "partial", "unavailable"].contains(&verdict), "{v}");
    assert!(v["tests"].is_null() || v["tests"].is_u64(), "{v}");
    assert!(!v["summary"].as_str().unwrap().is_empty(), "{v}");
    let findings = v["findings"].as_array().unwrap();
    assert!(findings.is_empty() || verdict == "fail", "{v}");
    for f in findings {
        assert_eq!(f.as_object().unwrap().len(), 2, "{f}");
        assert!(f["text"].is_string() && (f["where"].is_string() || f["where"].is_null()) && f.get("where").is_some(), "{f}");
    }
    assert!(verdict != "pass" || v["tests"] != 0, "{v}");
}

/// The full path of the Python that `python3` starts, so that a test can empty `PATH`.
fn python() -> String {
    let out = Command::new("python3").args(["-c", "import sys; print(sys.executable)"]).output().expect("run python3");
    String::from_utf8(out.stdout).unwrap().trim().to_string()
}

/// Runs the adapter in `dir`, with a stand-in tool that prints `answer`; or with none, and then
/// nothing else on `PATH` either.
fn run(dir: &Path, answer: Option<&str>, gate_out: Option<&Path>) -> Output {
    let bin = dir.join("bin");
    let _ = std::fs::remove_dir_all(&bin);
    std::fs::create_dir_all(&bin).unwrap();
    if let Some(a) = answer {
        std::fs::write(dir.join("answer"), a).unwrap();
        let tool = bin.join("your-tool");
        std::fs::write(&tool, format!("#!/bin/sh\n[ \"$*\" = --json ] || exit 9\ncat '{}'\n", dir.join("answer").display())).unwrap();
        std::fs::set_permissions(&tool, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    let path = std::env::var_os("PATH").unwrap_or_default();
    let rest = std::env::split_paths(&path).filter(|_| answer.is_some());
    let path = std::env::join_paths(std::iter::once(bin).chain(rest)).unwrap();
    let mut cmd = Command::new(python());
    cmd.current_dir(dir).arg("select-tests.py").env("PATH", path).env_remove("LANEFACTORY_GATE_OUT");
    if let Some(p) = gate_out {
        cmd.env("LANEFACTORY_GATE_OUT", p);
    }
    cmd.output().expect("run python3")
}

#[test]
fn the_guides_adapter_reports_every_verdict_and_never_a_crash() {
    let tmp = TempDir::new("quick-check-adapter");
    let dir = tmp.path();
    std::fs::write(dir.join("select-tests.py"), adapter()).unwrap();
    let answer = |ran: u64, failures: Value, untested: Value| json!({"ran": ran, "failures": failures, "untested": untested}).to_string();
    let failures = json!([
        {"test": "FooTests.Bar", "message": "expected 3, found 4", "at": "tests/FooTests.cs:41"},
        {"test": "FooTests.Baz", "message": "no answer", "at": null},
    ]);
    let many: Vec<Value> = (0..5000).map(|i| json!({"test": format!("T{i}"), "message": "é".repeat(5000), "at": null})).collect();
    let long_at = json!([
        {"test": "T0", "message": "far away", "at": "d/".repeat(200_000)},
        {"test": "T1", "message": "near", "at": "tests/t1.cs:1"},
    ]);
    let files: Vec<String> = (0..21).map(|i| format!("src/f{i}.cs")).collect();
    let all_files = format!("files without a test (21): {}", files.join(", "));
    let cases = [
        ("pass", Some(answer(12, json!([]), json!([]))), json!(12), "12 tests passed", 0),
        ("fail", Some(answer(214, failures, json!(["a.cs"]))), json!(214), "2 of 214 tests failed", 2),
        ("fail", Some(answer(5000, json!(many), json!([]))), json!(5000), "5000 of 5000 tests failed (20 listed)", 20),
        ("fail", Some(answer(9, long_at, json!([]))), json!(9), "2 of 9 tests failed (1 listed)", 1),
        ("partial", Some(answer(3, json!([]), json!(["src/a.cs"]))), json!(3), "files without a test (1): src/a.cs", 0),
        ("partial", Some(answer(3, json!([]), json!(files))), json!(3), all_files.as_str(), 0),
        ("partial", Some(answer(0, json!([]), json!([]))), json!(0), "no test is affected by the change", 0),
        ("unavailable", None, Value::Null, "your-tool is not installed", 0),
    ];
    for (i, (verdict, answer, tests, summary, findings)) in cases.iter().enumerate() {
        let file = dir.join(format!("report-{i}.json"));
        for gate_out in [None, Some(file.as_path())] {
            let out = run(dir, answer.as_deref(), gate_out);
            let err = String::from_utf8_lossy(&out.stderr);
            assert_eq!(out.status.code(), Some(i32::from(*verdict == "fail")), "{verdict}: {err}");
            assert!(out.stdout.len() <= 256 * 1024, "{verdict}: {} bytes", out.stdout.len());
            let v: Value = serde_json::from_slice(&out.stdout).expect("one JSON object");
            check_report(&v);
            assert_eq!((&v["verdict"], &v["tests"], &v["summary"]), (&json!(verdict), tests, &json!(summary)));
            assert_eq!(v["findings"].as_array().unwrap().len(), *findings, "{verdict}");
            assert_eq!(file.exists(), gate_out.is_some(), "{verdict}: written only when the variable is set");
            if gate_out.is_some() {
                assert_eq!(serde_json::from_slice::<Value>(&std::fs::read(&file).unwrap()).unwrap(), v);
            }
        }
    }
    let file = dir.join("crash.json");
    let out = run(dir, Some("Segmentation fault\n"), Some(&file));
    assert_eq!((out.status.code(), out.stdout.as_slice()), (Some(1), &b""[..]));
    assert!(String::from_utf8_lossy(&out.stderr).contains("Traceback") && !file.exists());
}

#[test]
fn the_guides_adapter_counts_the_files_that_do_not_fit() {
    let tmp = TempDir::new("quick-check-adapter-size");
    let dir = tmp.path();
    std::fs::write(dir.join("select-tests.py"), adapter()).unwrap();
    // `é` is two bytes in the answer and six in the report.
    let files: Vec<String> = (0..20_000).map(|i| format!("src/é{i}.cs")).collect();
    let answer = json!({"ran": 3, "failures": [], "untested": files}).to_string();
    let out = run(dir, Some(&answer), None);
    assert_eq!(out.status.code(), Some(0), "{}", String::from_utf8_lossy(&out.stderr));
    assert!(out.stdout.len() <= 256 * 1024, "{} bytes", out.stdout.len());
    let v: Value = serde_json::from_slice(&out.stdout).expect("one JSON object");
    check_report(&v);
    assert_eq!(v["verdict"], "partial");
    let names = v["summary"].as_str().unwrap().strip_prefix("files without a test (20000): ").expect("the total");
    let (names, left) = names.rsplit_once(", and ").expect("the number left out");
    let left: usize = left.strip_suffix(" more not listed").unwrap().parse().unwrap();
    let named: Vec<&str> = names.split(", ").collect();
    assert!(named.len() > 5000 && left > 0);
    assert_eq!(named.len() + left, files.len());
    assert_eq!(named, files[..named.len()]);
}

#[test]
fn the_guides_adapter_leaves_out_a_file_only_when_the_whole_report_is_too_long() {
    let tmp = TempDir::new("quick-check-adapter-whole");
    let dir = tmp.path();
    std::fs::write(dir.join("select-tests.py"), adapter()).unwrap();
    let limit = 256 * 1024;
    // About 190,000 bytes; then names that fill the limit to the byte, and one byte more.
    let names: Vec<String> = (0..10_000).map(|i| format!("src/files{i:05}.cs")).collect();
    let summary = |files: &[String]| format!("files without a test ({}): {}", files.len(), files.join(", "));
    let ask = |files: &[String]| {
        let answer = json!({"ran": 3, "failures": [], "untested": files}).to_string();
        let out = run(dir, Some(&answer), None);
        assert_eq!(out.status.code(), Some(0), "{}", String::from_utf8_lossy(&out.stderr));
        let v: Value = serde_json::from_slice(&out.stdout).expect("one JSON object");
        check_report(&v);
        (out.stdout.len(), v["summary"].as_str().unwrap().to_string())
    };
    let (size, whole) = ask(&names);
    assert_eq!(whole, summary(&names));
    let mut full = names.clone();
    full[9_999].push_str(&"x".repeat(limit - size));
    assert_eq!(ask(&full), (limit, summary(&full)));
    full[9_999].push('x');
    let (size, cut) = ask(&full);
    assert!(size <= limit, "{size} bytes");
    assert!(cut.ends_with("src/files09998.cs, and 1 more not listed"), "{}", &cut[cut.len() - 80..]);
}
