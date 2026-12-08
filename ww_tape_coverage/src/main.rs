//! `ww-tape-coverage`: the line coverage of an lcov file per workspace crate, as a Markdown table.
//!
//! `just coverage` runs the tests under cargo-llvm-cov, writes `target/coverage/lcov.info` and passes it here; CI's
//! coverage job puts the table in the job summary. A source file belongs to the crate whose `Cargo.toml` is nearest
//! above it, named by its directory, as every crate of the workspace is.
//!
//! Its item in `FEATURES.md`: `REPO-87`.

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::fs::File;
use std::io::Read as _;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

/// The usage, for `--help` and a call without its one argument.
const USAGE: &str = "Usage: ww-tape-coverage LCOV_FILE

Prints the line coverage of LCOV_FILE per crate as a Markdown table, the total last. A source file belongs to the
crate whose Cargo.toml is nearest above it. `just coverage` runs it on target/coverage/lcov.info.";

/// The largest lcov file read, in bytes: a whole workspace's report is tens of MB.
const LCOV_BYTES_MAX: u64 = 1 << 30;

/// The exit code of a call with wrong arguments.
const EXIT_USAGE: u8 = 2;

fn main() -> ExitCode {
    let args: Vec<OsString> = std::env::args_os().skip(1).collect();
    let run = match args.as_slice() {
        [flag] if flag == "-h" || flag == "--help" => Ok(USAGE.to_owned()),
        [file] if !file.to_string_lossy().starts_with('-') => table_of(Path::new(file)),
        _ => {
            #[expect(clippy::print_stderr, reason = "the binary's one usage error")]
            {
                eprintln!("ww-tape-coverage: expected one lcov file\n\n{USAGE}");
            }
            return ExitCode::from(EXIT_USAGE);
        }
    };
    match run {
        Ok(report) => {
            #[expect(clippy::print_stdout, reason = "the binary's one report")]
            {
                println!("{report}");
            }
            ExitCode::SUCCESS
        }
        Err(e) => {
            #[expect(clippy::print_stderr, reason = "the binary's one error")]
            {
                eprintln!("ww-tape-coverage: {e}");
            }
            ExitCode::FAILURE
        }
    }
}

/// Lines of source found and hit by the tests.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Lines {
    hit: u64,
    found: u64,
}

impl Lines {
    fn add(&mut self, other: Self) {
        self.hit = self.hit.saturating_add(other.hit);
        self.found = self.found.saturating_add(other.found);
    }

    /// The share hit in percent with one decimal, rounded down; `-` with no line found.
    fn percent(self) -> String {
        match u128::from(self.hit)
            .saturating_mul(1000)
            .checked_div(u128::from(self.found))
        {
            Some(permille) => format!("{}.{}%", permille / 10, permille % 10),
            None => "-".to_owned(),
        }
    }
}

