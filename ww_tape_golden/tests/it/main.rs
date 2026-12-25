#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    reason = "tests fail by panicking"
)]
//! The golden update against a scratch repository with a release tag.

use std::path::{Path, PathBuf};
use std::process::Command;

use ww_tape_golden::{Parts, Refusal, Written, check, update, version_of};

/// A scratch repository named `name`: a fresh directory in the target's scratch space, `git init`.
fn repo(name: &str) -> PathBuf {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join(name);
    if dir.exists() {
        std::fs::remove_dir_all(&dir).unwrap();
    }
    std::fs::create_dir_all(&dir).unwrap();
    git(&dir, &["init", "-q"]);
    dir
}

/// Run git in `dir` with a fixed identity, the user's and the system's config left out.
fn git(dir: &Path, args: &[&str]) {
    let out = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args([
            "-c",
            "user.name=t",
            "-c",
            "user.email=t@t",
            "-c",
            "commit.gpgsign=false",
        ])
        .args(["-c", "tag.gpgsign=false"])
        .args(args)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .output()
        .expect("git runs");
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

/// `files` committed in `dir` and tagged `tag`.
fn release(dir: &Path, files: &[(&str, &str)], tag: &str) {
    for (name, text) in files {
        std::fs::write(dir.join(name), text).unwrap();
    }
    git(dir, &["add", "-A"]);
    git(dir, &["commit", "-q", "--allow-empty", "-m", tag]);
    git(dir, &["tag", tag]);
}

#[test]
fn names_carry_the_version() {
    for (file, wire, name) in [
        ("v2.hex", None, ""),
        ("v2-index.hex", None, "index"),
        ("v2-grid-1.hex", None, "grid-1"),
        ("v2-w2.1.hex", Some((2, 1)), ""),
        ("v2-w2.10-grid-1.hex", Some((2, 10)), "grid-1"),
    ] {
        let parts = Parts {
            version: 2,
            wire,
            name,
        };
        assert_eq!(parts.file_name(), file);
        assert_eq!(Parts::of(file), Some(parts));
    }
    assert_eq!(version_of("v2-index.hex"), Some(2));
    assert_eq!(version_of("v12.hex"), Some(12));
    assert_eq!(version_of("v-index.hex"), None);
    assert_eq!(version_of("vx-index.hex"), None);
    assert_eq!(version_of("v1-index.txt"), None);
}

/// A golden the latest release holds is kept: the same bytes write, other bytes are refused, naming the tag. A golden
/// of a version that release doesn't hold changes freely; an older release's file doesn't count.
#[test]
fn a_released_golden_is_refused_another_bytes() {
    let dir = repo("released");
    release(
        &dir,
        &[("v1-a.hex", "00\n"), ("v1-old.hex", "01\n")],
        "v0.1.0",
    );
    release(&dir, &[("v1-a.hex", "00\n")], "v0.2.0");
    git(&dir, &["rm", "-q", "v1-old.hex"]);
    git(&dir, &["commit", "-q", "-m", "drop"]);
    git(&dir, &["tag", "v0.10.0"]);
    update(&dir, "v1-a.hex", "00\n").unwrap();
    match update(&dir, "v1-a.hex", "02\n") {
        Err(Refusal::Released { file, tag, version }) => {
            assert_eq!(
                (file.as_str(), tag.as_str(), version),
                ("v1-a.hex", "v0.10.0", 1)
            );
        }
        r => panic!("a released golden changed: {r:?}"),
    }
    assert_eq!(
        std::fs::read_to_string(dir.join("v1-a.hex")).unwrap(),
        "00\n"
    );
    // v0.10.0 is the latest by version, not by name; it no longer holds v1-old.hex
    update(&dir, "v1-old.hex", "03\n").unwrap();
    update(&dir, "v2-a.hex", "04\n").unwrap();
    update(&dir, "v2-a.hex", "05\n").unwrap();
    assert_eq!(
        std::fs::read_to_string(dir.join("v2-a.hex")).unwrap(),
        "05\n"
    );
}

/// A golden is compared with the newest of its name up to the build's wire line: not with an older one beside it, not
/// with one of a later line.
#[test]
fn a_wire_revision_has_goldens_of_its_own() {
    let dir = repo("wire");
    for (file, text) in [
        ("v2-a.hex", "00\n"),
        ("v2-w2.1-a.hex", "01\n"),
        ("v2-w2.10-a.hex", "0a\n"),
        ("v2-same.hex", "05\n"),
    ] {
        std::fs::write(dir.join(file), text).unwrap();
    }
    let at = |revision| Written {
        version: 2,
        wire: (2, revision),
    };
    check(&dir, at(0), "a", "00\n");
    check(&dir, at(1), "a", "01\n");
    check(&dir, at(2), "a", "01\n");
    check(&dir, at(10), "a", "0a\n");
    check(&dir, at(1), "same", "05\n");
    let old = std::panic::catch_unwind(|| check(&dir, at(1), "a", "00\n"));
    assert!(old.is_err(), "the bytes of an older wire line pass");
}

/// Without a release tag the update can't tell a released golden: it refuses.
#[test]
fn no_tag_is_refused() {
    let dir = repo("untagged");
    git(&dir, &["commit", "-q", "--allow-empty", "-m", "start"]);
    assert!(matches!(
        update(&dir, "v1-a.hex", "00\n"),
        Err(Refusal::Git { .. })
    ));
}
