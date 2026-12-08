//! `ww-tape-coverage` driven as `just coverage` runs it, on an lcov file over a small workspace written for each test
//! under the target directory.
#![expect(
    clippy::expect_used,
    reason = "a test stops at its first failed step, which the message names"
)]

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

/// A workspace of crates `a` and `b` and an lcov file over their sources, under the target directory.
fn workspace(name: &str) -> PathBuf {
    let root = Path::new(env!("CARGO_TARGET_TMPDIR"))
        .join("ww_tape_coverage")
        .join(format!("{name}-{}", std::process::id()));
    if root.exists() {
        std::fs::remove_dir_all(&root).expect("a workspace of an earlier run goes");
    }
    for krate in ["crates/a", "crates/b"] {
        std::fs::create_dir_all(root.join(krate).join("src/deep"))
            .expect("the target directory takes a crate");
        std::fs::write(root.join(krate).join("Cargo.toml"), "").expect("the manifest writes");
    }
    std::fs::write(root.join("Cargo.toml"), "").expect("the workspace manifest writes");
    let lcov = format!(
        "SF:{0}/crates/b/src/lib.rs\nLF:10\nLH:1\nend_of_record\n\
         SF:{0}/crates/a/src/lib.rs\nLF:4\nLH:3\nend_of_record\n\
         SF:{0}/crates/a/src/deep/x.rs\nLF:4\nLH:1\nend_of_record\n",
        root.display()
    );
    std::fs::write(root.join("lcov.info"), lcov).expect("the lcov file writes");
    root
}

fn run(args: &[&str]) -> Output {
    let mut command = Command::new(env!("CARGO_BIN_EXE_ww-tape-coverage"));
    for (key, _) in std::env::vars_os() {
        if key
            .to_str()
            .is_some_and(|k| k.starts_with("CARGO_") && k != "CARGO_HOME")
        {
            command.env_remove(key);
        }
    }
    command.args(args).output().expect("the binary runs")
}

#[test]
fn the_table_sums_each_crates_files() {
    let root = workspace("table");
    let lcov = root.join("lcov.info");
    let out = run(&[lcov.to_str().expect("a UTF-8 path")]);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let text = String::from_utf8(out.stdout).expect("UTF-8 output");
    let rows: Vec<&str> = text
        .lines()
        .filter(|l| l.starts_with("| ") && !l.starts_with("| Crate"))
        .collect();
    assert_eq!(
        rows,
        [
            "| a | 4 | 8 | 50.0% |",
            "| b | 1 | 10 | 10.0% |",
            "| **total** | 5 | 18 | 27.7% |"
        ]
    );
}

#[test]
fn a_missing_file_fails_and_names_it() {
    let out = run(&["/nonexistent/lcov.info"]);
    assert_eq!(out.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&out.stderr).contains("/nonexistent/lcov.info"));
}

#[test]
fn a_wrong_call_is_a_usage_error() {
    for args in [&[][..], &["--bogus"], &["a", "b"]] {
        let out = run(args);
        assert_eq!(out.status.code(), Some(2), "{args:?}");
        assert!(out.stdout.is_empty(), "{args:?}");
        assert!(String::from_utf8_lossy(&out.stderr).contains("Usage: ww-tape-coverage LCOV_FILE"));
    }
}