/// The table of the lcov file at `path`, or why it cannot be read.
fn table_of(path: &Path) -> Result<String, String> {
    let file = File::open(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let mut text = String::new();
    file.take(LCOV_BYTES_MAX + 1)
        .read_to_string(&mut text)
        .map_err(|e| format!("{}: {e}", path.display()))?;
    if !u64::try_from(text.len()).is_ok_and(|len| len <= LCOV_BYTES_MAX) {
        return Err(format!(
            "{}: larger than {LCOV_BYTES_MAX} bytes",
            path.display()
        ));
    }
    let records = parse(&text).map_err(|e| format!("{}: {e}", path.display()))?;
    let mut crates: BTreeMap<String, Lines> = BTreeMap::new();
    for (source, lines) in records {
        crates.entry(crate_of(&source)).or_default().add(lines);
    }
    Ok(render(&crates))
}

/// Each source file of an lcov report with its lines found and hit (`SF`, `LF`, `LH`), in the report's order.
fn parse(text: &str) -> Result<Vec<(PathBuf, Lines)>, String> {
    let mut records = Vec::new();
    let mut open: Option<(PathBuf, Lines)> = None;
    for (i, line) in text.lines().enumerate() {
        let at = i.saturating_add(1);
        if let Some(source) = line.strip_prefix("SF:") {
            if open.is_some() {
                return Err(format!("line {at}: SF before end_of_record"));
            }
            open = Some((PathBuf::from(source), Lines::default()));
        } else if line == "end_of_record" {
            records.push(
                open.take()
                    .ok_or_else(|| format!("line {at}: end_of_record without SF"))?,
            );
        } else if let Some((key, value)) = line.split_once(':')
            && (key == "LF" || key == "LH")
        {
            let (_, lines) = open
                .as_mut()
                .ok_or_else(|| format!("line {at}: {key} outside a record"))?;
            let count = value
                .parse::<u64>()
                .map_err(|e| format!("line {at}: {key}: {e}"))?;
            if key == "LF" {
                lines.found = count;
            } else {
                lines.hit = count;
            }
        }
    }
    if open.is_some() {
        return Err("the last record has no end_of_record".to_owned());
    }
    Ok(records)
}

/// The crate of `source`: the directory of the nearest `Cargo.toml` above it, or `(no crate)`.
fn crate_of(source: &Path) -> String {
    source
        .ancestors()
        .skip(1)
        .find(|dir| dir.join("Cargo.toml").is_file())
        .and_then(Path::file_name)
        .map_or_else(
            || "(no crate)".to_owned(),
            |name| name.to_string_lossy().into_owned(),
        )
}

/// The Markdown table of `crates`, sorted by name, the total last.
fn render(crates: &BTreeMap<String, Lines>) -> String {
    let mut rows = vec![
        "## Line coverage per crate\n".to_owned(),
        "| Crate | Lines hit | Lines | Coverage |".to_owned(),
        "|---|---:|---:|---:|".to_owned(),
    ];
    let mut total = Lines::default();
    for (name, lines) in crates {
        total.add(*lines);
        rows.push(format!(
            "| {name} | {} | {} | {} |",
            lines.hit,
            lines.found,
            lines.percent()
        ));
    }
    rows.push(format!(
        "| **total** | {} | {} | {} |",
        total.hit,
        total.found,
        total.percent()
    ));
    rows.join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_takes_lines_found_and_hit_per_file() {
        let text = "TN:\nSF:/w/a/src/lib.rs\nFN:1,f\nLF:10\nLH:4\nend_of_record\nSF:/w/b/src/x.rs\nLH:0\nLF:3\nend_of_record\n";
        let records = parse(text).unwrap();
        assert_eq!(
            records,
            vec![
                (
                    PathBuf::from("/w/a/src/lib.rs"),
                    Lines { hit: 4, found: 10 }
                ),
                (PathBuf::from("/w/b/src/x.rs"), Lines { hit: 0, found: 3 }),
            ]
        );
    }

    #[test]
    fn parse_refuses_broken_records() {
        assert_eq!(parse("LF:3\n").unwrap_err(), "line 1: LF outside a record");
        assert_eq!(
            parse("SF:a\nSF:b\n").unwrap_err(),
            "line 2: SF before end_of_record"
        );
        assert_eq!(
            parse("end_of_record\n").unwrap_err(),
            "line 1: end_of_record without SF"
        );
        assert_eq!(
            parse("SF:a\nLF:3\n").unwrap_err(),
            "the last record has no end_of_record"
        );
        assert!(
            parse("SF:a\nLH:x\nend_of_record\n")
                .unwrap_err()
                .starts_with("line 2: LH: ")
        );
    }

    #[test]
    fn percent_rounds_down_to_one_decimal() {
        assert_eq!(Lines { hit: 2, found: 3 }.percent(), "66.6%");
        assert_eq!(Lines { hit: 3, found: 3 }.percent(), "100.0%");
        assert_eq!(Lines { hit: 0, found: 0 }.percent(), "-");
    }

    #[test]
    fn render_sorts_crates_and_ends_with_the_total() {
        let crates = BTreeMap::from([
            ("b".to_owned(), Lines { hit: 1, found: 4 }),
            ("a".to_owned(), Lines { hit: 3, found: 4 }),
        ]);
        let table = render(&crates);
        let rows: Vec<&str> = table.lines().skip(4).collect();
        assert_eq!(
            rows,
            [
                "| a | 3 | 4 | 75.0% |",
                "| b | 1 | 4 | 25.0% |",
                "| **total** | 4 | 8 | 50.0% |"
            ]
        );
    }
}
