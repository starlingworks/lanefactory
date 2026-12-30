//! Black-box tests: run the built `lanefactory` binary and check its output and exit code.

use std::process::Command;

fn lanefactory() -> Command {
    Command::new(env!("CARGO_BIN_EXE_lanefactory"))
}

#[test]
fn version_prints_name_and_version() {
    let out = lanefactory().arg("--version").output().expect("run lanefactory");
    assert!(out.status.success(), "exit: {:?}", out.status);
    let stdout = String::from_utf8(out.stdout).expect("utf-8");
    assert_eq!(stdout.lines().count(), 1, "{stdout:?}");
    let start = format!("lanefactory {} (", env!("CARGO_PKG_VERSION"));
    let source = stdout.strip_prefix(&start).and_then(|s| s.strip_suffix(")\n")).unwrap_or_else(|| panic!("{stdout:?}"));
    // Which one depends on where the tests are built.
    let commit = source.strip_suffix(", modified").unwrap_or(source);
    let named = commit.len() >= 7 && commit.bytes().all(|b| b.is_ascii_hexdigit());
    assert!(named || source == "commit unknown", "{stdout:?}");
}

#[test]
fn unknown_arguments_exit_2_with_usage() {
    let out = lanefactory().arg("--no-such-flag").output().expect("run lanefactory");
    assert_eq!(out.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&out.stderr).contains("usage: lanefactory"));
}

#[test]
fn check_lane_takes_one_lane_and_only_its_own_options() {
    for args in [&["check-lane"][..], &["check-lane", "a.py", "b.py"], &["check-lane", "--from", "a.py"]] {
        let out = lanefactory().args(args).output().expect("run lanefactory");
        assert_eq!(out.status.code(), Some(2), "{args:?}");
        assert!(String::from_utf8_lossy(&out.stderr).contains("lanefactory check-lane (NAME|FILE.py"), "{args:?}");
    }
}
