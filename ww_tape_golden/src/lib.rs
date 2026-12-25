//! Tests only: the golden files of ww_tape and ww_tape_summary, named by format version, and the guard on their update.
//!
//! A golden file pins the bytes some fixed input writes. Its name starts with the format version it was written in:
//! `v2-index.hex` is golden `index` of version 2, `v2.hex` the golden of the empty name. A test compares its text with
//! [check]; `WW_TAPE_GOLDEN=update` writes the text first ([update]).
//!
//! The update refuses to change a golden that the latest release tag (`v*`) holds: those bytes are a released
//! version's, and a reader of that version reads them so. A change of them is a format change, which raises the
//! format version, so the update writes goldens of the new name and keeps the old ones as they are. The goldens of an
//! older version stay as fixtures: a test walks them ([goldens]) and expects every one refused.
//!
//! A compatible revision of the wire line changes the definitions a tape holds, not the format: a reader of the format
//! version reads both. Its goldens name the line, and only those whose bytes it changed are written: `v2-w2.1-index.hex`
//! beside the released `v2-index.hex`. [check] compares with the newest of a name up to the wire line of the build. The
//! older ones stay as fixtures too: a test expects every one read.
#![expect(
    clippy::panic,
    reason = "a golden test fails by panicking, with the reason and the step that fixes it"
)]

use std::path::{Path, PathBuf};
use std::process::Command;

/// The variable that makes [check] write the goldens first: set to `update`.
pub const UPDATE_VAR: &str = "WW_TAPE_GOLDEN";

/// What a build writes: the format version and the wire line of its definitions, line then revision.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct Written {
    pub version: u8,
    pub wire: (u32, u32),
}

/// What a golden's file name states: `v{version}-w{line}.{revision}-{name}.hex`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Parts<'n> {
    pub version: u8,
    /// The wire line; None for a golden released before names stated it, whose file name leaves the part out.
    pub wire: Option<(u32, u32)>,
    /// "" for the golden of no name, whose file name leaves the part out.
    pub name: &'n str,
}

impl<'n> Parts<'n> {
    /// The parts of `file_name`, None for a name that isn't a golden's.
    pub fn of(file_name: &'n str) -> Option<Self> {
        let rest = file_name.strip_prefix('v')?.strip_suffix(".hex")?;
        let (digits, rest) = rest.split_once('-').unwrap_or((rest, ""));
        let version = number(digits)?;
        let (first, name) = rest.split_once('-').unwrap_or((rest, ""));
        let wire = first
            .strip_prefix('w')
            .and_then(|w| w.split_once('.'))
            .and_then(|(line, revision)| Some((number(line)?, number(revision)?)));
        Some(Self {
            version,
            wire,
            name: if wire.is_some() { name } else { rest },
        })
    }

    /// The file name of these parts.
    pub fn file_name(&self) -> String {
        let version = format!("v{}", self.version);
        let wire = self
            .wire
            .map(|(line, revision)| format!("w{line}.{revision}"));
        let name = (!self.name.is_empty()).then(|| self.name.to_owned());
        let parts: Vec<String> = [Some(version), wire, name].into_iter().flatten().collect();
        format!("{}.hex", parts.join("-"))
    }
}

/// `digits` as a number, None for anything but digits.
fn number<N: core::str::FromStr>(digits: &str) -> Option<N> {
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    digits.parse().ok()
}

/// The format version a golden's file name states, None for a name that isn't a golden's.
pub fn version_of(file_name: &str) -> Option<u8> {
    Parts::of(file_name).map(|p| p.version)
}

/// The newest golden `name` in `dir` of `written`'s format version, up to its wire line: its file name.
fn newest(dir: &Path, written: Written, name: &str) -> Option<String> {
    goldens(dir)
        .into_iter()
        .filter_map(|(path, _)| {
            let file = path.file_name()?.to_str()?.to_owned();
            let p = Parts::of(&file)?;
            let fits =
                p.version == written.version && p.name == name && p.wire <= Some(written.wire);
            let wire = p.wire;
            fits.then_some((wire, file))
        })
        .max()
        .map(|(_, file)| file)
}

/// The goldens in `dir` with their format versions, sorted by path.
///
/// # Panics
///
/// When `dir` doesn't list.
pub fn goldens(dir: &Path) -> Vec<(PathBuf, u8)> {
    let entries = std::fs::read_dir(dir).unwrap_or_else(|e| panic!("{}: {e}", dir.display()));
    let mut out: Vec<(PathBuf, u8)> = entries
        .filter_map(Result::ok)
        .filter_map(|e| {
            let version = version_of(e.file_name().to_str()?)?;
            Some((e.path(), version))
        })
        .collect();
    out.sort();
    out
}

/// `bytes` in lower-case hex, two digits a byte.
pub fn hex(bytes: &[u8]) -> String {
    const DIGITS: &[u8; 16] = b"0123456789abcdef";
    let mut s = String::with_capacity(bytes.len().saturating_mul(2));
    for b in bytes {
        for nibble in [b >> 4, b & 0xf] {
            s.push(char::from(
                DIGITS.get(usize::from(nibble)).copied().unwrap_or(b'0'),
            ));
        }
    }
    s
}

/// Each item in hex on a line of its own.
pub fn lines<'a>(items: impl IntoIterator<Item = &'a [u8]>) -> String {
    let mut s = String::new();
    for item in items {
        s.push_str(&hex(item));
        s.push('\n');
    }
    s
}

