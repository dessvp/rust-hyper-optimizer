//! What Claude needed and hydra could not give, so the next tool hydra grows is the one most
//! asked for.
//!
//! Two sources feed one log: Claude saying so (`hydra_wish`: what it wanted, and what it did
//! instead), and the server noting every call it refused or answered with nothing. `hydra
//! wishes` reads it back ranked by how often each thing came up. The log is one tab-separated
//! line per record in hydra's state directory, shared by every repository on the machine, and
//! never leaves it.

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::io::Write as _;
use std::path::{Path, PathBuf};

use crate::error::{Error, Result};

/// Characters kept of each field: a record says what it was, not everything it held.
const FIELD: usize = 160;
/// Kinds of record listed at most.
const SHOWN: usize = 25;

/// The log every repository on this machine shares.
fn log_path() -> Result<PathBuf> {
    Ok(crate::state::base()?.join("intents.tsv"))
}

/// One field on one line, cut short: tabs and newlines would break the record.
fn field(text: &str) -> String {
    let flat: String = text
        .chars()
        .map(|c| {
            if c == '\t' || c == '\n' || c == '\r' {
                ' '
            } else {
                c
            }
        })
        .collect();
    let mut cut: String = flat.trim().chars().take(FIELD).collect();
    if flat.trim().chars().count() > FIELD {
        cut.push('…');
    }
    cut
}

fn append(at: &Path, kind: &str, tool: &str, asked: &str, said: &str) -> Result<()> {
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |since| since.as_secs());
    let line = format!(
        "{secs}\t{kind}\t{}\t{}\t{}\n",
        field(tool),
        field(asked),
        field(said)
    );
    // One write of one line in append mode: records from parallel sessions never interleave.
    let mut file = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(at)?;
    file.write_all(line.as_bytes())?;
    Ok(())
}

/// Notes a tool call that was refused or found nothing. Best effort: a log that cannot be
/// written never changes the answer.
pub(crate) fn note(tool: &str, asked: &str, said: &str, refused: bool) {
    // Tests call the server too: their refusals are not Claude's.
    if cfg!(test) {
        return;
    }
    if let Ok(at) = log_path() {
        append(
            &at,
            if refused { "refused" } else { "empty" },
            tool,
            asked,
            said,
        )
        .ok();
    }
}

/// An answer that found nothing: Claude asked and got no place, no item, no hit.
pub(crate) fn found_nothing(text: &str) -> bool {
    let first = text.lines().next().unwrap_or("").trim_start();
    first.starts_with("0 ")
        || first.contains(": 0 ")
        || first.starts_with("no ")
        || first.starts_with("nothing ")
}

/// `hydra_wish`: what Claude wanted and could not get, and what it did instead.
pub(crate) fn wish(wanted: &str, instead: Option<&str>) -> Result<String> {
    record_wish(&log_path()?, wanted, instead)
}

fn record_wish(at: &Path, wanted: &str, instead: Option<&str>) -> Result<String> {
    if wanted.trim().is_empty() {
        return Err(Error::usage("say what you wanted hydra to do"));
    }
    append(at, "wish", "-", wanted, instead.unwrap_or(""))?;
    let same = read(at)
        .iter()
        // Compared as stored: a long wish is kept cut short, and must still find itself.
        .filter(|record| record.kind == "wish" && key_of(&record.asked) == key_of(&field(wanted)))
        .count();
    Ok(format!(
        "noted: asked {same} time{} so far. `hydra wishes` ranks what is asked for most; meanwhile do it the way you described.",
        if same == 1 { "" } else { "s" }
    ))
}

struct Record {
    secs: u64,
    kind: String,
    tool: String,
    asked: String,
    said: String,
}

fn read(at: &Path) -> Vec<Record> {
    let Ok(text) = std::fs::read_to_string(at) else {
        return Vec::new();
    };
    text.lines()
        .filter_map(|line| {
            let mut parts = line.splitn(5, '\t');
            Some(Record {
                secs: parts.next()?.parse().ok()?,
                kind: parts.next()?.to_owned(),
                tool: parts.next()?.to_owned(),
                asked: parts.next()?.to_owned(),
                said: parts.next().unwrap_or("").to_owned(),
            })
        })
        .collect()
}