/// The bytes of a golden's text that are blocks, in order: each line of bare hex, and each `label: hex` line whose
/// bytes start with `magic`. A labelled line of other bytes (a codec's column) is left out.
///
/// # Panics
///
/// When a line holds no hex where the format puts it.
pub fn blocks(text: &str, magic: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    for line in text.lines() {
        match line.rsplit_once(": ") {
            Some((_, h)) => {
                let bytes = unhex(h);
                if bytes.starts_with(magic) {
                    out.extend(bytes);
                }
            }
            None => out.extend(unhex(line)),
        }
    }
    out
}

/// The bytes of a line of hex.
fn unhex(line: &str) -> Vec<u8> {
    let line = line.trim();
    assert!(
        line.len().is_multiple_of(2),
        "an odd number of hex digits: {line}"
    );
    (0..line.len())
        .step_by(2)
        .map(|i| {
            let pair = line.get(i..i.saturating_add(2)).unwrap_or_default();
            u8::from_str_radix(pair, 16).unwrap_or_else(|e| panic!("not hex: {pair}: {e}"))
        })
        .collect()
}

/// `text` against golden `name` in `dir`: the newest of `written`'s format version, up to its wire line.
///
/// With `WW_TAPE_GOLDEN=update`, a text that golden doesn't hold is written first ([update]), under the name with the
/// wire line.
///
/// # Panics
///
/// When the text differs from the golden, the golden is missing, or the update refuses.
pub fn check(dir: &Path, written: Written, name: &str, text: &str) {
    let current = Parts {
        version: written.version,
        wire: Some(written.wire),
        name,
    }
    .file_name();
    let read = |file: &str| {
        std::fs::read_to_string(dir.join(file)).unwrap_or_else(|e| panic!("golden/{file}: {e}"))
    };
    if std::env::var(UPDATE_VAR).as_deref() == Ok("update")
        && newest(dir, written, name).is_none_or(|file| read(&file) != text)
        && let Err(e) = update(dir, &current, text)
    {
        panic!("{e}");
    }
    let Some(file) = newest(dir, written, name) else {
        panic!("golden/{current}: run `just tape-golden-update`");
    };
    assert!(
        text == read(&file),
        "the format changed: bytes differ from golden/{file}; `just tape-golden-update` writes them while neither the \
         format version nor the wire line of {written:?} is released"
    );
}

/// Why [update] refused.
#[derive(Debug)]
pub enum Refusal {
    /// The latest release tag holds the golden with other bytes.
    Released {
        file: String,
        tag: String,
        version: u8,
    },
    /// Git doesn't say which release is the latest, or what it holds.
    Git { what: String, error: String },
    /// The golden doesn't write.
    Write { file: String, error: std::io::Error },
}

impl core::fmt::Display for Refusal {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            Self::Released { file, tag, version } => write!(
                f,
                "golden/{file} is released in {tag} with other bytes: a reader of format version {version} reads them \
                 so. A change of them is a format change: raise ww_tape::VERSION, or ww_tape::WIRE for a compatible \
                 change of the definitions, and update again, which writes new goldens and keeps this one"
            ),
            Self::Git { what, error } => write!(
                f,
                "{what}: {error}; the update needs the release tags (`git fetch --tags`) to tell a released golden"
            ),
            Self::Write { file, error } => write!(f, "golden/{file}: {error}"),
        }
    }
}

impl std::error::Error for Refusal {}

/// Write `text` as golden `file` in `dir`, unless the latest release tag (`v*`, highest version first) holds that file
/// with other bytes.
pub fn update(dir: &Path, file: &str, text: &str) -> Result<(), Refusal> {
    let tag = latest_tag(dir)?;
    if let Some(released) = released(dir, &tag, file)?
        && released != text
    {
        return Err(Refusal::Released {
            file: file.to_owned(),
            version: version_of(file).unwrap_or_default(),
            tag,
        });
    }
    std::fs::write(dir.join(file), text).map_err(|error| Refusal::Write {
        file: file.to_owned(),
        error,
    })
}

/// The newest release tag of the repository `dir` is in.
fn latest_tag(dir: &Path) -> Result<String, Refusal> {
    let what = "listing the release tags";
    let out = git(dir, &["tag", "--list", "v*", "--sort=-v:refname"], what)?;
    if !out.status.success() {
        return Err(Refusal::Git {
            what: what.to_owned(),
            error: String::from_utf8_lossy(&out.stderr).trim().to_owned(),
        });
    }
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .next()
        .map(str::to_owned)
        .ok_or_else(|| Refusal::Git {
            what: what.to_owned(),
            error: "no tag v*".to_owned(),
        })
}

/// The text of `file` in `dir` as `tag` holds it, None where the tag has no such file.
fn released(dir: &Path, tag: &str, file: &str) -> Result<Option<String>, Refusal> {
    let what = format!("reading golden/{file} at {tag}");
    let out = git(dir, &["show", &format!("{tag}:./{file}")], &what)?;
    if out.status.success() {
        return Ok(Some(String::from_utf8_lossy(&out.stdout).into_owned()));
    }
    // a path the tag doesn't hold is the one failure that leaves the update free
    let exists = git(
        dir,
        &["cat-file", "-e", &format!("{tag}^{{commit}}")],
        &what,
    )?;
    if exists.status.success() {
        Ok(None)
    } else {
        Err(Refusal::Git {
            what,
            error: String::from_utf8_lossy(&out.stderr).trim().to_owned(),
        })
    }
}

/// Run git in `dir`, with the user's and the system's config left out.
fn git(dir: &Path, args: &[&str], what: &str) -> Result<std::process::Output, Refusal> {
    Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env(
            "GIT_CONFIG_GLOBAL",
            if cfg!(windows) { "NUL" } else { "/dev/null" },
        )
        .output()
        .map_err(|e| Refusal::Git {
            what: what.to_owned(),
            error: e.to_string(),
        })
}