/// What makes two records the same request: case, numbers and quoted names aside.
fn key_of(text: &str) -> String {
    let mut key = String::new();
    let mut quoted = false;
    for c in text.chars() {
        match c {
            '`' | '"' => {
                quoted = !quoted;
                if quoted {
                    key.push('…');
                }
            }
            _ if quoted => {}
            c if c.is_ascii_digit() => {
                if !key.ends_with('N') {
                    key.push('N');
                }
            }
            c => key.extend(c.to_lowercase()),
        }
    }
    key.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// `hydra wishes`: every kind of request hydra could not meet, the most frequent first.
pub(crate) fn report() -> Result<String> {
    Ok(report_of(&log_path()?))
}

fn report_of(at: &Path) -> String {
    let records = read(at);
    if records.is_empty() {
        return String::from(
            "no wishes yet: Claude records them with hydra_wish, and the server notes every refused or empty answer",
        );
    }
    // A wish is what was asked; a refusal or an empty answer is the tool and what it said.
    let mut kinds: BTreeMap<(String, String, String), (usize, u64, String)> = BTreeMap::new();
    for record in &records {
        let key = if record.kind == "wish" {
            (record.kind.clone(), String::new(), key_of(&record.asked))
        } else {
            (
                record.kind.clone(),
                record.tool.clone(),
                key_of(&record.said),
            )
        };
        let entry = kinds.entry(key).or_insert((0, 0, String::new()));
        entry.0 = entry.0.saturating_add(1);
        if record.secs >= entry.1 {
            entry.1 = record.secs;
            entry.2 = if record.kind == "wish" {
                match record.said.as_str() {
                    "" => record.asked.clone(),
                    instead => format!("{} (did instead: {instead})", record.asked),
                }
            } else {
                format!("{} → {}", record.asked, record.said)
            };
        }
    }
    let mut ranked: Vec<_> = kinds.into_iter().collect();
    ranked.sort_by(|a, b| b.1.0.cmp(&a.1.0).then(b.1.1.cmp(&a.1.1)));
    let count = |kind: &str| records.iter().filter(|record| record.kind == kind).count();
    let mut out = format!(
        "{} records: {} wishes, {} refused, {} empty. Most asked first, each with its latest case:\n",
        records.len(),
        count("wish"),
        count("refused"),
        count("empty")
    );
    for ((kind, tool, _), (times, _, latest)) in ranked.iter().take(SHOWN) {
        let what = if tool.is_empty() {
            kind.clone()
        } else {
            format!("{kind} {tool}")
        };
        writeln!(out, "  ×{times} {what}: {latest}").ok();
    }
    if ranked.len() > SHOWN {
        writeln!(out, "  … {} more kinds", ranked.len().saturating_sub(SHOWN)).ok();
    }
    out.trim_end().to_owned()
}

#[cfg(test)]
mod tests {
    use super::{append, field, found_nothing, key_of, record_wish, report_of};

    fn log(name: &str) -> std::path::PathBuf {
        let at = std::env::temp_dir().join(format!("hydra-wish-{name}-{}.tsv", std::process::id()));
        std::fs::remove_file(&at).ok();
        at
    }

    #[test]
    fn the_same_wish_in_other_words_counts_as_one_kind() {
        let at = log("same");
        record_wish(&at, "Rename the module `foo` with its file", None).unwrap();
        let said = record_wish(
            &at,
            "rename the module `bar` with its   file",
            Some("git mv and hydra_rename"),
        )
        .unwrap();
        assert!(said.starts_with("noted: asked 2 times so far"), "{said}");
        append(
            &at,
            "refused",
            "hydra_ctx",
            "{\"target\":\"Foo::bar\"}",
            "no item matches Foo::bar",
        )
        .unwrap();
        let report = report_of(&at);
        assert!(
            report.starts_with("3 records: 2 wishes, 1 refused, 0 empty."),
            "{report}"
        );
        let lines: Vec<&str> = report.lines().collect();
        assert_eq!(
            lines.get(1).copied(),
            Some(
                "  ×2 wish: rename the module `bar` with its   file (did instead: git mv and hydra_rename)"
            )
        );
        assert_eq!(
            lines.get(2).copied(),
            Some("  ×1 refused hydra_ctx: {\"target\":\"Foo::bar\"} → no item matches Foo::bar")
        );
        std::fs::remove_file(&at).ok();
    }

    #[test]
    fn a_long_wish_counts_itself() {
        let at = log("long");
        let wanted = format!(
            "hydra_check shapes for indexing should keep the index {}",
            "so it pastes as a rule ".repeat(10)
        );
        assert!(
            record_wish(&at, &wanted, None)
                .unwrap()
                .starts_with("noted: asked 1 time so far")
        );
        assert!(
            record_wish(&at, &wanted, None)
                .unwrap()
                .starts_with("noted: asked 2 times so far")
        );
        std::fs::remove_file(&at).ok();
    }

    #[test]
    fn records_stay_one_line_each() {
        assert_eq!(field("a\tb\nc"), "a b c");
        assert!(field(&"x".repeat(500)).ends_with('…'));
        assert_eq!(
            key_of("No item matches `Foo` (try 3)"),
            "no item matches … (try N)"
        );
        assert!(found_nothing("0 places in 0 files:\n"));
        assert!(found_nothing("no item matches x"));
        assert!(found_nothing(
            "find NoSuchThing: 0 items · 47 files indexed 41ms ~0 tokens"
        ));
        assert!(!found_nothing("12 places in 3 files:"));
        let at = log("empty");
        assert!(report_of(&at).starts_with("no wishes yet"));
        assert!(record_wish(&at, "  ", None).is_err());
    }
}
