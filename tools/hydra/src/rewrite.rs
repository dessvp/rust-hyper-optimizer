//! `hydra rewrite '<pattern> ==>> <replacement>' [repo] [--path P] [--apply]`: one rule, every
//! place it matches, so the cost of a refactor grows with the number of distinct patterns, not
//! with the number of places.
//!
//! A rule is Rust tokens with placeholders:
//!
//! ```text
//! $v.get($i).unwrap() ==>> $v.get($i)?
//! assert!(!$x.is_empty()) ==>> assert_ne!($x.len(), 0)
//! ```
//!
//! Matching is on token trees, the level a Rust parser starts from: a literal token matches
//! the same token, and a bracketed group matches a group with the same delimiter whose insides
//! match. A placeholder is precedence-safe by construction:
//!
//! - alone inside brackets (`($i)`, `[$i]`), it takes everything between them, comments
//!   included: the brackets are its boundary;
//! - anywhere else it is an operand, a name or literal with any `.method()`, `::path`,
//!   `[index]`, `(call)` or `?` after it, and never spans a binary operator, an assignment,
//!   `,`, `;` or a keyword. So `$a + 1` on `x * y + 1` binds `$a` to `y`, the operand `+`
//!   really applies to, and never to `x * y`. Inside a pattern it takes the shortest such run
//!   that lets the rest match; at the end of a pattern, the whole operand.
//!
//! A placeholder used twice must match the same text both times. The replacement is written with each placeholder replaced by the exact
//! source text it matched, so formatting and comments inside it are kept.
//!
//! Nothing is written unless every rewritten file still parses, and only Rust sources of a
//! repository under the gate are touched. Whether the result compiles and behaves is for the
//! compiler and the tests to say: `hydra check`, then the tests, then the gate.

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::path::Path;
use std::str::FromStr;
use std::time::Instant;

use proc_macro2::{Delimiter, TokenStream, TokenTree};

use crate::error::{Error, Result};
use crate::fingerprint::elapsed;

/// Places listed in a plan at most.
const SHOWN: usize = 12;

/// One element of a pattern: a placeholder, a token, or a group with its own pattern inside.
#[derive(Debug, Clone)]
enum Pat {
    Hole(String),
    Word(String),
    Punct(char),
    Literal(String),
    Group(Delimiter, Vec<Pat>),
}

/// A token of the source, flattened one level: its byte range, and its group's insides.
#[derive(Debug, Clone)]
struct Tok {
    tree: TokenTree,
    start: usize,
    end: usize,
    inner: Vec<Tok>,
}

/// What a rewrite is asked to do, beyond its rule.
#[derive(Default)]
pub(crate) struct Options<'a> {
    /// Only files under this path.
    pub(crate) path: Option<&'a str>,
    /// Only places starting on these lines: `src/a.rs:12,40 src/b.rs:7`, as hydra prints them.
    pub(crate) at: Option<&'a str>,
    /// What Claude expects: `places=N files=N left=N handed=N tests` (`N`, `N..M`, `..M`, `N..`).
    pub(crate) expect: Option<&'a str>,
    /// Kinds of compile error whose own suggested fix the compiler may write, instead of
    /// handing the place back: codes (`E0689 E0308`) or `all`.
    pub(crate) accept: Option<&'a str>,
    /// Plan again on the rewritten files while the rules find new places (`i + 3 + j` takes
    /// two passes), each pass compiled and tested like the first.
    pub(crate) repeat: bool,
    pub(crate) apply: bool,
}

/// A rule, parsed.
struct Rule {
    /// Every rule of the call, in order: at one place the earlier rule wins.
    rules: Vec<(Vec<Pat>, String)>,
    /// Instead of rules, the edits a lint's own suggestions make, per file: `(start, end, text)`.
    edits: Option<Edits>,
    /// Some of those edits clippy did not mark certain (`MachineApplicable`): compiling proves
    /// too little, so the tests that reach them run before anything is kept.
    uncertain: bool,
}

/// Edits per file, in the original's bytes.
type Edits = std::collections::HashMap<String, Vec<(usize, usize, String)>>;

/// Whether a match on lines `first..=last` is among the places a rewrite is scoped to: it
/// starts on a named line, or it is short and holds one no other match starts on.
fn scoped(
    only: Option<&std::collections::BTreeSet<usize>>,
    starts: &std::collections::BTreeSet<usize>,
    first: usize,
    last: usize,
) -> bool {
    only.is_none_or(|lines| {
        lines.contains(&first)
            || (last.saturating_sub(first) <= CHAIN_LINES
                && (first..=last).any(|line| lines.contains(&line) && !starts.contains(&line)))
    })
}

/// How many lines a match may span and still be scoped by a line inside it (a call chain's).
const CHAIN_LINES: usize = 4;

/// Lines per file: the rewrite touches only places that start on them (or, for a short
/// match, hold them).
type At = std::collections::HashMap<String, std::collections::BTreeSet<usize>>;

/// Which places a plan may take.
struct Scope<'a> {
    prefix: Option<&'a str>,
    at: Option<&'a At>,
}

pub(crate) fn run(
    repo: &Path,
    rule: &str,
    options: &Options<'_>,
    started: Instant,
) -> Result<String> {
    if options.apply && !repo.join("gate.sh").is_file() {
        return Err(Error::usage(
            "this repository is not under the gate: adopt it first (scripts/adopt.sh), then rewrite",
        ));
    }
    let rule = Rule {
        rules: parse_rules(rule)?,
        edits: None,
        uncertain: false,
    };
    run_rule(repo, &rule, options, started)
}

/// `suggested=<lint>`: what clippy itself suggests for that lint (the variants a catch-all arm
/// hides, the method a closure only calls), applied at every place it fires and held to the
/// compiler and the tests like a rule.
pub(crate) fn run_suggested(
    repo: &Path,
    lint: &str,
    options: &Options<'_>,
    started: Instant,
) -> Result<String> {
    if options.apply && !repo.join("gate.sh").is_file() {
        return Err(Error::usage(
            "this repository is not under the gate: adopt it first (scripts/adopt.sh), then rewrite",
        ));
    }
    if options.repeat {
        return Err(Error::usage(
            "repeat is for rules: after suggested is applied, call it again and clippy suggests anew",
        ));
    }
    let mut edits = Edits::new();
    let (suggested, firing) = crate::check::suggested_edits(repo, lint)?;
    let uncertain = suggested.iter().any(|edit| !edit.certain);
    for edit in suggested {
        edits
            .entry(edit.file)
            .or_default()
            .push((edit.start, edit.end, edit.text));
    }
    if edits.is_empty() {
        let why = if firing == 0 {
            format!("{lint} fires nowhere (hydra_check lint={lint} shows where the gate sees it)")
        } else {
            format!(
                "{lint} fires at {firing} places, and clippy's suggestion at none is one to apply: there is none, it holds a placeholder, it writes what the gate forbids (an unwrap, a cast, a `let _`), or it changes what the program does (unicode_not_nfc rewrites a literal's bytes). Write a rule from hydra_check lint={lint} shapes=true"
            )
        };
        return Ok(format!("{why} {}", elapsed(started)));
    }
    let rule = Rule {
        rules: Vec::new(),
        edits: Some(edits),
        uncertain,
    };
    run_rule(repo, &rule, options, started)
}

fn run_rule(repo: &Path, rule: &Rule, options: &Options<'_>, started: Instant) -> Result<String> {
    let expect = options.expect.map(parse_expect).transpose()?;
    let at = options.at.map(parse_at).transpose()?;
    let prefix = options.path.map(|p| p.trim_start_matches("./"));
    if let Some(prefix) = prefix
        && !repo.join(prefix).exists()
    {
        return Err(Error::usage(&format!("no file or directory at {prefix}")));
    }
    let scope = Scope {
        prefix,
        at: at.as_ref(),
    };
    let plan = plan(repo, rule, &scope, &Adjust::default())?;
    if let Some(answer) = before_writing(repo, &plan, expect.as_ref(), options.apply, started)? {
        return Ok(answer);
    }
    let tests = rule.uncertain || expect.as_ref().is_some_and(|expect| expect.tests);
    let handed = expect.as_ref().and_then(|expect| expect.handed);
    let planned = Planned {
        places: plan.total,
        files: plan.rewritten.len(),
    };
    let (mut plan, back, note) = apply_verified(
        repo,
        rule,
        &scope,
        plan,
        &Promise {
            tests,
            handed,
            fixed: expect.as_ref().and_then(|expect| expect.fixed),
            accept: options.accept.map(parse_accept),
        },
    )?;
    plan.applied = true;
    let mut out = answer(&plan, planned, &back, expect.as_ref(), started);
    if let Some(note) = note {
        write!(out, "\n{note}").ok();
    }
    lints_brought(repo, &plan, &mut out);
    format_rewritten(repo, &plan, &mut out);
    if options.repeat && plan.total > 0 {
        let promise = Promise {
            tests,
            handed: None,
            fixed: None,
            accept: options.accept.map(parse_accept),
        };
        more_passes(repo, rule, &scope, &back, &plan, &promise, &mut out);
    }
    Ok(out)
}

/// The lines `at` names, where they are after an applied plan moved lines above them.
fn moved(at: &At, plan: &Plan) -> At {
    at.iter()
        .map(|(file, lines)| {
            (
                file.clone(),
                lines
                    .iter()
                    .map(|line| plan.line_now(file, *line))
                    .collect(),
            )
        })
        .collect()
}

/// Passes after the first one, at most.
const PASSES: usize = 6;

/// Plans and applies again while the rules find places that are not just the ones the last
/// pass handed back; each pass stands on its own (a failing one puts back only its changes).
fn more_passes(
    repo: &Path,
    rule: &Rule,
    scope: &Scope<'_>,
    first_back: &[Back],
    first: &Plan,
    promise: &Promise,
    out: &mut String,
) {
    let handed_text = |plan: &Plan, back: &[Back]| -> std::collections::BTreeSet<(String, usize)> {
        back.iter()
            .map(|place| (place.file.clone(), plan.line_now(&place.file, place.line)))
            .collect()
    };
    let mut handed = handed_text(first, first_back);
    // The places `at` names, followed into the file as each pass leaves it.
    let mut at: Option<At> = scope.at.map(|at| moved(at, first));
    for pass in 2..=PASSES.saturating_add(1) {
        let started = Instant::now();
        let scope = Scope {
            prefix: scope.prefix,
            at: at.as_ref(),
        };
        let scope = &scope;
        let next = match plan(repo, rule, scope, &Adjust::default()) {
            Ok(next) => next,
            Err(error) => {
                write!(out, "\npass {pass}: {error}").ok();
                return;
            }
        };
        let new_places = next
            .rewritten
            .iter()
            .flat_map(|file| {
                file.done
                    .places
                    .iter()
                    .map(move |place| (file.path.clone(), place.line))
            })
            .filter(|place| !handed.contains(place))
            .count();
        if new_places == 0 || !next.broken.is_empty() {
            write!(out, "\npass {pass}: nothing new to rewrite, done").ok();
            return;
        }
        let planned = Planned {
            places: next.total,
            files: next.rewritten.len(),
        };
        match apply_verified(repo, rule, scope, next, promise) {
            Ok((mut done, back, note)) => {
                done.applied = true;
                writeln!(
                    out,
                    "\npass {pass}: places={} files={} handed={} fixed={} ({} kept), {}{} {}",
                    planned.places,
                    planned.files,
                    back.len(),
                    done.fixed_count(),
                    done.total,
                    done.compiles(),
                    if promise.tests { ", tests pass" } else { "" },
                    elapsed(started)
                )
                .ok();
                write_fixed(out, &done);
                write_back(out, &done, &back);
                if let Some(note) = note.filter(|note| !note.starts_with("doc tests not run")) {
                    writeln!(out, "{note}").ok();
                }
                while out.ends_with('\n') {
                    out.pop();
                }
                if done.total == 0 {
                    return;
                }
                handed = handed_text(&done, &back);
                at = at.map(|lines| moved(&lines, &done));
            }
            Err(error) => {
                write!(
                    out,
                    "\npass {pass}: {error} (the passes before it are kept)"
                )
                .ok();
                return;
            }
        }
    }
    write!(
        out,
        "\nstopped after {} passes: the rules still find places; run again to go on",
        PASSES.saturating_add(1)
    )
    .ok();
}

/// Everything decided before a file is written: a plan that would not parse, an expectation
/// the plan already contradicts, an interrupted rewrite, nothing to write, or only a plan. The
/// answer to give instead of writing, if there is one.
fn before_writing(
    repo: &Path,
    plan: &Plan,
    expect: Option<&Expect>,
    apply: bool,
    started: Instant,
) -> Result<Option<String>> {
    if !plan.broken.is_empty() {
        return Err(Error::usage(&format!(
            "nothing written: after the rewrite these would not parse ({} files):\n  {}\nmake the replacement fit every place, or narrow the rule or --path",
            plan.broken.len(),
            plan.broken
                .iter()
                .take(8)
                .cloned()
                .collect::<Vec<_>>()
                .join("\n  ")
        )));
    }
    // What the plan already knows is checked before anything is written.
    if let Some(expect) = expect {
        let missed = expect.missed_in_plan(plan);
        if !missed.is_empty() {
            return Err(Error::usage(&format!(
                "nothing written, not as expected: {}\n{}",
                missed.join(", "),
                report(plan).trim_end()
            )));
        }
    }
    // An earlier rewrite that never finished comes first: its files are not as they were.
    if apply && journal(repo)?.exists() {
        return Err(Error::usage(
            "an earlier rewrite was interrupted before it finished: undo it first (hydra rewrite --restore, or restore=true)",
        ));
    }
    if apply && plan.total == 0 {
        let mut out = report(plan);
        write!(
            out,
            "nothing to write: the rules match no place {}",
            elapsed(started)
        )
        .ok();
        return Ok(Some(out));
    }
    if !apply {
        let mut out = report(plan);
        write!(out, "plan only, nothing written · --apply to do it (the compiler then checks every place) {}", elapsed(started)).ok();
        return Ok(Some(out));
    }
    Ok(None)
}

/// The counts of the plan Claude's expectation was checked against, before any hand-back.
#[derive(Clone, Copy)]
struct Planned {
    places: usize,
    files: usize,
}

/// What the outcome is held to after writing: if it fails, every file goes back.
struct Promise {
    tests: bool,
    handed: Option<(usize, usize)>,
    fixed: Option<(usize, usize)>,
    /// The kinds Claude said yes to (`None` in the set: every kind).
    accept: Option<Accept>,
}

/// Error codes whose suggestion is accepted; empty means every code.
type Accept = std::collections::BTreeSet<String>;

/// `E0689 E0308`, or `all` (empty).
fn parse_accept(text: &str) -> Accept {
    text.split([' ', ',', ';'])
        .filter(|code| !code.is_empty() && *code != "all")
        .map(str::to_owned)
        .collect()
}

/// The code of a diagnosis, `E0689` of `[E0689] can't call …`.
fn code_of(why: &str) -> &str {
    why.strip_prefix('[')
        .and_then(|rest| rest.split_once(']'))
        .map_or("", |(code, _)| code)
}

/// The rewritten files formatted as the gate formats on a pass (rustfmt, the crate's edition,
/// the repository's `rustfmt.toml`), so a long rewritten line is never left to reflow by hand.
fn format_rewritten(repo: &Path, plan: &Plan, out: &mut String) {
    // hydra's own tests check what the matcher writes, unformatted.
    if plan.total == 0 || cfg!(test) {
        return;
    }
    // Each file in its package's edition, as cargo says it.
    let meta = crate::meta::of(repo);
    let mut formatted = 0_usize;
    for file in &plan.rewritten {
        let edition = meta
            .as_ref()
            .and_then(|meta| meta.owner_of(&file.path))
            .map_or("2021", |package| package.edition.as_str());
        let done = std::process::Command::new("rustfmt")
            .args(["--edition", edition])
            .arg(&file.path)
            .current_dir(repo)
            .stdin(std::process::Stdio::null())
            .output()
            .is_ok_and(|output| output.status.success());
        if done {
            formatted = formatted.saturating_add(1);
        }
    }
    if formatted > 0 {
        write!(
            out,
            " · {formatted} files formatted (rustfmt): the lines above are numbered as before it; hydra_check places what is there now"
        )
        .ok();
    }
}

/// What clippy says now at the rewritten places, the lints capped while verifying: the gate
/// counts these (`Self::MIN` on a crate whose minimum Rust is older brings
/// `incompatible_msrv`). Said in one line, by lint.
fn lints_brought(repo: &Path, plan: &Plan, out: &mut String) {
    if plan.total == 0 {
        return;
    }
    let lines: Vec<(String, usize, usize)> = plan
        .rewritten
        .iter()
        .flat_map(|file| {
            file.done
                .places
                .iter()
                .map(move |place| (file.path.clone(), place.new_from.0, place.new_to.0))
        })
        .collect();
    let Ok(found) = crate::check::lints_at(repo, &lines) else {
        return;
    };
    if found.is_empty() {
        write!(out, "\nthe rewritten places are lint-clean").ok();
        return;
    }
    let mut by_lint: BTreeMap<&str, Vec<String>> = BTreeMap::new();
    for (file, line, lint) in &found {
        by_lint
            .entry(lint.as_str())
            .or_default()
            .push(format!("{file}:{line}"));
    }
    let parts: Vec<String> = by_lint
        .iter()
        .map(|(lint, at)| {
            let shown: Vec<&str> = at.iter().take(3).map(String::as_str).collect();
            let more = if at.len() > shown.len() { " …" } else { "" };
            format!("{} {lint} ({}{more})", at.len(), shown.join(" "))
        })
        .collect();
    write!(
        out,
        "\nclippy now reports at the rewritten places, which the gate counts: {}",
        parts.join(" · ")
    )
    .ok();
}

/// The reply after an applied rewrite: one line when everything went as Claude expected,
/// with only what Claude did not foresee spelled out.
fn answer(
    plan: &Plan,
    planned: Planned,
    back: &[Back],
    expect: Option<&Expect>,
    started: Instant,
) -> String {
    let mut out = String::new();
    match expect {
        Some(expect) => {
            writeln!(
                out,
                "as expected: places={} files={} left={} handed={} fixed={} ({} kept), {}{} {}",
                planned.places,
                planned.files,
                plan.left_count,
                back.len(),
                plan.fixed_count(),
                plan.total,
                plan.compiles(),
                if expect.tests { ", tests pass" } else { "" },
                elapsed(started)
            )
            .ok();
            if expect.left.is_none() && plan.left_count > 0 {
                write_left(&mut out, plan);
            }
        }
        None => out.push_str(&report(plan)),
    }
    write_fixed(&mut out, plan);
    write_back(&mut out, plan, back);
    if plan.broken_before > 0 {
        writeln!(
            out,
            "{} compile errors were there before the rewrite and still are (not its doing; the gate will name them)",
            plan.broken_before
        )
        .ok();
        // A file that did not compile before was never compiled with the rewrite either.
        let unchecked: Vec<(&str, usize)> = plan
            .rewritten
            .iter()
            .filter(|file| plan.broken_files.contains(&file.path) && !file.done.places.is_empty())
            .map(|file| (file.path.as_str(), file.done.places.len()))
            .collect();
        if !unchecked.is_empty() {
            let count: usize = unchecked.iter().map(|(_, n)| n).sum();
            let files: Vec<&str> = unchecked.iter().map(|(path, _)| *path).collect();
            writeln!(
                out,
                "{count} of the kept places are in files that did not compile before ({}): the compiler could not check them",
                files.join(", ")
            )
            .ok();
        }
    }
    if expect.is_none() {
        write!(
            out,
            "rewritten, {}: {} places kept {} · next: the tests (hydra_ctx names them), then hydra_check",
            plan.compiles(),
            plan.total,
            elapsed(started)
        )
        .ok();
    }
    out.trim_end().to_owned()
}

/// The compiler's suggestions hydra wrote, grouped by the diagnosis they answer.
fn write_fixed(out: &mut String, plan: &Plan) {
    let mut groups: BTreeMap<&str, BTreeMap<&str, Vec<String>>> = BTreeMap::new();
    for file in &plan.rewritten {
        for fixed in &file.done.fixed {
            let shown = format!(
                "{}{}",
                plan.line_now(&file.path, fixed.line),
                if fixed.before.is_empty() {
                    format!(" +`{}`", one_line(&fixed.fix.text))
                } else {
                    format!(
                        " `{}`→`{}`",
                        one_line(&fixed.before),
                        one_line(&fixed.fix.text)
                    )
                }
            );
            groups
                .entry(fixed.fix.why.as_str())
                .or_default()
                .entry(file.path.as_str())
                .or_default()
                .push(shown);
        }
    }
    if groups.is_empty() {
        return;
    }
    writeln!(
        out,
        "fixed by the compiler's own suggestion ({}), so those places are kept; check the choice it made:",
        plan.fixed_count()
    )
    .ok();
    for (why, files) in &groups {
        let count: usize = files.values().map(Vec::len).sum();
        writeln!(out, "  ×{count} {why}").ok();
        for (file, edits) in files {
            writeln!(out, "      {file}: {}", edits.join(", ")).ok();
        }
    }
}

/// A place the compiler rejected, put back as it was.
struct Back {
    file: String,
    line: usize,
    /// `[code] message`, the compiler's own words.
    why: String,
    /// The compiler's notes and help for it.
    help: Vec<String>,
}

/// A kind of hand-back: the diagnosis, and what the compiler said after a tried fix.
type KindKey<'a> = (&'a str, Option<&'a str>);

/// Handed-back places grouped by what the compiler said, each group with the `at` that scopes
/// a follow-up rule to exactly its places: hydra's answer is Claude's next argument.
fn write_back(out: &mut String, plan: &Plan, back: &[Back]) {
    if back.is_empty() {
        return;
    }
    // A kind is the diagnosis and what the compiler said after a tried fix: places that need
    // different answers are never one kind.
    let mut groups: BTreeMap<KindKey<'_>, (Vec<&Back>, &[String])> = BTreeMap::new();
    for place in back {
        let then = place
            .help
            .first()
            .map(String::as_str)
            .filter(|first| first.starts_with("tried "));
        groups
            .entry((place.why.as_str(), then))
            .or_insert_with(|| (Vec::new(), &place.help))
            .0
            .push(place);
    }
    writeln!(
        out,
        "handed back {} in {} kinds: the compiler rejected them, so they are as they were. Answer a kind with a rule for just its places (at=…):",
        back.len(),
        groups.len()
    )
    .ok();
    for ((why, _), (places, help)) in &groups {
        writeln!(out, "  ×{} {why}", places.len()).ok();
        for line in help.iter().take(3) {
            writeln!(out, "      {line}").ok();
        }
        let mut by_file: BTreeMap<&str, Vec<usize>> = BTreeMap::new();
        for place in places {
            by_file
                .entry(place.file.as_str())
                .or_default()
                .push(plan.line_now(&place.file, place.line));
        }
        let at: Vec<String> = by_file
            .iter()
            .map(|(file, lines)| {
                let lines: Vec<String> = lines.iter().map(ToString::to_string).collect();
                format!("{file}:{}", lines.join(","))
            })
            .collect();
        writeln!(out, "      at: {}", at.join(" ")).ok();
    }
}

/// `src/a.rs:12,40 src/b.rs:7`: lines per file.
fn parse_at(text: &str) -> Result<At> {
    let mut at = At::new();
    for entry in text
        .split([' ', ';', '\n', '\t'])
        .filter(|entry| !entry.is_empty())
    {
        let (file, lines) = entry.rsplit_once(':').ok_or_else(|| {
            Error::usage(&format!("at: `{entry}` is not <file>:<line>[,<line>…]"))
        })?;
        let set = at
            .entry(file.trim_start_matches("./").to_owned())
            .or_default();
        for line in lines.split(',') {
            let line = line.parse().map_err(|_| {
                Error::usage(&format!("at: `{line}` in `{entry}` is not a line number"))
            })?;
            set.insert(line);
        }
    }
    if at.is_empty() {
        return Err(Error::usage("at: no places named"));
    }
    Ok(at)
}

/// What Claude expects of a rewrite, in the words hydra answers in.
#[derive(Default, Debug)]
struct Expect {
    places: Option<(usize, usize)>,
    files: Option<(usize, usize)>,
    left: Option<(usize, usize)>,
    handed: Option<(usize, usize)>,
    fixed: Option<(usize, usize)>,
    tests: bool,
}

/// `places=128 files=18 left=0..3 handed=0 tests`.
fn parse_expect(text: &str) -> Result<Expect> {
    let mut expect = Expect::default();
    for word in text.split([' ', ',', ';']).filter(|word| !word.is_empty()) {
        if word == "tests" {
            expect.tests = true;
            continue;
        }
        if word == "compiles" {
            continue; // always checked
        }
        let (key, value) = word.split_once('=').ok_or_else(|| {
            Error::usage(&format!("expect: `{word}` is not key=N; the keys are places files left handed fixed, and the words tests compiles"))
        })?;
        let range = parse_range(value).ok_or_else(|| {
            Error::usage(&format!("expect: `{value}` is not N, N..M, ..M or N.."))
        })?;
        match key {
            "places" => expect.places = Some(range),
            "files" => expect.files = Some(range),
            "left" => expect.left = Some(range),
            "handed" => expect.handed = Some(range),
            "fixed" => expect.fixed = Some(range),
            other => {
                return Err(Error::usage(&format!(
                    "expect: no key `{other}`; the keys are places files left handed fixed, and the words tests compiles"
                )));
            }
        }
    }
    Ok(expect)
}

/// `N`, `N..M` (both included), `..M`, `N..`.
fn parse_range(text: &str) -> Option<(usize, usize)> {
    match text.split_once("..") {
        None => text.parse().ok().map(|n| (n, n)),
        Some((low, high)) => {
            let low = if low.is_empty() { 0 } else { low.parse().ok()? };
            let high = if high.is_empty() {
                usize::MAX
            } else {
                high.parse().ok()?
            };
            (low <= high).then_some((low, high))
        }
    }
}

fn within(range: Option<(usize, usize)>, value: usize) -> bool {
    range.is_none_or(|(low, high)| low <= value && value <= high)
}

fn shown_range((low, high): (usize, usize)) -> String {
    match (low, high) {
        _ if low == high => low.to_string(),
        (0, high) => format!("..{high}"),
        (low, usize::MAX) => format!("{low}.."),
        _ => format!("{low}..{high}"),
    }
}

impl Expect {
    /// Each expectation the plan already contradicts, `key: expected N, is M`.
    fn missed_in_plan(&self, plan: &Plan) -> Vec<String> {
        [
            ("places", self.places, plan.total),
            ("files", self.files, plan.rewritten.len()),
            ("left", self.left, plan.left_count),
        ]
        .into_iter()
        .filter(|(_, range, value)| !within(*range, *value))
        .filter_map(|(key, range, value)| {
            range.map(|range| format!("{key} expected {}, is {value}", shown_range(range)))
        })
        .collect()
    }
}

/// A bound on the rounds of compile and hand back, a guard only: every round hands back at
/// least one more place or stops, and cargo shows one layer of dependent crates per round.
const ROUNDS: usize = 64;

/// Set when hydra runs as cargo's workspace wrapper for the compile check.
pub(crate) const CAP_LINTS: &str = "HYDRA_RUSTC_CAP_LINTS";

/// Runs the rustc call cargo hands its wrapper, with `--cap-lints=warn` added.
pub(crate) fn rustc_capped(args: &[String]) -> std::process::ExitCode {
    #[cfg(unix)]
    use std::io::Write as _;
    let Some((rustc, rest)) = args.split_first() else {
        return std::process::ExitCode::from(2);
    };
    let mut command = std::process::Command::new(rustc);
    command
        .args(rest)
        .arg("--cap-lints=warn")
        .env_remove(CAP_LINTS);
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        let error = command.exec();
        writeln!(std::io::stderr(), "hydra: could not run {rustc}: {error}").ok();
        std::process::ExitCode::from(2)
    }
    #[cfg(not(unix))]
    {
        match command.status() {
            Ok(status) => {
                std::process::ExitCode::from(u8::try_from(status.code().unwrap_or(2)).unwrap_or(2))
            }
            Err(_) => std::process::ExitCode::from(2),
        }
    }
}

/// Writes the plan, lets the compiler judge it, and hands back exactly the places it rejects,
/// until the workspace compiles; then holds the outcome to the promise. Anything it cannot pin
/// on a rewritten place, or a broken promise, puts every file back as it was.
fn apply_verified(
    repo: &Path,
    rule: &Rule,
    scope: &Scope<'_>,
    first: Plan,
    promise: &Promise,
) -> Result<(Plan, Vec<Back>, Option<String>)> {
    let originals: Vec<(String, String)> = first
        .rewritten
        .iter()
        .map(|file| (file.path.clone(), file.original.clone()))
        .collect();
    // Before the first write: what every file was, so a run killed half-way can be undone.
    journal_write(repo, &originals)?;
    let outcome = verify_rounds(repo, rule, scope, first, &originals, promise.accept.as_ref()).and_then(|(plan, back)| {
        if !within(promise.handed, back.len()) {
            let mut seen = String::new();
            write_back(&mut seen, &plan, &back);
            return Err(Error::usage(&format!(
                "nothing kept, every file is as it was: handed expected {}, the compiler rejected {}\n{}",
                promise.handed.map_or_else(String::new, shown_range),
                back.len(),
                seen.trim_end()
            )));
        }
        if !within(promise.fixed, plan.fixed_count()) {
            let mut seen = String::new();
            write_fixed(&mut seen, &plan);
            return Err(Error::usage(&format!(
                "nothing kept, every file is as it was: fixed expected {}, the compiler's suggestions fixed {}\n{}",
                promise.fixed.map_or_else(String::new, shown_range),
                plan.fixed_count(),
                seen.trim_end()
            )));
        }
        let mut note = None;
        if promise.tests {
            let Tested { failed, note: told } = cargo_test(repo)?;
            note = told;
            if !failed.is_empty() {
                // Only what the rewrite broke counts: the same tests on the originals first.
                write_originals(repo, &originals)?;
                let before = cargo_test(repo)?.failed;
                write_plan(repo, &plan, &originals)?;
                let new: Vec<&String> = failed.iter().filter(|name| !before.contains(name)).collect();
                if !new.is_empty() {
                    return Err(Error::usage(&format!(
                        "nothing kept, every file is as it was: it compiles, but {} tests fail with it that passed without it:\n  {}",
                        new.len(),
                        new.iter().take(SHOWN).map(|name| name.as_str()).collect::<Vec<_>>().join("\n  ")
                    )));
                }
                let already = format!(
                    "{} tests fail with and without the rewrite (not its doing): {}",
                    failed.len(),
                    failed.iter().take(6).cloned().collect::<Vec<_>>().join(", ")
                );
                note = Some(note.map_or_else(|| already.clone(), |told| format!("{told}\n{already}")));
            }
        }
        Ok((plan, back, note))
    });
    if outcome.is_err() {
        write_all(
            repo,
            originals
                .iter()
                .map(|(path, text)| (path.as_str(), text.as_str())),
        )?;
    }
    if let Ok(at) = journal(repo) {
        std::fs::remove_file(at).ok();
    }
    outcome
}

fn verify_rounds(
    repo: &Path,
    rule: &Rule,
    scope: &Scope<'_>,
    first: Plan,
    originals: &[(String, String)],
    accept: Option<&Accept>,
) -> Result<(Plan, Vec<Back>)> {
    let mut lessons = Lessons {
        accept,
        ..Lessons::default()
    };
    let mut plan = first;
    // The errors the code had before the rewrite, by file and diagnosis: found once, when an
    // error no rewritten place explains first shows.
    let mut before: Option<std::collections::HashMap<(String, String), usize>> = None;
    for _round in 0..ROUNDS {
        write_plan(repo, &plan, originals)?;
        let mut errors = cargo_check(repo)?;
        if errors.iter().any(|error| blame(&plan, error).is_empty()) {
            if before.is_none() {
                write_originals(repo, originals)?;
                let mut counts = std::collections::HashMap::new();
                for error in cargo_check(repo)? {
                    let count = counts.entry((error.file, error.text)).or_insert(0_usize);
                    *count = count.saturating_add(1);
                }
                write_plan(repo, &plan, originals)?;
                before = Some(counts);
            }
            if let Some(counts) = &before {
                let mut left = counts.clone();
                errors.retain(|error| {
                    match left.get_mut(&(error.file.clone(), error.text.clone())) {
                        Some(count) if *count > 0 => {
                            *count = count.saturating_sub(1);
                            false
                        }
                        _ => true,
                    }
                });
                plan.broken_before = counts.values().sum();
                plan.broken_files = counts.keys().map(|(file, _)| file.clone()).collect();
            }
        }
        if errors.is_empty() {
            return Ok((plan, lessons.back));
        }
        let mut unexplained: Vec<String> = Vec::new();
        let mut learned = 0_usize;
        lessons.fixed_now.clear();
        for error in errors {
            match lessons.learn(&plan, &error) {
                None => unexplained.push(format!(
                    "  {}:{}: {}",
                    error.file,
                    error.line,
                    one_line(&error.text)
                )),
                Some(true) => learned = learned.saturating_add(1),
                Some(false) => {}
            }
        }
        if !unexplained.is_empty() || learned == 0 {
            unexplained.truncate(6);
            return Err(Error::usage(&format!(
                "nothing kept, every file is as it was: the rewrite broke the code where no rewritten place explains it (errors it had before are left out; where the code did not compile before, a crate that depends on the broken one could not be compared: fix those errors first):\n{}",
                unexplained.join("\n")
            )));
        }
        // Plan again from the originals, with what the compiler said.
        write_originals(repo, originals)?;
        plan = self::plan(repo, rule, scope, &lessons.adjust)?;
    }
    Err(Error::usage(&format!(
        "nothing kept, every file is as it was: still not compiling after {ROUNDS} rounds of handing places back; narrow the rule or --path"
    )))
}

/// A place by its file and its byte offset in the original.
type PlaceKey = (String, usize);

/// What the compiler has taught a rewrite so far.
#[derive(Default)]
struct Lessons<'a> {
    accept: Option<&'a Accept>,
    adjust: Adjust,
    back: Vec<Back>,
    /// Places a suggestion was written for in an earlier round: another error hands them back.
    tried: std::collections::HashSet<PlaceKey>,
    /// Fixes taken back from a function their error broke, with that error, to say so later.
    withdrawn: std::collections::HashMap<PlaceKey, (Fix, String)>,
    /// Places fixed, or whose function had fixes taken back, in this very round: their other
    /// errors came from the same compile, and the next round will say what still holds.
    fixed_now: std::collections::HashSet<PlaceKey>,
}

impl Lessons<'_> {
    /// Takes one compile error: `None` when no rewritten place accounts for it, `Some(true)`
    /// when it changed what the next round writes, `Some(false)` when it waits for that round.
    fn learn(&mut self, plan: &Plan, error: &crate::check::Compiled) -> Option<bool> {
        let due = blame(plan, error);
        if due.is_empty() {
            return None;
        }
        let accepted = self
            .accept
            .is_some_and(|codes| codes.is_empty() || codes.contains(code_of(&error.text)));
        let single = match due.as_slice() {
            [(file, place)] => Some(((*file).to_owned(), place.start)),
            _ => None,
        };
        if due
            .iter()
            .any(|(file, place)| self.fixed_now.contains(&((*file).to_owned(), place.start)))
        {
            // Two ambiguous bindings in one place: each gets its fix in the same round.
            if accepted
                && let Some(key) = &single
                && let Some(fixes) = suggestion_for(plan, error, key.1)
            {
                self.write_fixes(fixes);
            }
            return Some(false);
        }
        // An error found by function, where earlier fixes sit: take those fixes back first.
        if due.len() > 1 && self.withdraw(&due, &error.text) {
            self.settle(&due);
            return Some(true);
        }
        // A fix written for another place of the same function is the newest change there,
        // and a binding it typed reaches every line of the body: suspect it before the place.
        let others = fixed_in_function(plan, error, single.as_ref().map(|key| key.1));
        if !others.is_empty() {
            let refs: Vec<(&str, &Place)> =
                others.iter().map(|(file, place)| (*file, *place)).collect();
            if self.withdraw(&refs, &error.text) {
                self.settle(&refs);
                self.settle(&due);
                return Some(true);
            }
        }
        if accepted
            && let Some(key) = single
            && !self.tried.contains(&key)
            && let Some(fixes) = suggestion_for(plan, error, key.1)
        {
            self.write_fixes(fixes);
            self.tried.insert(key.clone());
            self.fixed_now.insert(key);
            return Some(true);
        }
        let mut learned = false;
        for (file, place) in due {
            learned |= self.hand_back(file, place, error);
        }
        Some(learned)
    }

    /// These places changed this round: their other errors wait for the next one.
    fn settle(&mut self, places: &[(&str, &Place)]) {
        for (file, place) in places {
            self.fixed_now.insert(((*file).to_owned(), place.start));
        }
    }

    fn write_fixes(&mut self, fixes: Vec<(String, Fix)>) {
        for (path, fix) in fixes {
            // Two errors about one binding bring the same edit: it is written once.
            let known = self.adjust.fixes.entry(path).or_default();
            if !known
                .iter()
                .any(|old| old.start == fix.start && old.end == fix.end && old.text == fix.text)
            {
                known.push(fix);
            }
        }
    }

    /// Takes back every fix written for these places; whether there was one.
    fn withdraw(&mut self, due: &[(&str, &Place)], then: &str) -> bool {
        let mut took = false;
        for (file, place) in due {
            if let Some(fixes) = self.adjust.fixes.get_mut(*file) {
                let mut kept = Vec::new();
                for fix in fixes.drain(..) {
                    if fix.for_place == place.start {
                        self.withdrawn
                            .insert(((*file).to_owned(), place.start), (fix, then.to_owned()));
                        took = true;
                    } else {
                        kept.push(fix);
                    }
                }
                *fixes = kept;
            }
        }
        took
    }

    /// Puts the place back as it was, with its suggestions, saying what the first error was,
    /// what was tried, and what the compiler said then; whether it was not back already.
    fn hand_back(&mut self, file: &str, place: &Place, error: &crate::check::Compiled) -> bool {
        if !self
            .adjust
            .excluded
            .entry(file.to_owned())
            .or_default()
            .insert(place.start)
        {
            return false;
        }
        let mut mine: Option<(Fix, String)> = None;
        if let Some(fixes) = self.adjust.fixes.get_mut(file) {
            fixes.retain(|fix| {
                let is_mine = fix.for_place == place.start;
                if is_mine && mine.is_none() {
                    mine = Some((fix.clone(), error.text.clone()));
                }
                !is_mine
            });
        }
        let mine = mine.or_else(|| self.withdrawn.remove(&(file.to_owned(), place.start)));
        let (why, help) = match mine {
            Some((fix, then)) => (
                fix.why.clone(),
                std::iter::once(format!(
                    "tried the compiler's `{}`, then: {then}",
                    one_line(&fix.text)
                ))
                .chain(error.detail.iter().cloned())
                .collect(),
            ),
            None => (error.text.clone(), error.detail.clone()),
        };
        self.back.push(Back {
            file: file.to_owned(),
            line: place.line,
            why,
            help,
        });
        true
    }
}

/// The places of the error's function that carry a written fix, other than `except`.
fn fixed_in_function<'a>(
    plan: &'a Plan,
    error: &crate::check::Compiled,
    except: Option<usize>,
) -> Vec<(&'a str, &'a Place)> {
    let Some(file) = plan.rewritten.iter().find(|file| file.path == error.file) else {
        return Vec::new();
    };
    if file.done.fixed.is_empty() {
        return Vec::new();
    }
    let Some((from, to)) = usize::try_from(error.line)
        .ok()
        .and_then(|line| enclosing_fn(&file.done.text, line))
    else {
        return Vec::new();
    };
    file.done
        .places
        .iter()
        .filter(|place| {
            Some(place.start) != except && from <= place.new_from.0 && place.new_to.0 <= to
        })
        .filter(|place| {
            file.done
                .fixed
                .iter()
                .any(|fixed| fixed.fix.for_place == place.start)
        })
        .map(|place| (file.path.as_str(), place))
        .collect()
}

/// The compiler's suggestion for an error, as edits of the originals: only when every edit is
/// in a file the plan rewrote and outside every edit already made there.
fn suggestion_for(
    plan: &Plan,
    error: &crate::check::Compiled,
    for_place: usize,
) -> Option<Vec<(String, Fix)>> {
    if error.suggested.is_empty() {
        return None;
    }
    error
        .suggested
        .iter()
        .map(|edit| {
            let file = plan.rewritten.iter().find(|file| file.path == edit.file)?;
            let (start, end) = file.done.original_range(edit.start, edit.end)?;
            Some((
                edit.file.clone(),
                Fix {
                    start,
                    end,
                    text: edit.text.clone(),
                    for_place,
                    why: error.text.clone(),
                },
            ))
        })
        .collect()
}

/// The rewritten places a compile error is due to: the one whose span holds its line and
/// column, else the first on its line, else every place in the function the error is in. Rust
/// infers types within one function body, so a rewrite that changes an inferred type shows up
/// at other lines of the same body. An error outside every function with a place is not one.
fn blame<'a>(plan: &'a Plan, error: &crate::check::Compiled) -> Vec<(&'a str, &'a Place)> {
    let Some(file) = plan.rewritten.iter().find(|file| file.path == error.file) else {
        return Vec::new();
    };
    let (Ok(line), Ok(column)) = (usize::try_from(error.line), usize::try_from(error.column))
    else {
        return Vec::new();
    };
    let at = (line, column);
    let path = file.path.as_str();
    let places = &file.done.places;
    if let Some(place) = places
        .iter()
        .find(|place| place.new_from <= at && at <= place.new_to)
        .or_else(|| {
            places
                .iter()
                .find(|place| place.new_from.0 <= line && line <= place.new_to.0)
        })
    {
        return vec![(path, place)];
    }
    let Some((from, to)) = enclosing_fn(&file.done.text, line) else {
        return Vec::new();
    };
    places
        .iter()
        .filter(|place| from <= place.new_from.0 && place.new_to.0 <= to)
        .map(|place| (path, place))
        .collect()
}

/// The lines of the innermost function body around `line`, in this source.
fn enclosing_fn(source: &str, line: usize) -> Option<(usize, usize)> {
    struct Fns(Vec<(usize, usize)>);
    impl Fns {
        fn add(&mut self, from: proc_macro2::Span, to: proc_macro2::Span) {
            self.0.push((from.start().line, to.end().line));
        }
    }
    impl<'ast> syn::visit::Visit<'ast> for Fns {
        fn visit_item_fn(&mut self, node: &'ast syn::ItemFn) {
            self.add(node.sig.fn_token.span, node.block.brace_token.span.close());
            syn::visit::visit_item_fn(self, node);
        }
        fn visit_impl_item_fn(&mut self, node: &'ast syn::ImplItemFn) {
            self.add(node.sig.fn_token.span, node.block.brace_token.span.close());
            syn::visit::visit_impl_item_fn(self, node);
        }
        fn visit_trait_item_fn(&mut self, node: &'ast syn::TraitItemFn) {
            if let Some(block) = &node.default {
                self.add(node.sig.fn_token.span, block.brace_token.span.close());
            }
            syn::visit::visit_trait_item_fn(self, node);
        }
    }
    let file = syn::parse_file(source).ok()?;
    let mut fns = Fns(Vec::new());
    syn::visit::Visit::visit_file(&mut fns, &file);
    fns.0
        .into_iter()
        .filter(|(from, to)| *from <= line && line <= *to)
        .min_by_key(|(from, to)| to.saturating_sub(*from))
}

/// Every file the first plan touched, as it was.
fn write_originals(repo: &Path, originals: &[(String, String)]) -> Result<()> {
    write_all(
        repo,
        originals
            .iter()
            .map(|(path, text)| (path.as_str(), text.as_str())),
    )
}

/// Every file the first plan touched: rewritten if this plan still has places in it, else as it was.
fn write_plan(repo: &Path, plan: &Plan, originals: &[(String, String)]) -> Result<()> {
    write_all(
        repo,
        originals.iter().map(|(path, original)| {
            let text = plan
                .rewritten
                .iter()
                .find(|file| &file.path == path)
                .map_or(original.as_str(), |file| file.done.text.as_str());
            (path.as_str(), text)
        }),
    )
}

/// The program cargo runs in place of rustc for the compile check: hydra itself.
#[cfg(not(test))]
fn wrapper() -> Result<std::path::PathBuf> {
    Ok(std::env::current_exe()?)
}

/// In unit tests the running binary is the test harness, so the same wrapper as a script.
#[cfg(test)]
fn wrapper() -> Result<std::path::PathBuf> {
    static MADE: std::sync::OnceLock<Option<std::path::PathBuf>> = std::sync::OnceLock::new();
    MADE.get_or_init(|| {
        let at = std::env::temp_dir().join(format!("hydra-test-wrapper-{}.sh", std::process::id()));
        std::fs::write(&at, "#!/bin/sh\nexec \"$@\" --cap-lints=warn\n").ok()?;
        std::process::Command::new("chmod")
            .arg("+x")
            .arg(&at)
            .status()
            .ok()?;
        Some(at)
    })
    .clone()
    .ok_or_else(|| Error::external("could not write the test wrapper"))
}

/// hydra's own build directory for the compile check, beside the project's.
fn verify_dir(repo: &Path) -> std::path::PathBuf {
    std::env::var_os("CARGO_TARGET_DIR").map_or_else(
        || repo.join("target").join("hydra-verify"),
        |dir| std::path::PathBuf::from(dir).join("hydra-verify"),
    )
}

/// Where an applied rewrite records the files as they were, until it is kept or undone.
/// In hydra's state directory for this repository: hydra writes nothing else into a repository,
/// and `cargo clean` must not lose it.
fn journal(repo: &Path) -> Result<std::path::PathBuf> {
    Ok(crate::state::dir_for(repo)?.join("rewrite.journal"))
}

/// `<path>\0<byte length>\0<text>` per file: no escaping, read back exactly.
fn journal_write(repo: &Path, originals: &[(String, String)]) -> Result<()> {
    let at = journal(repo)?;
    if at.exists() {
        return Err(Error::usage(
            "an earlier rewrite was interrupted before it finished: undo it first (hydra rewrite --restore, or restore=true)",
        ));
    }
    let mut out = String::new();
    for (path, text) in originals {
        write!(out, "{path}\0{}\0{text}", text.len()).ok();
    }
    if let Some(dir) = at.parent() {
        std::fs::create_dir_all(dir)?;
    }
    // Whole or not at all: a record cut short by a kill could not be read back.
    let partial = at.with_extension("partial");
    std::fs::write(&partial, out)?;
    std::fs::rename(&partial, &at)?;
    Ok(())
}

/// Puts back every file an interrupted rewrite recorded, then forgets the record.
pub(crate) fn restore(repo: &Path) -> Result<String> {
    let at = journal(repo)?;
    let Ok(record) = std::fs::read_to_string(&at) else {
        return Ok("nothing to restore: no rewrite was interrupted".to_owned());
    };
    let mut files: Vec<(&str, &str)> = Vec::new();
    let mut rest = record.as_str();
    while !rest.is_empty() {
        let parsed = rest.split_once('\0').and_then(|(path, tail)| {
            let (len, tail) = tail.split_once('\0')?;
            let len: usize = len.parse().ok()?;
            Some((path, tail.get(..len)?, tail.get(len..)?))
        });
        let Some((path, text, tail)) = parsed else {
            return Err(Error::external(&format!(
                "the rewrite record {} is damaged; restore by hand (git)",
                at.display()
            )));
        };
        files.push((path, text));
        rest = tail;
    }
    write_all(repo, files.iter().copied())?;
    std::fs::remove_file(&at)?;
    Ok(format!(
        "restored {} files to what they were before the interrupted rewrite",
        files.len()
    ))
}

fn write_all<'a>(repo: &Path, files: impl Iterator<Item = (&'a str, &'a str)>) -> Result<()> {
    for (path, text) in files {
        let full = repo.join(path);
        let partial = full.with_extension(format!("rs.hydra-{}", std::process::id()));
        std::fs::write(&partial, text)?;
        std::fs::rename(&partial, &full)?;
    }
    Ok(())
}

/// The compile errors of the whole workspace, every target, with lints capped: the question
/// is whether the code compiles, not whether it is clean. The project's own flags stay (hydra
/// wraps rustc rather than replacing RUSTFLAGS), every crate is tried (`--keep-going`), and the
/// build directory is hydra's own, so the project's normal build stays warm.
fn cargo_check(repo: &Path) -> Result<Vec<crate::check::Compiled>> {
    let target = verify_dir(repo);
    let output = std::process::Command::new("cargo")
        .current_dir(repo)
        .args([
            "check",
            "--workspace",
            "--all-targets",
            "--all-features",
            "--keep-going",
            "--message-format=json",
            "-q",
        ])
        .env("RUSTC_WORKSPACE_WRAPPER", wrapper()?)
        .env(CAP_LINTS, "1")
        .env("CARGO_TARGET_DIR", target)
        .stdin(std::process::Stdio::null())
        .output()?;
    let stdout = String::from_utf8_lossy(&output.stdout);
    let errors = crate::check::compile_errors(&stdout, repo);
    if errors.is_empty() && !output.status.success() {
        let why = String::from_utf8_lossy(&output.stderr);
        // Cargo's own manifest lints (`[lints.cargo]`) run after every crate compiled, and
        // `--cap-lints` does not reach them: the code compiles, the gate judges the lint.
        if finalize_only(&why) {
            return Ok(errors);
        }
        let first = why
            .lines()
            .find(|line| line.starts_with("error"))
            .unwrap_or("cargo check failed");
        return Err(Error::external(&format!(
            "nothing kept, every file is as it was: cargo check failed before compiling: {first}"
        )));
    }
    Ok(errors)
}

/// What the tests said with the rewrite in place.
pub(crate) struct Tested {
    pub(crate) failed: Vec<String>,
    /// What was not run, and why, when cargo could not run everything.
    note: Option<String>,
}

/// Every test of the workspace with the rewrite in place, built the way the compile check
/// built (the project's flags, lints capped, hydra's build directory).
fn cargo_test(repo: &Path) -> Result<Tested> {
    let mut command = lints_capped(repo)?;
    command.args([
        "test",
        "--workspace",
        "--all-features",
        "--no-fail-fast",
        "-q",
    ]);
    // A test that hangs is stopped at the limit, and named as hanging: never waited on.
    let output = crate::background::output_within(
        &mut command,
        std::time::Duration::from_secs(crate::test::RUN_SECONDS),
    )?;
    let stdout = String::from_utf8_lossy(&output.stdout);
    let mut failed = failed_tests(&stdout);
    if output.timed_out {
        failed.push(format!(
            "(timed out) cargo test ran past {}s: a test hangs",
            crate::test::RUN_SECONDS
        ));
    }
    if !failed.is_empty() || output.success {
        let note = Some(ran(crate::test::passed(&stdout)));
        return Ok(Tested { failed, note });
    }
    let why = String::from_utf8_lossy(&output.stderr);
    if finalize_only(&why) {
        // Cargo runs no test while a `[lints.cargo]` lint fails: run the test binaries here.
        return test_binaries(repo);
    }
    let first = why
        .lines()
        .find(|line| line.starts_with("error"))
        .unwrap_or("cargo test failed");
    Ok(Tested {
        failed: vec![format!("(no test named) {first}")],
        note: None,
    })
}

/// What a passing test run covered, said with how it was built: lints capped, so a lint the
/// gate denies in a test target is the gate's to report, not this answer's.
fn ran(passed: usize) -> String {
    format!("{passed} tests passed, built with lints capped (the gate builds them with its lints)")
}

/// The failure is only cargo's manifest lints, which run after every crate compiled.
pub(crate) fn finalize_only(stderr: &str) -> bool {
    stderr.contains("could not finalize") && !stderr.contains("could not compile")
}

fn cargo(repo: &Path, args: &[&str]) -> Result<std::process::Output> {
    Ok(lints_capped(repo)?.args(args).output()?)
}

/// A `cargo` run in `repo` that builds with lints capped, in hydra's own target directory:
/// whether code compiles and tests pass, not what the gate's lints say of it.
pub(crate) fn lints_capped(repo: &Path) -> Result<std::process::Command> {
    let mut command = std::process::Command::new("cargo");
    command
        .current_dir(repo)
        .env("RUSTC_WORKSPACE_WRAPPER", wrapper()?)
        .env(CAP_LINTS, "1")
        .env("CARGO_TARGET_DIR", verify_dir(repo))
        .stdin(std::process::Stdio::null());
    Ok(command)
}

/// `test <name> ... FAILED`, or under `-q` the `---- <name> stdout ----` block of a failure.
pub(crate) fn failed_tests(stdout: &str) -> Vec<String> {
    let mut failed: Vec<String> = stdout
        .lines()
        .filter_map(|line| {
            line.strip_prefix("test ")
                .and_then(|rest| rest.strip_suffix(" ... FAILED"))
                .or_else(|| line.strip_prefix("---- ")?.strip_suffix(" stdout ----"))
        })
        .map(str::to_owned)
        .collect();
    failed.sort();
    failed.dedup();
    failed
}

/// Builds the test binaries and runs each one, all at once, from its package's directory as
/// cargo would. Doc tests need cargo itself, so they are named as not run.
/// A test binary that runs longer than this has a test that hangs: it is stopped.
const TEST_BINARY_SECONDS: u64 = 300;

pub(crate) fn test_binaries(repo: &Path) -> Result<Tested> {
    test_binaries_within(repo, TEST_BINARY_SECONDS)
}

/// The same, each binary stopped after `limit` seconds.
pub(crate) fn test_binaries_within(repo: &Path, limit: u64) -> Result<Tested> {
    let output = cargo(
        repo,
        &[
            "test",
            "--workspace",
            "--all-features",
            "--no-run",
            "--message-format=json",
            "-q",
        ],
    )?;
    let stdout = String::from_utf8_lossy(&output.stdout);
    let binaries: Vec<(String, std::path::PathBuf)> = stdout
        .lines()
        .filter_map(|line| {
            let value: serde_json::Value = serde_json::from_str(line).ok()?;
            if value.get("reason")?.as_str()? != "compiler-artifact"
                || value.pointer("/profile/test")?.as_bool() != Some(true)
            {
                return None;
            }
            let executable = value.get("executable")?.as_str()?.to_owned();
            let package = Path::new(value.get("manifest_path")?.as_str()?)
                .parent()?
                .to_path_buf();
            Some((executable, package))
        })
        .collect();
    if binaries.is_empty() {
        return Ok(Tested {
            failed: vec!["(no test named) no test binary could be built".to_owned()],
            note: None,
        });
    }
    let libraries = library_path(repo, &binaries);
    let runs: Vec<(Vec<String>, usize)> = {
        use rayon::prelude::*;
        binaries
            .par_iter()
            .map(|(executable, package)| {
                let mut command = std::process::Command::new(executable);
                command
                    .arg("-q")
                    .current_dir(package)
                    .env("CARGO_MANIFEST_DIR", package)
                    // What cargo puts on the library path for a test run: the compiler's own
                    // libraries and the build's dependencies (a proc-macro crate needs both).
                    .env("DYLD_FALLBACK_LIBRARY_PATH", &libraries)
                    .env("LD_LIBRARY_PATH", &libraries)
                    // A test that runs cargo itself must not inherit hydra's wrapper.
                    .env_remove("RUSTC_WORKSPACE_WRAPPER")
                    .env_remove(CAP_LINTS)
                    .stdin(std::process::Stdio::null());
                match crate::background::output_within(
                    &mut command,
                    std::time::Duration::from_secs(limit),
                ) {
                    Ok(run) => {
                        let text = String::from_utf8_lossy(&run.stdout);
                        let mut failed = failed_tests(&text);
                        if run.timed_out {
                            failed.push(format!(
                                "(timed out) {executable} ran past {limit}s: a test hangs"
                            ));
                        } else if failed.is_empty() && !run.success {
                            failed.push(format!("(no test named) {executable} failed"));
                        }
                        (failed, crate::test::passed(&text))
                    }
                    Err(error) => (vec![format!("(no test named) {executable}: {error}")], 0),
                }
            })
            .collect::<Vec<_>>()
    };
    let passed: usize = runs.iter().map(|(_, passed)| passed).sum();
    let failed: Vec<String> = runs.into_iter().flat_map(|(failed, _)| failed).collect();
    Ok(Tested {
        failed,
        note: Some(format!(
            "{}; doc tests not run: the project's [lints.cargo] stop cargo before them, so hydra ran the {} test binaries itself and the gate runs the rest",
            ran(passed),
            binaries.len()
        )),
    })
}

/// The library directories a test binary needs, as cargo sets them: the toolchain's `lib`, and
/// each binary's own directory and its `deps`, then whatever the variables held already.
pub(crate) fn library_path(
    repo: &Path,
    binaries: &[(String, std::path::PathBuf)],
) -> std::ffi::OsString {
    let mut dirs: Vec<std::path::PathBuf> = Vec::new();
    if let Ok(output) = std::process::Command::new("rustc")
        .current_dir(repo)
        .args(["--print", "sysroot"])
        .output()
    {
        let sysroot = String::from_utf8_lossy(&output.stdout).trim().to_owned();
        if !sysroot.is_empty() {
            let sysroot = std::path::PathBuf::from(sysroot);
            // `libstd` for the host lives under rustlib, by target triple.
            if let Ok(version) = std::process::Command::new("rustc")
                .current_dir(repo)
                .arg("-vV")
                .output()
            {
                let text = String::from_utf8_lossy(&version.stdout).into_owned();
                if let Some(host) = text.lines().find_map(|line| line.strip_prefix("host: ")) {
                    dirs.push(
                        sysroot
                            .join("lib")
                            .join("rustlib")
                            .join(host.trim())
                            .join("lib"),
                    );
                }
            }
            dirs.push(sysroot.join("lib"));
        }
    }
    for (executable, _) in binaries {
        if let Some(parent) = Path::new(executable).parent() {
            dirs.push(parent.to_path_buf());
            dirs.push(parent.join("deps"));
        }
    }
    dirs.sort();
    dirs.dedup();
    for variable in ["DYLD_FALLBACK_LIBRARY_PATH", "LD_LIBRARY_PATH"] {
        if let Some(existing) = std::env::var_os(variable) {
            dirs.extend(std::env::split_paths(&existing));
        }
    }
    std::env::join_paths(dirs).unwrap_or_default()
}

/// What a rule does to the repository, before anything is written.
#[derive(Default)]
struct Plan {
    total: usize,
    /// The first rewritten places, `old → new`.
    places: Vec<Shown>,
    /// Places the rule matched but left alone: for Claude to decide.
    left: Vec<Shown>,
    /// Written and kept: lines are then counted in the files as they now are.
    applied: bool,
    /// How many rules the call carried.
    rules: usize,
    /// Compile errors the code had before the rewrite, and still has: not its doing.
    broken_before: usize,
    /// The files those errors are in: places there were never compiled.
    broken_files: std::collections::BTreeSet<String>,
    left_count: usize,
    rewritten: Vec<FilePlan>,
    broken: Vec<String>,
}

/// A place in a reply: its file, its line in the original, and what to say about it.
struct Shown {
    path: String,
    line: usize,
    text: String,
}

impl Plan {
    /// What the compile check showed: `compiling`, or, for code that had errors before,
    /// `no new compile errors`.
    fn compiles(&self) -> &'static str {
        if self.broken_before > 0 {
            "no new compile errors"
        } else {
            "compiling"
        }
    }

    /// The accepted suggestions written in this plan.
    fn fixed_count(&self) -> usize {
        self.rewritten
            .iter()
            .map(|file| file.done.fixed.len())
            .sum()
    }

    /// Where a line of the original is now: unchanged before the plan is applied, after it
    /// moved by every kept place above it that grew or shrank by lines. So an `at:` or a
    /// line hydra prints always points into the file as it is on disk.
    fn line_now(&self, path: &str, line: usize) -> usize {
        if !self.applied {
            return line;
        }
        let Some(file) = self.rewritten.iter().find(|file| file.path == path) else {
            return line;
        };
        let places = file
            .done
            .places
            .iter()
            .map(|place| (place.line, &place.before, &place.after));
        let fixed = file
            .done
            .fixed
            .iter()
            .map(|fixed| (fixed.line, &fixed.before, &fixed.fix.text));
        places
            .chain(fixed)
            .filter(|(at, _, _)| *at < line)
            .fold(line, |now, (_, before, after)| {
                now.saturating_add(after.matches('\n').count())
                    .saturating_sub(before.matches('\n').count())
            })
    }
}

/// One file the rule changes: where it is, its text before, and the rewrite.
struct FilePlan {
    path: String,
    original: String,
    done: Done,
}

/// What the compiler taught the plan: places handed back, and suggestions accepted, per file.
#[derive(Default)]
struct Adjust {
    excluded: Excluded,
    fixes: std::collections::HashMap<String, Vec<Fix>>,
}

/// Byte offsets of places handed back, per file: the rewrite leaves them as they are.
type Excluded = std::collections::HashMap<String, std::collections::BTreeSet<usize>>;

fn plan(repo: &Path, rule: &Rule, scope: &Scope<'_>, adjust: &Adjust) -> Result<Plan> {
    let prefix = scope.prefix;
    let index = crate::query::open_items(repo)?;
    let paths: Vec<String> = index
        .files
        .iter()
        .filter(|file| {
            file.parsed
                && prefix.is_none_or(|p| file.path.starts_with(p))
                && scope.at.is_none_or(|at| at.contains_key(&file.path))
                && rule
                    .edits
                    .as_ref()
                    .is_none_or(|edits| edits.contains_key(&file.path))
        })
        .map(|file| file.path.clone())
        .collect();
    // Every file on its own core: a rule's cost is one pass over the repository, in parallel.
    let none = std::collections::BTreeSet::new();
    let mut done: Vec<(String, String, Done)> = {
        use rayon::prelude::*;
        paths
            .par_iter()
            .filter_map(|path| {
                let source = std::fs::read_to_string(repo.join(path)).ok()?;
                let skip = adjust.excluded.get(path).unwrap_or(&none);
                let fixes = adjust.fixes.get(path).map_or(&[][..], Vec::as_slice);
                let only = scope.at.and_then(|at| at.get(path));
                let given = rule
                    .edits
                    .as_ref()
                    .and_then(|edits| edits.get(path))
                    .map(Vec::as_slice);
                let done = rewrite_file(&source, &rule.rules, given, skip, only, fixes)?;
                Some((path.clone(), source, done))
            })
            .collect()
    };
    done.sort_by(|a, b| a.0.cmp(&b.0));
    let mut plan = Plan {
        rules: rule.rules.len().max(1),
        ..Plan::default()
    };
    for (path, source, done) in done {
        let file_path = path;
        let lines: std::collections::BTreeSet<usize> =
            done.left.iter().map(|(line, _)| *line).collect();
        plan.left_count = plan.left_count.saturating_add(lines.len());
        let mut seen_lines = std::collections::BTreeSet::new();
        for (line, text) in done
            .left
            .iter()
            .filter(|(line, _)| seen_lines.insert(*line))
        {
            if plan.left.len() < SHOWN {
                plan.left.push(Shown {
                    path: file_path.clone(),
                    line: *line,
                    text: one_line(text),
                });
            }
        }
        if done.places.is_empty() {
            continue;
        }
        plan.total = plan.total.saturating_add(done.places.len());
        for place in &done.places {
            if plan.places.len() < SHOWN {
                plan.places.push(Shown {
                    path: file_path.clone(),
                    line: place.line,
                    text: format!("{} → {}", one_line(&place.before), one_line(&place.after)),
                });
            }
        }
        if let Err(error) = syn::parse_file(&done.text) {
            plan.broken.push(broken_at(&file_path, &done, &error));
        }
        plan.rewritten.push(FilePlan {
            path: file_path,
            original: source,
            done,
        });
    }
    Ok(plan)
}

/// Where a rewritten file stops parsing, and the rewrite above it that broke it.
fn broken_at(path: &str, done: &Done, error: &syn::Error) -> String {
    let at = error.span().start();
    let line = done
        .text
        .lines()
        .nth(at.line.saturating_sub(1))
        .unwrap_or("")
        .trim();
    let shown: String = line.chars().take(90).collect();
    let cause = done
        .places
        .iter()
        .rev()
        .find(|place| place.line <= at.line)
        .map_or_else(String::new, |place| {
            let (place, before, after) = (place.line, &place.before, &place.after);
            format!(
                "; after line {place}: {} → {}",
                one_line(before),
                one_line(after)
            )
        });
    format!("{path}:{} ({error}): {shown}{cause}", at.line)
}

fn report(plan: &Plan) -> String {
    let mut out = String::new();
    write_per_rule(&mut out, plan);
    writeln!(
        out,
        "{} places in {} files:",
        plan.total,
        plan.rewritten.len()
    )
    .ok();
    for place in &plan.places {
        writeln!(
            out,
            "  {}:{}: {}",
            place.path,
            plan.line_now(&place.path, place.line),
            place.text
        )
        .ok();
    }
    if plan.total > plan.places.len() {
        writeln!(
            out,
            "  … {} more",
            plan.total.saturating_sub(plan.places.len())
        )
        .ok();
    }
    write_left(&mut out, plan);
    out
}

/// With several rules, how many places each one wrote: a rule that found nothing shows.
fn write_per_rule(out: &mut String, plan: &Plan) {
    if plan.rules < 2 {
        return;
    }
    let mut counts = vec![0_usize; plan.rules];
    for place in plan.rewritten.iter().flat_map(|file| &file.done.places) {
        if let Some(count) = counts.get_mut(place.rule) {
            *count = count.saturating_add(1);
        }
    }
    let shown: Vec<String> = counts
        .iter()
        .enumerate()
        .map(|(at, count)| format!("rule {}: {count}", at.saturating_add(1)))
        .collect();
    writeln!(out, "{} rules · {}", plan.rules, shown.join(" · ")).ok();
}

/// The places the rule matched but left alone, with their exact place and text.
fn write_left(out: &mut String, plan: &Plan) {
    if plan.left_count > 0 {
        // hydra does not guess where a rule could change what the code means: those places
        // are Claude's, each with its exact place and text.
        writeln!(
            out,
            "left for you ({}): matched inside a larger expression, where the rule could change what it means; edit these by hand (hydra_edit) or with a narrower rule:",
            plan.left_count
        )
        .ok();
        for place in &plan.left {
            writeln!(
                out,
                "  {}:{}: {}",
                place.path,
                plan.line_now(&place.path, place.line),
                place.text
            )
            .ok();
        }
        if plan.left_count > plan.left.len() {
            writeln!(
                out,
                "  … {} more",
                plan.left_count.saturating_sub(plan.left.len())
            )
            .ok();
        }
    }
}

/// Source text on one line, cut to a readable length.
fn one_line(text: &str) -> String {
    let joined = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if joined.chars().count() > 70 {
        let mut cut: String = joined.chars().take(70).collect();
        cut.push('…');
        cut
    } else {
        joined
    }
}

/// One file after a rule: its new text, the line of each rewritten place, the places skipped.
/// One rewritten place.
struct Place {
    /// Byte offset in the original source: how a place is named when it is handed back.
    start: usize,
    /// Which rule of the call wrote it, from 0.
    rule: usize,
    /// Its line in the original source.
    line: usize,
    /// Where it starts and ends in the rewritten text: line and column, 1-based, the way
    /// the compiler counts them (columns in characters).
    new_from: (usize, usize),
    new_to: (usize, usize),
    /// Its bytes in the rewritten text.
    new_bytes: (usize, usize),
    before: String,
    after: String,
}

/// A compiler suggestion Claude accepted, in the original's bytes, for the place that needs it.
#[derive(Clone, Debug)]
struct Fix {
    start: usize,
    end: usize,
    text: String,
    /// The rewritten place (its original byte offset) whose error this answers.
    for_place: usize,
    /// The compiler's diagnosis it answers, `[code] message`.
    why: String,
}

/// A suggestion as written into the rewritten text.
struct Fixed {
    fix: Fix,
    line: usize,
    new_bytes: (usize, usize),
    before: String,
}

struct Done {
    text: String,
    /// Each rewritten place.
    places: Vec<Place>,
    /// Each accepted compiler suggestion written with them.
    fixed: Vec<Fixed>,
    /// Each place matched but left alone: its line and the text around it.
    left: Vec<(usize, String)>,
}

/// The line and column (1-based, in characters) just after the end of `text`.
fn position(text: &str) -> (usize, usize) {
    let line = text.matches('\n').count().saturating_add(1);
    let start = text.rfind('\n').map_or(0, |at| at.saturating_add(1));
    let column = text
        .get(start..)
        .map_or(0, |last| last.chars().count())
        .saturating_add(1);
    (line, column)
}

/// The rule applied to one file's source; `None` when it does not tokenize.
fn rewrite_file(
    source: &str,
    rules: &[(Vec<Pat>, String)],
    given: Option<&[(usize, usize, String)]>,
    exclude: &std::collections::BTreeSet<usize>,
    only: Option<&std::collections::BTreeSet<usize>>,
    fixes: &[Fix],
) -> Option<Done> {
    let stream = TokenStream::from_str(source).ok()?;
    let tokens = flatten(stream);
    // Edits given (a lint's own suggestions) are the places; else the rules find them.
    let (found, rule_of, skipped) = if let Some(edits) = given {
        let mut found: Vec<(usize, usize, String)> = edits.to_vec();
        found.sort_by_key(|(start, end, _)| (*start, *end));
        found.dedup();
        let rule_of = vec![0; found.len()];
        (found, rule_of, Vec::new())
    } else {
        let (found, rule_of, skipped) = matches_of(&tokens, rules, source);
        // Expression rules never apply inside types; a type rule does nothing else.
        if rules.iter().all(|(pattern, _)| is_type_like(pattern)) {
            (found, rule_of, skipped)
        } else {
            outside_types_for(found, rule_of, skipped, rules, source)
        }
    };
    let line_of = |at: usize| line_at(source, at);
    // A named line inside a short match (a call chain: `store\n    .load(…)`, named where
    // `load` is) scopes that match, unless another match starts on the named line itself.
    let starts: std::collections::BTreeSet<usize> =
        found.iter().map(|(start, _, _)| line_of(*start)).collect();
    let in_scope = |start: usize, end: usize| scoped(only, &starts, line_of(start), line_of(end));
    let left = left_alone(source, skipped, only);
    // The rules' places and the accepted suggestions, in source order; at one offset a
    // suggestion (often an insertion) goes first.
    let mut edits: Vec<(usize, u8, usize)> = found
        .iter()
        .enumerate()
        .map(|(at, found)| (found.0, 1, at))
        .collect();
    edits.extend(fixes.iter().enumerate().map(|(at, fix)| (fix.start, 0, at)));
    edits.sort_unstable();
    let mut text = String::with_capacity(source.len());
    let mut places = Vec::new();
    let mut written = Vec::new();
    let mut cursor = 0_usize;
    for (_, kind, at) in edits {
        if kind == 0 {
            let Some(fix) = fixes.get(at) else { continue };
            let again = written.last().is_some_and(|last: &Fixed| {
                last.fix.start == fix.start && last.fix.end == fix.end && last.fix.text == fix.text
            });
            if fix.start < cursor || fix.end < fix.start || again {
                continue; // it would overlap what is already written, or repeat it
            }
            text.push_str(source.get(cursor..fix.start).unwrap_or(""));
            let from = text.len();
            text.push_str(&fix.text);
            written.push(Fixed {
                fix: fix.clone(),
                line: line_of(fix.start),
                new_bytes: (from, text.len()),
                before: source.get(fix.start..fix.end).unwrap_or("").to_owned(),
            });
            cursor = fix.end;
            continue;
        }
        let Some((start, end, with)) = found.get(at) else {
            continue;
        };
        let line = line_of(*start);
        if *start < cursor || exclude.contains(start) || !in_scope(*start, *end) {
            // overlapping (the earlier edit wins), handed back after the compiler, or not
            // among the places this rewrite was scoped to
            continue;
        }
        text.push_str(source.get(cursor..*start).unwrap_or(""));
        let new_from = position(&text);
        let from = text.len();
        text.push_str(with);
        let new_to = position(&text);
        cursor = *end;
        let before = source.get(*start..*end).unwrap_or("").to_owned();
        places.push(Place {
            start: *start,
            rule: rule_of.get(at).copied().unwrap_or(0),
            line,
            new_from,
            new_to,
            new_bytes: (from, text.len()),
            before,
            after: with.clone(),
        });
    }
    text.push_str(source.get(cursor..).unwrap_or(""));
    // A place one rule left alone that another rule rewrote whole is not left for Claude.
    let left: Vec<(usize, String)> = left
        .into_iter()
        .filter(|(at, _, _)| {
            !places.iter().any(|place| {
                place.start <= *at && *at < place.start.saturating_add(place.before.len())
            })
        })
        .map(|(_, line, text)| (line, text))
        .collect();
    Some(Done {
        text,
        places,
        fixed: written,
        left,
    })
}

/// Every rule over the same tokens, in source order; where two match at one place, the earlier
/// rule wins. The matches, the rule of each, and the places left alone.
fn matches_of(tokens: &[Tok], rules: &[(Vec<Pat>, String)], source: &str) -> Matches {
    let mut tagged: Vec<(usize, usize, usize, String)> = Vec::new();
    let mut skipped: Vec<(usize, usize)> = Vec::new();
    for (rule, (pattern, replacement)) in rules.iter().enumerate() {
        let mut found: Vec<(usize, usize, String)> = Vec::new();
        find_all(
            tokens,
            pattern,
            replacement,
            source,
            &mut found,
            &mut skipped,
        );
        tagged.extend(
            found
                .into_iter()
                .map(|(start, end, with)| (start, rule, end, with)),
        );
    }
    tagged.sort_unstable();
    let rule_of = tagged.iter().map(|(_, rule, _, _)| *rule).collect();
    let found = tagged
        .into_iter()
        .map(|(start, _, end, with)| (start, end, with))
        .collect();
    (found, rule_of, skipped)
}

/// `outside_types`, applied only to the matches of expression rules.
fn outside_types_for(
    found: Vec<(usize, usize, String)>,
    rule_of: Vec<usize>,
    skipped: Vec<(usize, usize)>,
    rules: &[(Vec<Pat>, String)],
    source: &str,
) -> Matches {
    let regions = type_regions(source);
    let inside = |at: usize| regions.iter().any(|(from, to)| *from <= at && at < *to);
    let typed = |rule: usize| {
        rules
            .get(rule)
            .is_some_and(|(pattern, _)| is_type_like(pattern))
    };
    let (found, rule_of): (Vec<_>, Vec<_>) = found
        .into_iter()
        .zip(rule_of)
        .filter(|((start, _, _), rule)| typed(*rule) || !inside(*start))
        .unzip();
    let skipped = skipped
        .into_iter()
        .filter(|(start, _)| !inside(*start))
        .collect();
    (found, rule_of, skipped)
}

/// The byte ranges of every type, generic parameter list, bound and `where` clause in a source.
fn type_regions(source: &str) -> Vec<(usize, usize)> {
    use syn::spanned::Spanned as _;
    struct Regions(Vec<(usize, usize)>);
    impl Regions {
        fn add(&mut self, span: proc_macro2::Span) {
            let range = span.byte_range();
            self.0.push((range.start, range.end));
        }
    }
    impl<'ast> syn::visit::Visit<'ast> for Regions {
        fn visit_type(&mut self, node: &'ast syn::Type) {
            // A type may hold an expression only in an array length (`[u8; N + 1]`): look there.
            if let syn::Type::Array(array) = node {
                self.visit_type(&array.elem);
                self.visit_expr(&array.len);
                return;
            }
            self.add(node.span());
        }
        fn visit_generics(&mut self, node: &'ast syn::Generics) {
            if node.lt_token.is_some() {
                self.add(node.span());
            }
            if let Some(clause) = &node.where_clause {
                self.add(clause.span());
            }
        }
        fn visit_type_param_bound(&mut self, node: &'ast syn::TypeParamBound) {
            self.add(node.span());
        }
    }
    let Ok(file) = syn::parse_file(source) else {
        return Vec::new();
    };
    let mut regions = Regions(Vec::new());
    syn::visit::Visit::visit_file(&mut regions, &file);
    regions.0
}

/// Matches `(start, end, replacement)`, the rule of each, and the `(start, end)` left alone.
type Matches = (Vec<(usize, usize, String)>, Vec<usize>, Vec<(usize, usize)>);

/// The 1-based line of a byte offset.
fn line_at(source: &str, at: usize) -> usize {
    source
        .get(..at)
        .map_or(0, |head| head.matches('\n').count())
        .saturating_add(1)
}

/// The places a rule matched but left alone, in scope: their start, line, and whole line,
/// since the larger expression they sit in is the point.
fn left_alone(
    source: &str,
    mut skipped: Vec<(usize, usize)>,
    only: Option<&std::collections::BTreeSet<usize>>,
) -> Vec<(usize, usize, String)> {
    skipped.sort_unstable();
    skipped.dedup();
    skipped
        .into_iter()
        .filter(|(start, _)| only.is_none_or(|lines| lines.contains(&line_at(source, *start))))
        .map(|(start, end)| {
            let from = source
                .get(..start)
                .and_then(|head| head.rfind('\n'))
                .map_or(0, |at| at.saturating_add(1));
            let to = source
                .get(end..)
                .and_then(|tail| tail.find('\n'))
                .map_or(source.len(), |at| end.saturating_add(at));
            (
                start,
                line_at(source, start),
                source.get(from..to).unwrap_or("").to_owned(),
            )
        })
        .collect()
}

impl Done {
    /// A byte range of the rewritten text as bytes of the original, when it lies outside every
    /// edit: a suggestion inside a rewritten place has no original to be written into.
    fn original_range(&self, start: usize, end: usize) -> Option<(usize, usize)> {
        let edits = self
            .places
            .iter()
            .map(|place| (place.new_bytes, place.before.len()))
            .chain(
                self.fixed
                    .iter()
                    .map(|fixed| (fixed.new_bytes, fixed.before.len())),
            );
        let mut shift: isize = 0;
        for ((from, to), old_len) in edits {
            if start < to && from < end {
                return None;
            }
            if to <= start {
                let grown = isize::try_from(to.saturating_sub(from)).ok()?;
                let old = isize::try_from(old_len).ok()?;
                shift = shift.checked_add(grown.checked_sub(old)?)?;
            }
        }
        let back = |at: usize| usize::try_from(isize::try_from(at).ok()?.checked_sub(shift)?).ok();
        Some((back(start)?, back(end)?))
    }
}

/// Whether `pattern` reads as a rewrite pattern.
#[cfg(test)]
pub(crate) fn pattern_ok(pattern: &str) -> bool {
    parse_rule(&format!("{pattern} ==>> x")).is_ok()
}

/// One rule per line, or several: a line that starts at the margin with a `==>>` in it starts
/// a rule, an indented line continues the replacement above, and `//` lines are comments.
fn parse_rules(text: &str) -> Result<Vec<(Vec<Pat>, String)>> {
    let mut texts: Vec<String> = Vec::new();
    for line in text.lines() {
        let starts = !line.starts_with([' ', '\t']) && line.contains("==>>");
        if line.starts_with("//") || (line.trim().is_empty() && texts.is_empty()) {
            continue;
        }
        match texts.last_mut() {
            Some(rule) if !starts => {
                rule.push('\n');
                rule.push_str(line);
            }
            _ => texts.push(line.to_owned()),
        }
    }
    if texts.is_empty() {
        return Err(Error::usage("a rule is `<pattern> ==>> <replacement>`"));
    }
    texts
        .iter()
        .enumerate()
        .map(|(at, text)| {
            parse_rule(text).map_err(|error| {
                if texts.len() == 1 {
                    error
                } else {
                    Error::usage(&format!("rule {}: {error}", at.saturating_add(1)))
                }
            })
        })
        .collect()
}

/// `pattern ==>> replacement`, the pattern parsed into tokens.
fn parse_rule(rule: &str) -> Result<(Vec<Pat>, String)> {
    let (pattern, replacement) = rule
        .split_once("==>>")
        .ok_or_else(|| Error::usage("a rule is `<pattern> ==>> <replacement>`"))?;
    let stream = TokenStream::from_str(pattern.trim())
        .map_err(|error| Error::usage(&format!("the pattern is not Rust tokens: {error}")))?;
    let pattern = pats(stream);
    if pattern.is_empty() {
        return Err(Error::usage("the pattern is empty"));
    }
    if matches!(pattern.first(), Some(Pat::Hole(_))) && pattern.len() == 1 {
        return Err(Error::usage(
            "a pattern that is only a placeholder matches everything",
        ));
    }
    let replacement = replacement.trim().to_owned();
    let mut bound = std::collections::BTreeSet::new();
    holes(&pattern, &mut bound);
    if let Some(unbound) = placeholders(&replacement)
        .into_iter()
        .find(|name| !bound.contains(name))
    {
        return Err(Error::usage(&format!(
            "the replacement names ${unbound}, which the pattern does not bind; write $${unbound} for the text ${unbound} (a macro's own placeholder)"
        )));
    }
    Ok((pattern, replacement))
}

/// The names of a pattern's placeholders.
fn holes(pattern: &[Pat], into: &mut std::collections::BTreeSet<String>) {
    for part in pattern {
        match part {
            Pat::Hole(name) => {
                into.insert(name.clone());
            }
            Pat::Group(_, inner) => holes(inner, into),
            Pat::Word(_) | Pat::Punct(_) | Pat::Literal(_) => {}
        }
    }
}

/// The `$name`s of a replacement, `$$name` (the text `$name`) left out.
fn placeholders(replacement: &str) -> Vec<String> {
    let mut names = Vec::new();
    let mut tail = replacement;
    while let Some(at) = tail.find('$') {
        let after = tail.get(at.saturating_add(1)..).unwrap_or("");
        if let Some(escaped) = after.strip_prefix('$') {
            tail = escaped;
            continue;
        }
        let len = after
            .find(|c: char| !(c.is_alphanumeric() || c == '_'))
            .unwrap_or(after.len());
        if len > 0 {
            names.push(after.get(..len).unwrap_or("").to_owned());
        }
        tail = after.get(len..).unwrap_or("");
    }
    names
}

fn pats(stream: TokenStream) -> Vec<Pat> {
    let trees: Vec<TokenTree> = stream.into_iter().collect();
    let mut out = Vec::with_capacity(trees.len());
    let mut at = 0_usize;
    while let Some(tree) = trees.get(at) {
        let next = at.saturating_add(1);
        match tree {
            TokenTree::Punct(punct) if punct.as_char() == '$' => {
                // `$$T` is the text `$T` of a macro body, not a placeholder.
                if let Some(TokenTree::Punct(second)) = trees.get(next)
                    && second.as_char() == '$'
                {
                    out.push(Pat::Punct('$'));
                    at = next.saturating_add(1);
                    if let Some(TokenTree::Ident(name)) = trees.get(at) {
                        out.push(Pat::Word(name.to_string()));
                        at = at.saturating_add(1);
                    }
                    continue;
                }
                if let Some(TokenTree::Ident(name)) = trees.get(next) {
                    out.push(Pat::Hole(name.to_string()));
                    at = next.saturating_add(1);
                    continue;
                }
                out.push(Pat::Punct('$'));
            }
            TokenTree::Punct(punct) => out.push(Pat::Punct(punct.as_char())),
            TokenTree::Ident(ident) => out.push(Pat::Word(ident.to_string())),
            TokenTree::Literal(literal) => out.push(Pat::Literal(literal.to_string())),
            TokenTree::Group(group) => {
                out.push(Pat::Group(group.delimiter(), pats(group.stream())));
            }
        }
        at = next;
    }
    out
}

/// The source's tokens with byte ranges, each group with its insides.
fn flatten(stream: TokenStream) -> Vec<Tok> {
    stream
        .into_iter()
        .map(|tree| {
            let range = tree.span().byte_range();
            let inner = match &tree {
                TokenTree::Group(group) => flatten(group.stream()),
                TokenTree::Ident(_) | TokenTree::Punct(_) | TokenTree::Literal(_) => Vec::new(),
            };
            Tok {
                tree,
                start: range.start,
                end: range.end,
                inner,
            }
        })
        .collect()
}

/// Every match of `pattern` in `tokens` and, recursively, inside every group, as
/// `(start, end, replacement text)`; a match that would not stand on its own (it is part of a
/// larger expression on either side) goes to `skipped` instead.
fn find_all(
    tokens: &[Tok],
    pattern: &[Pat],
    replacement: &str,
    source: &str,
    out: &mut Vec<(usize, usize, String)>,
    skipped: &mut Vec<(usize, usize)>,
) {
    let mut at = 0_usize;
    while at < tokens.len() {
        let mut bound: BTreeMap<String, (usize, usize)> = BTreeMap::new();
        let found = matches(
            tokens.get(at..).unwrap_or_default(),
            pattern,
            &mut bound,
            source,
            hole_mode(pattern),
        )
        .filter(|used| *used > 0)
        // A rule that opens with a hole starts at an operand, never at a prefix before one
        // (`$a += 1` is not `*count += 1`): the prefix is the larger expression's.
        .filter(|_| {
            !matches!(pattern.first(), Some(Pat::Hole(_)))
                || !matches!(tokens.get(at).map(|tok| &tok.tree), Some(TokenTree::Punct(_)))
        });
        if let Some(used) = found {
            // One name or literal for another (`req1 ==>> first_request`) means the same in
            // every place an operand stands; after `.` or `::` the word is another thing's
            // (a field, a path segment), so not this name at all.
            let atom = is_atom_swap(pattern, replacement);
            if atom && after_dot_or_path(tokens, at) {
                at = at.saturating_add(1);
                continue;
            }
            // A statement or an item is whole by its keyword; no precedence applies to it.
            let alone = if atom || is_statement(pattern) {
                true
            } else if is_type_like(pattern) {
                stands_alone_as_type(tokens, at, used)
            } else {
                stands_alone(tokens, at, used)
            };
            if alone {
                let (Some(first), Some(last)) = (
                    tokens.get(at),
                    tokens.get(at.saturating_add(used).saturating_sub(1)),
                ) else {
                    break;
                };
                let template = reindent(replacement, indent_at(source, first.start));
                let with = fill(&template, &bound, source);
                // The replacement must fit where the match stood: one that binds more loosely
                // (`y * 2` becoming `y + y` in `x - y * 2`) is put in parentheses.
                let with = if is_statement(pattern)
                    || is_type_like(pattern)
                    || fits(tokens, at, used, binding_of_text(&with))
                {
                    with
                } else {
                    format!("({with})")
                };
                out.push((first.start, last.end, with));
                at = at.saturating_add(used);
                continue;
            }
            if let (Some(first), Some(last)) = (
                tokens.get(at),
                tokens.get(at.saturating_add(used).saturating_sub(1)),
            ) {
                skipped.push((first.start, last.end));
            }
        }
        // A `quote! { … }` body is a template of generated code, not code: no rule applies there.
        if let Some(tok) = tokens.get(at)
            && !is_template(tokens, at)
        {
            find_all(&tok.inner, pattern, replacement, source, out, skipped);
        }
        at = at.saturating_add(1);
    }
}

/// A rule of one identifier or literal to one identifier or literal.
fn is_atom_swap(pattern: &[Pat], replacement: &str) -> bool {
    let text = replacement.trim();
    matches!(pattern, [Pat::Word(_) | Pat::Literal(_)])
        && (syn::parse_str::<syn::Ident>(text).is_ok() || syn::parse_str::<syn::Lit>(text).is_ok())
}

/// Whether the token at `at` follows a `.` or a `::`: a field, a method or a path segment.
fn after_dot_or_path(tokens: &[Tok], at: usize) -> bool {
    at.checked_sub(1)
        .and_then(|prev| tokens.get(prev))
        .is_some_and(
            |tok| matches!(&tok.tree, TokenTree::Punct(p) if matches!(p.as_char(), '.' | ':')),
        )
}

/// The leading whitespace of the line holding byte `at`.
fn indent_at(source: &str, at: usize) -> &str {
    let start = source
        .get(..at)
        .and_then(|head| head.rfind('\n'))
        .map_or(0, |line| line.saturating_add(1));
    let line = source.get(start..).unwrap_or("");
    let width = line
        .len()
        .saturating_sub(line.trim_start_matches([' ', '\t']).len());
    line.get(..width).unwrap_or("")
}

/// A multi-line replacement indented for its place: the lines after the first keep their
/// indentation relative to each other, the least indented of them at the place's own.
fn reindent(replacement: &str, base: &str) -> String {
    let mut lines = replacement.split('\n');
    let Some(first) = lines.next() else {
        return replacement.to_owned();
    };
    let rest: Vec<&str> = lines.collect();
    if rest.is_empty() {
        return replacement.to_owned();
    }
    let width = |line: &str| line.len().saturating_sub(line.trim_start().len());
    let least = rest
        .iter()
        .filter(|line| !line.trim().is_empty())
        .map(|line| width(line))
        .min()
        .unwrap_or(0);
    let mut out = String::from(first);
    for line in rest {
        out.push('\n');
        if !line.trim().is_empty() {
            out.push_str(base);
            out.push_str(line.get(least..).unwrap_or_else(|| line.trim_start()));
        }
    }
    out
}

/// What a placeholder takes: one operand (an expression rule), a run of tokens (a statement
/// or item rule), or one whole type (a type rule).
#[derive(Clone, Copy, PartialEq, Eq)]
enum Hole {
    Operand,
    Run,
    Type,
}

fn hole_mode(pattern: &[Pat]) -> Hole {
    if is_statement(pattern) {
        Hole::Run
    } else if is_type_like(pattern) {
        Hole::Type
    } else {
        Hole::Operand
    }
}

/// How many tokens from the start stay inside one `<…>`: up to the `>` that closes it.
fn generics_run(tokens: &[Tok]) -> usize {
    let mut depth = 0_usize;
    let mut arrow = false;
    for (at, tok) in tokens.iter().enumerate() {
        // The `>` of a `->` (`F: Fn() -> u8`) closes nothing.
        let after_minus = std::mem::replace(
            &mut arrow,
            matches!(&tok.tree, TokenTree::Punct(p) if p.as_char() == '-' && p.spacing() == proc_macro2::Spacing::Joint),
        );
        match &tok.tree {
            TokenTree::Punct(p) if p.as_char() == '>' && after_minus => {}
            TokenTree::Punct(p) if p.as_char() == '<' => depth = depth.saturating_add(1),
            TokenTree::Punct(p) if p.as_char() == '>' && depth == 0 => return at,
            TokenTree::Punct(p) if p.as_char() == '>' => depth = depth.saturating_sub(1),
            TokenTree::Punct(p) if p.as_char() == ';' => return 0,
            TokenTree::Group(g) if g.delimiter() == Delimiter::Brace => return 0,
            TokenTree::Punct(_)
            | TokenTree::Group(_)
            | TokenTree::Ident(_)
            | TokenTree::Literal(_) => {}
        }
    }
    0
}

/// How many tokens from the start form one type: names, paths, references, lifetimes, tuples
/// and arrays, and `<…>` generics matched; a `,`, `>` or `=` outside them ends it, as does a
/// `;`, a block or `where`.
fn type_run(tokens: &[Tok]) -> usize {
    let mut depth = 0_usize;
    let mut at = 0_usize;
    while let Some(tok) = tokens.get(at) {
        match &tok.tree {
            TokenTree::Punct(p) => match p.as_char() {
                '<' => depth = depth.saturating_add(1),
                '>' if depth > 0 => depth = depth.saturating_sub(1),
                '>' | ';' => break,
                ',' | '=' | '-' if depth == 0 => break,
                _ => {}
            },
            TokenTree::Group(g) if g.delimiter() == Delimiter::Brace => break,
            TokenTree::Ident(ident) if depth == 0 && (ident == "where" || ident == "as") => break,
            TokenTree::Group(_) | TokenTree::Ident(_) | TokenTree::Literal(_) => {}
        }
        at = at.saturating_add(1);
    }
    at
}

/// A rule that starts with a keyword of a statement or an item (`for $x in $r $b`, `pub fn
/// $a() $b`): its holes stand for runs of tokens, not single operands.
fn is_statement(pattern: &[Pat]) -> bool {
    const STARTS: [&str; 21] = [
        "for", "while", "loop", "if", "let", "fn", "pub", "impl", "struct", "enum", "trait", "mod",
        "use", "const", "static", "type", "match", "return", "unsafe", "async", "#",
    ];
    match pattern.first() {
        Some(Pat::Word(word)) => STARTS.contains(&word.as_str()),
        Some(Pat::Punct('#')) => true,
        _ => false,
    }
}

/// A pattern with no operator of an expression (`JoinHandle<()>`, `Arc<Mutex<$t>>`,
/// `std::sync::Mutex`): a type or a path. `<` and `>` there are brackets, not comparisons, so
/// precedence does not apply, and such a rule applies inside types too.
fn is_type_like(pattern: &[Pat]) -> bool {
    // `name(…)` and `name[…]` are a call and an index, never a type (but `Fn(A)` is one).
    let call = pattern.windows(2).any(|pair| match pair {
        [
            Pat::Word(word),
            Pat::Group(Delimiter::Parenthesis | Delimiter::Bracket, _),
        ] => !matches!(word.as_str(), "Fn" | "FnMut" | "FnOnce" | "fn"),
        [
            Pat::Hole(_) | Pat::Group(..),
            Pat::Group(Delimiter::Parenthesis | Delimiter::Bracket, _),
        ] => true,
        _ => false,
    });
    // `->` is a return type's arrow; a lone `-` is a subtraction.
    let arrow = |at: usize| matches!(pattern.get(at.saturating_add(1)), Some(Pat::Punct('>')));
    !call
        && pattern.iter().enumerate().all(|(at, part)| match part {
            Pat::Punct('-') => arrow(at),
            Pat::Punct(c) => matches!(c, '<' | '>' | ':' | ',' | '\'' | '&'),
            Pat::Group(_, inner) => is_type_like(inner),
            Pat::Hole(_) | Pat::Word(_) | Pat::Literal(_) => true,
        })
}

/// A type or path match stands alone when it does not continue a path or a field before it
/// (`a::B<()>`, `x.B`) and is not continued as one after it (`B<()>::new`).
fn stands_alone_as_type(tokens: &[Tok], at: usize, used: usize) -> bool {
    let punct = |at: Option<usize>| match at.and_then(|at| tokens.get(at)).map(|tok| &tok.tree) {
        Some(TokenTree::Punct(p)) => Some(p.as_char()),
        _ => None,
    };
    let before = at.checked_sub(1);
    let continues_before = matches!(punct(before), Some('.'))
        || (matches!(punct(before), Some(':'))
            && matches!(punct(before.and_then(|b| b.checked_sub(1))), Some(':')))
        || matches!(before.and_then(|b| tokens.get(b)).map(|tok| &tok.tree), Some(TokenTree::Ident(ident)) if ident != "dyn" && ident != "impl" && ident != "mut" && ident != "as" && ident != "for" && ident != "in");
    let end = at.saturating_add(used);
    let continues_after = matches!(punct(Some(end)), Some('.'))
        || (matches!(punct(Some(end)), Some(':'))
            && matches!(punct(Some(end.saturating_add(1))), Some(':')));
    !continues_before && !continues_after
}

/// Binding power of a binary operator, Rust's own order: the higher, the tighter.
fn binding(op: &str) -> Option<u8> {
    Some(match op {
        "*" | "/" | "%" => 11,
        "+" | "-" => 10,
        "<<" | ">>" => 9,
        "&" => 8,
        "^" => 7,
        "|" => 6,
        "==" | "!=" | "<" | ">" | "<=" | ">=" => 5,
        "&&" => 4,
        "||" => 3,
        ".." | "..=" => 2,
        "=" | "+=" | "-=" | "*=" | "/=" | "%=" | "^=" | "&=" | "|=" | "<<=" | ">>=" => 1,
        _ => return None,
    })
}

/// Above every binary operator and unary prefix: a name, a call, a method chain.
const POSTFIX: u8 = 15;
/// Unary prefixes (`-x`, `!x`, `*x`, `&x`) bind tighter than every binary operator.
const PREFIX: u8 = 12;

/// Punctuation Rust reads as one operator or separator; a joined run of characters (`?;`, `)?.`)
/// holds several, and only these count.
fn known_op(op: &str) -> bool {
    binding(op).is_some()
        || matches!(
            op,
            "," | ";" | "=>" | ":" | "::" | "." | "?" | "!" | "->" | "#" | "@"
        )
}

/// The joined punctuation characters from `at` on.
fn joined_from(tokens: &[Tok], at: usize) -> Vec<char> {
    let mut chars = Vec::new();
    let mut end = at;
    while let Some(Tok {
        tree: TokenTree::Punct(punct),
        ..
    }) = tokens.get(end)
    {
        chars.push(punct.as_char());
        end = end.saturating_add(1);
        if punct.spacing() == proc_macro2::Spacing::Alone {
            break;
        }
    }
    chars
}

/// The operator that starts at `at`: the longest known one among the joined characters there,
/// and the token after it.
fn op_from(tokens: &[Tok], at: usize) -> (String, usize) {
    let chars = joined_from(tokens, at);
    for len in (1..=chars.len()).rev() {
        let op: String = chars.iter().take(len).collect();
        if known_op(&op) || len == 1 {
            return (op, at.saturating_add(len));
        }
    }
    (String::new(), at)
}

/// The operator that ends just before `at`, and where it starts: the longest known one that
/// ends there, so `copied()?;` ends in `;`, not in an operator `?;`.
fn op_before(tokens: &[Tok], at: usize) -> Option<(String, usize)> {
    let last = at.checked_sub(1)?;
    if !matches!(
        tokens.get(last),
        Some(Tok {
            tree: TokenTree::Punct(_),
            ..
        })
    ) {
        return None;
    }
    let mut start = last;
    while let Some(prev) = start.checked_sub(1)
        && let Some(Tok {
            tree: TokenTree::Punct(punct),
            ..
        }) = tokens.get(prev)
        && punct.spacing() == proc_macro2::Spacing::Joint
    {
        start = prev;
    }
    for from in start..=last {
        let op: String = (from..=last)
            .filter_map(|at| match tokens.get(at).map(|tok| &tok.tree) {
                Some(TokenTree::Punct(punct)) => Some(punct.as_char()),
                _ => None,
            })
            .collect();
        if known_op(&op) || from == last {
            return Some((op, from));
        }
    }
    None
}

/// Whether the token can end an operand, so a `-` or `*` after it is binary.
fn ends_operand(tok: Option<&Tok>) -> bool {
    match tok.map(|tok| &tok.tree) {
        Some(TokenTree::Ident(ident)) => !is_keyword(&ident.to_string()),
        Some(TokenTree::Literal(_) | TokenTree::Group(_)) => true,
        Some(TokenTree::Punct(punct)) => punct.as_char() == '?',
        None => false,
    }
}

fn is_keyword(word: &str) -> bool {
    matches!(
        word,
        "as" | "break"
            | "else"
            | "if"
            | "in"
            | "let"
            | "match"
            | "mut"
            | "ref"
            | "return"
            | "while"
            | "for"
            | "move"
            | "unsafe"
    )
}

/// The loosest binary operator at the top of the matched tokens: what holds them together.
fn top_binding(tokens: &[Tok]) -> u8 {
    let mut top = POSTFIX;
    let mut at = 0_usize;
    while at < tokens.len() {
        if matches!(
            tokens.get(at).map(|tok| &tok.tree),
            Some(TokenTree::Punct(_))
        ) {
            let (op, end) = op_from(tokens, at);
            let binary = at
                .checked_sub(1)
                .is_some_and(|prev| ends_operand(tokens.get(prev)));
            match binding(&op) {
                Some(power) if binary => top = top.min(power),
                _ if !binary && matches!(op.as_str(), "-" | "!" | "*" | "&" | "&&") => {
                    top = top.min(PREFIX);
                }
                _ => {}
            }
            at = end.max(at.saturating_add(1));
            continue;
        }
        if let Some(TokenTree::Ident(ident)) = tokens.get(at).map(|tok| &tok.tree)
            && ident == "as"
        {
            top = top.min(13);
        }
        at = at.saturating_add(1);
    }
    top
}

/// Whether the tokens `at..at + used` are a whole expression or statement where they are, by
/// Rust's own precedence: the operator before must bind more loosely than the match's own
/// loosest operator, and the one after no more tightly (they all group to the left). So
/// `idx == b.len() - 1` holds the subtraction whole, and `x * y + 1` does not hold `y + 1`.
fn stands_alone(tokens: &[Tok], at: usize, used: usize) -> bool {
    let top = top_binding(tokens.get(at..at.saturating_add(used)).unwrap_or_default());
    fits(tokens, at, used, top)
}

/// Whether the group at `at` is the body of a code template macro: `quote!`, `quote_spanned!`,
/// `parse_quote!`, `parse_quote_spanned!`.
fn is_template(tokens: &[Tok], at: usize) -> bool {
    let bang = at.checked_sub(1).and_then(|at| tokens.get(at));
    let name = at.checked_sub(2).and_then(|at| tokens.get(at));
    matches!(bang.map(|tok| &tok.tree), Some(TokenTree::Punct(p)) if p.as_char() == '!')
        && matches!(name.map(|tok| &tok.tree), Some(TokenTree::Ident(ident)) if matches!(ident.to_string().as_str(), "quote" | "quote_spanned" | "parse_quote" | "parse_quote_spanned"))
}

/// Whether the token before `at` closes an attribute, `#[…]` or `#![…]` (doc comments are
/// attributes too): what follows it is an item or a statement of its own.
fn is_attribute(tokens: &[Tok], at: usize) -> bool {
    let Some(group_at) = at.checked_sub(1) else {
        return false;
    };
    let bracket = matches!(tokens.get(group_at).map(|tok| &tok.tree), Some(TokenTree::Group(group)) if group.delimiter() == Delimiter::Bracket);
    let punct = |at: Option<usize>, c: char| matches!(at.and_then(|at| tokens.get(at)).map(|tok| &tok.tree), Some(TokenTree::Punct(p)) if p.as_char() == c);
    let one_before = group_at.checked_sub(1);
    bracket
        && (punct(one_before, '#')
            || (punct(one_before, '!') && punct(one_before.and_then(|at| at.checked_sub(1)), '#')))
}

/// The loosest binding at the top of a piece of source text, as `top_binding` counts it.
fn binding_of_text(text: &str) -> u8 {
    TokenStream::from_str(text).map_or(0, |stream| top_binding(&flatten(stream)))
}

/// Whether an expression whose loosest operator binds with `top` can stand at `at..at + used`
/// without parentheses: the neighbours on both sides bind more loosely.
fn fits(tokens: &[Tok], at: usize, used: usize, top: u8) -> bool {
    let end = at.saturating_add(used);
    // Right after a name, a literal, `(…)` or `[…]` the tokens continue that operand (a call's
    // arguments, an index), never start an expression of their own. A `{…}` block before them
    // ends a statement instead.
    let before = at.checked_sub(1).and_then(|prev| tokens.get(prev));
    let block_before = matches!(before.map(|tok| &tok.tree), Some(TokenTree::Group(group)) if group.delimiter() == Delimiter::Brace)
        || is_attribute(tokens, at);
    if !block_before && ends_operand(before) {
        return false;
    }
    // After `as` comes a type, never the start of an expression.
    if let Some(TokenTree::Ident(ident)) = at
        .checked_sub(1)
        .and_then(|prev| tokens.get(prev))
        .map(|tok| &tok.tree)
        && ident == "as"
    {
        return false;
    }
    let before_ok = match op_before(tokens, at) {
        None => true,
        Some((op, start)) => match op.as_str() {
            // A lone `:` ends a field name or a binding: a boundary. `::` and `.` bind.
            "," | ";" | "=>" | ":" => true,
            "." | "::" => false,
            _ => {
                let binary = start
                    .checked_sub(1)
                    .is_some_and(|prev| ends_operand(tokens.get(prev)));
                match binding(&op) {
                    Some(power) if binary => power < top,
                    // A prefix (`-x`, `&x`) takes only what binds tighter than it.
                    _ => top > PREFIX,
                }
            }
        },
    };
    let after_ok = match tokens.get(end).map(|tok| &tok.tree) {
        None => true,
        Some(TokenTree::Punct(_)) => {
            let (op, _) = op_from(tokens, end);
            match op.as_str() {
                // `#` starts an attribute (a doc comment is one): the next item begins.
                ";" | "," | "=>" | "#" => true,
                // `x.unwrap().len()`: a method or `?` on a match that is itself postfix binds to
                // all of it, so `x?.len()` means the same.
                "." | "?" if top >= POSTFIX => true,
                _ => binding(&op).is_some_and(|power| power < top || (power == top && power != 1)),
            }
        }
        Some(TokenTree::Ident(ident)) => ident != "as" || top >= 13,
        // A block after a condition; not after a bare name, which could open a struct literal.
        Some(TokenTree::Group(group))
            if top >= POSTFIX && group.delimiter() == Delimiter::Bracket =>
        {
            true
        }
        Some(TokenTree::Group(group)) => {
            group.delimiter() == Delimiter::Brace
                && !matches!(
                    end.checked_sub(1)
                        .and_then(|last| tokens.get(last))
                        .map(|tok| &tok.tree),
                    Some(TokenTree::Ident(_))
                )
        }
        Some(TokenTree::Literal(_)) => false,
    };
    before_ok && after_ok
}

/// How many tokens from the start of `tokens` the whole `pattern` matches, if it does.
fn matches(
    tokens: &[Tok],
    pattern: &[Pat],
    bound: &mut BTreeMap<String, (usize, usize)>,
    source: &str,
    mode: Hole,
) -> Option<usize> {
    let Some((first, rest)) = pattern.split_first() else {
        return Some(0);
    };
    match first {
        Pat::Hole(name) => {
            let lengths: Vec<usize> =
                if mode != Hole::Operand && matches!(rest.first(), Some(Pat::Punct('>'))) {
                    // The rule puts the hole between `<` and `>` (`fn $f<$g>(…)`): it takes the
                    // generics to their matching `>`, commas and nested `<…>` and all.
                    let len = generics_run(tokens);
                    (len > 0).then_some(len).into_iter().collect()
                } else if mode == Hole::Run {
                    // A statement or item rule: a hole takes a run of tokens short of a `;` and of
                    // the first `{…}` (a body), the longest that lets the rest match; the last one
                    // runs to the `;` or through that body.
                    // A `;`, a `,` or a `=>` at this level ends a statement, an argument, an arm.
                    let to_semi = tokens
                        .iter()
                        .enumerate()
                        .position(|(at, tok)| match &tok.tree {
                            TokenTree::Punct(p) if matches!(p.as_char(), ';' | ',') => true,
                            TokenTree::Punct(p) if p.as_char() == '=' => {
                                matches!(
                                    tokens.get(at.saturating_add(1)).map(|next| &next.tree),
                                    Some(TokenTree::Punct(next)) if next.as_char() == '>'
                                ) && p.spacing() == proc_macro2::Spacing::Joint
                            }
                            TokenTree::Punct(_)
                            | TokenTree::Group(_)
                            | TokenTree::Ident(_)
                            | TokenTree::Literal(_) => false,
                        })
                        .unwrap_or(tokens.len());
                    let body = tokens.iter().take(to_semi).position(|tok| {
                    matches!(&tok.tree, TokenTree::Group(g) if g.delimiter() == Delimiter::Brace)
                });
                    if rest.is_empty() {
                        let len = body.map_or(to_semi, |at| at.saturating_add(1));
                        (len > 0).then_some(len).into_iter().collect()
                    } else {
                        let longest = body.map_or(to_semi, |at| at.max(1));
                        (1..=longest).rev().collect()
                    }
                } else {
                    // An operand only: the run stops at the first token an operand cannot
                    // contain; a `{…}` block is an operand of its own.
                    let longest = match tokens.first().map(|tok| &tok.tree) {
                        Some(TokenTree::Group(g)) if g.delimiter() == Delimiter::Brace => 1,
                        // In a type rule a hole is a whole type, generics and all (`Vec<Token>`).
                        _ if mode == Hole::Type => type_run(tokens),
                        _ => operand_run(tokens),
                    };
                    // At the end of the pattern the whole operand; inside it the shortest run that
                    // lets the rest match. A repeated name must match the same text.
                    if rest.is_empty() {
                        (longest > 0).then_some(longest).into_iter().collect()
                    } else {
                        (1..=longest).collect()
                    }
                };
            for len in lengths {
                let (Some(head), Some(last)) = (tokens.first(), tokens.get(len.saturating_sub(1)))
                else {
                    break;
                };
                let text = source.get(head.start..last.end).unwrap_or("");
                if let Some(&(s, e)) = bound.get(name)
                    && source.get(s..e) != Some(text)
                {
                    continue;
                }
                let mut tried = bound.clone();
                tried.insert(name.clone(), (head.start, last.end));
                if let Some(used) = matches(
                    tokens.get(len..).unwrap_or_default(),
                    rest,
                    &mut tried,
                    source,
                    mode,
                ) {
                    *bound = tried;
                    return Some(len.saturating_add(used));
                }
            }
            None
        }
        Pat::Word(_) | Pat::Punct(_) | Pat::Literal(_) | Pat::Group(..) => {
            let (tok, after) = tokens.split_first()?;
            if !same(tok, first, bound, source, mode) {
                return None;
            }
            matches(after, rest, bound, source, mode).map(|used| used.saturating_add(1))
        }
    }
}

/// Whether a token can be part of an operand: a name (not a keyword), a literal, a `(…)` or
/// `[…]` group, or the `.`, `:`, `?` and `!` of method calls, paths, the try operator, macros
/// and negation. Binary operators, `=`, `,`, `;`, `&`, `*`, `{…}` blocks and keywords end an
/// operand.
fn operand_part(tok: &Tok) -> bool {
    const KEYWORDS: [&str; 20] = [
        "let", "return", "if", "else", "match", "while", "for", "loop", "in", "as", "move",
        "break", "continue", "fn", "impl", "where", "mut", "ref", "unsafe", "async",
    ];
    match &tok.tree {
        TokenTree::Ident(ident) => !KEYWORDS.contains(&ident.to_string().as_str()),
        TokenTree::Literal(_) => true,
        // A call's `(…)` and an index's `[…]` continue an operand; a `{…}` block ends it.
        TokenTree::Group(group) => group.delimiter() != Delimiter::Brace,
        TokenTree::Punct(punct) => matches!(punct.as_char(), '.' | ':' | '?' | '!'),
    }
}

/// How many tokens from the start form one operand. Beyond `operand_part`, two things need
/// the neighbours: `..` is a range, not two field accesses (`i + 1..` holds the operand `1`),
/// and a lone `:` is a field or a type, while `::` is a path.
fn operand_run(tokens: &[Tok]) -> usize {
    // An operand starts with a name, a literal or a bracket, never with `.`, `:`, `?` or `!`;
    // a path from the crate root (`::time::now()`) starts with its joint `::`.
    let rooted = matches!(
        (tokens.first().map(|tok| &tok.tree), tokens.get(1).map(|tok| &tok.tree)),
        (Some(TokenTree::Punct(a)), Some(TokenTree::Punct(b)))
            if a.as_char() == ':' && a.spacing() == proc_macro2::Spacing::Joint && b.as_char() == ':'
    );
    // A prefix (`&x`, `&mut x`, `*x`, `-x`, `!x`) belongs to the operand it stands before.
    if let Some(TokenTree::Punct(prefix)) = tokens.first().map(|tok| &tok.tree)
        && matches!(prefix.as_char(), '&' | '*' | '-' | '!')
        && !(prefix.as_char() == '&' && prefix.spacing() == proc_macro2::Spacing::Joint)
    {
        let rest = tokens.get(1..).unwrap_or_default();
        let skip_mut = usize::from(
            prefix.as_char() == '&'
                && matches!(rest.first().map(|tok| &tok.tree), Some(TokenTree::Ident(i)) if i == "mut"),
        );
        let inner = operand_run(rest.get(skip_mut..).unwrap_or_default());
        return if inner == 0 {
            0
        } else {
            inner.saturating_add(1).saturating_add(skip_mut)
        };
    }
    if !rooted
        && matches!(
            tokens.first().map(|tok| &tok.tree),
            Some(TokenTree::Punct(_))
        )
    {
        return 0;
    }
    let mut at = 0_usize;
    while let Some(tok) = tokens.get(at) {
        if !operand_part(tok) {
            break;
        }
        if let TokenTree::Punct(punct) = &tok.tree {
            let joint = punct.spacing() == proc_macro2::Spacing::Joint;
            let next_is = |c: char| matches!(tokens.get(at.saturating_add(1)).map(|tok| &tok.tree), Some(TokenTree::Punct(p)) if p.as_char() == c);
            let after_joint_colon = at.checked_sub(1).is_some_and(|prev| {
                matches!(tokens.get(prev).map(|tok| &tok.tree), Some(TokenTree::Punct(p)) if p.as_char() == ':' && p.spacing() == proc_macro2::Spacing::Joint)
            });
            match punct.as_char() {
                '.' if joint && next_is('.') => break,
                ':' if (!joint || !next_is(':')) && !after_joint_colon => break,
                _ => {}
            }
        }
        at = at.saturating_add(1);
    }
    at
}

fn same(
    tok: &Tok,
    pat: &Pat,
    bound: &mut BTreeMap<String, (usize, usize)>,
    source: &str,
    mode: Hole,
) -> bool {
    match (&tok.tree, pat) {
        (TokenTree::Ident(ident), Pat::Word(word)) => ident == word,
        (TokenTree::Punct(punct), Pat::Punct(c)) => punct.as_char() == *c,
        (TokenTree::Literal(literal), Pat::Literal(text)) => literal.to_string() == *text,
        (TokenTree::Group(group), Pat::Group(delimiter, inner)) => {
            if group.delimiter() != *delimiter {
                return false;
            }
            // A placeholder alone in brackets takes everything between them, comments too.
            if let [Pat::Hole(name)] = inner.as_slice() {
                let (start, end) = (tok.start.saturating_add(1), tok.end.saturating_sub(1));
                let text = source.get(start..end).unwrap_or("");
                if text.trim().is_empty() {
                    return false;
                }
                if let Some(&(s, e)) = bound.get(name) {
                    return source.get(s..e) == Some(text);
                }
                bound.insert(name.clone(), (start, end));
                return true;
            }
            let used = matches(&tok.inner, inner, bound, source, mode);
            // A trailing `,` the rule does not write (`f(\n    a,\n    b,\n)`) is the same list.
            let trailing_comma = matches!(
                tok.inner.last().map(|last| &last.tree),
                Some(TokenTree::Punct(p)) if p.as_char() == ','
            ) && !matches!(inner.last(), Some(Pat::Punct(',')));
            used == Some(tok.inner.len())
                || (trailing_comma && used == Some(tok.inner.len().saturating_sub(1)))
        }
        _ => false,
    }
}

/// The replacement with every `$name` replaced by the source text it matched.
/// The inside of a text that is one parenthesised expression, `(x >> 3)` → `x >> 3`; any other
/// text as it is (`(a)(b)` and `(a, b)` are not one).
fn unwrapped(text: &str) -> &str {
    let trimmed = text.trim();
    let Some(inner) = trimmed
        .strip_prefix('(')
        .and_then(|rest| rest.strip_suffix(')'))
    else {
        return text;
    };
    let mut depth = 0_i32;
    for c in inner.chars() {
        match c {
            '(' | '[' | '{' => depth = depth.saturating_add(1),
            ')' | ']' | '}' => {
                depth = depth.saturating_sub(1);
                if depth < 0 {
                    return text; // the first `(` closes before the end
                }
            }
            ',' if depth == 0 => return text, // a tuple
            _ => {}
        }
    }
    if depth == 0 { inner } else { text }
}

fn fill(replacement: &str, bound: &BTreeMap<String, (usize, usize)>, source: &str) -> String {
    let mut out = String::with_capacity(replacement.len());
    let mut rest = replacement;
    while let Some(at) = rest.find('$') {
        out.push_str(rest.get(..at).unwrap_or(""));
        let after = rest.get(at.saturating_add(1)..).unwrap_or("");
        // `$$T` writes the text `$T`.
        if let Some(escaped) = after.strip_prefix('$') {
            out.push('$');
            rest = escaped;
            continue;
        }
        let len = after
            .find(|c: char| !(c.is_alphanumeric() || c == '_'))
            .unwrap_or(after.len());
        let name = after.get(..len).unwrap_or("");
        match bound.get(name).and_then(|(s, e)| source.get(*s..*e)) {
            Some(text) if !name.is_empty() => {
                // A body bound with its own line breaks (`{ $b }` over a multi-line block) keeps
                // them: the rule's spaces beside it would trail a line or push the `}` over.
                let mut rest_after = after.get(len..).unwrap_or("");
                if text.trim_start_matches([' ', '\t']).starts_with('\n') {
                    out.truncate(out.trim_end_matches([' ', '\t']).len());
                }
                if text.trim_end_matches([' ', '\t']).ends_with('\n') {
                    rest_after = rest_after.trim_start_matches([' ', '\t']);
                }
                // `usize::from($a)` with `$a` = `(x >> 3)`: one pair of parentheses is enough.
                let inside_call = out.ends_with('(') && rest_after.starts_with(')');
                // A text with an operator of its own (`a + b`, bound by a statement rule) next to
                // a method, `?`, an index or an operator keeps its meaning only in parentheses.
                let tight_after = rest_after.starts_with(['.', '?', '[']);
                let tight_before = out
                    .trim_end()
                    .ends_with(['&', '*', '-', '!', '+', '/', '%', '^', '|']);
                let loose = binding_of_text(text) < POSTFIX;
                if inside_call {
                    out.push_str(unwrapped(text));
                } else if loose && (tight_after || tight_before) {
                    out.push('(');
                    out.push_str(text);
                    out.push(')');
                } else {
                    out.push_str(text);
                }
                rest = rest_after;
            }
            Some(_) | None => {
                out.push('$');
                out.push_str(name);
                rest = after.get(len..).unwrap_or("");
            }
        }
    }
    out.push_str(rest);
    out
}

#[cfg(test)]
mod tests {
    use super::{Options, find_all, flatten, journal_write, parse_rule, restore, run};
    use std::str::FromStr;
    use std::time::Instant;

    fn opts(apply: bool) -> Options<'static> {
        Options {
            apply,
            ..Options::default()
        }
    }

    fn apply(rule: &str, source: &str) -> String {
        let (pattern, replacement) = parse_rule(rule).unwrap();
        let tokens = flatten(proc_macro2::TokenStream::from_str(source).unwrap());
        let mut found = Vec::new();
        find_all(
            &tokens,
            &pattern,
            &replacement,
            source,
            &mut found,
            &mut Vec::new(),
        );
        found.sort_by_key(|(s, _, _)| *s);
        let mut out = String::new();
        let mut cursor = 0;
        for (s, e, with) in found {
            out.push_str(source.get(cursor..s).unwrap());
            out.push_str(&with);
            cursor = e;
        }
        out.push_str(source.get(cursor..).unwrap());
        out
    }

    #[test]
    fn statement_and_item_rules_take_runs_and_bodies() {
        let source = "mod m {\n    pub fn a() -> u8 { 1 }\n    pub fn b() {}\n}\nfn f() { for x in 0..3 { g(x); } }\n";
        assert_eq!(
            apply("pub fn $a() $b ==>> fn $a() $b", source),
            "mod m {\n    fn a() -> u8 { 1 }\n    fn b() {}\n}\nfn f() { for x in 0..3 { g(x); } }\n"
        );
        assert_eq!(
            apply("for $x in $r $b ==>> for $x in ($r).rev() $b", source),
            "mod m {\n    pub fn a() -> u8 { 1 }\n    pub fn b() {}\n}\nfn f() { for x in (0..3).rev() { g(x); } }\n"
        );
    }

    #[test]
    fn a_statement_rule_stops_at_an_arm_and_keeps_precedence() {
        let source = "fn f(a: u8, b: u8) -> u8 { let x = a + b; match a { 1 => return x, _ => return b } }\n";
        assert_eq!(
            apply("let $a = $b; ==>> let $a = $b.min(1);", source),
            "fn f(a: u8, b: u8) -> u8 { let x = (a + b).min(1); match a { 1 => return x, _ => return b } }\n"
        );
        assert_eq!(
            apply("return $x ==>> return Ok($x)", source),
            "fn f(a: u8, b: u8) -> u8 { let x = a + b; match a { 1 => return Ok(x), _ => return Ok(b) } }\n"
        );
    }

    #[test]
    fn a_multi_line_replacement_takes_the_indentation_of_its_place() {
        let source = "fn f() {\n        let x = old(1);\n}\n";
        assert_eq!(
            apply("old($a) ==>> {\n    let y = $a;\n    y\n}", source),
            "fn f() {\n        let x = {\n            let y = 1;\n            y\n        };\n}\n"
        );
    }

    #[test]
    fn a_hole_between_angle_brackets_takes_the_generics_and_a_body_keeps_its_lines() {
        let source = "impl L {\n    pub fn with_name<N: Into<Cow<'static, str>>>(mut self, name: N) -> Self {\n        self.n = name.into();\n        self\n    }\n}\n";
        assert_eq!(
            apply(
                "pub fn $f<$g>($a) -> Self { $b } ==>> #[must_use]\npub fn $f<$g>($a) -> Self { $b }",
                source
            ),
            "impl L {\n    #[must_use]\n    pub fn with_name<N: Into<Cow<'static, str>>>(mut self, name: N) -> Self {\n        self.n = name.into();\n        self\n    }\n}\n"
        );
    }

    #[test]
    fn one_name_for_another_is_renamed_everywhere_it_stands_but_not_after_a_dot() {
        let source = "fn f() { let req1 = g(); h(&req1, req1.len(), x.req1); }\n";
        assert_eq!(
            apply("req1 ==>> first", source),
            "fn f() { let first = g(); h(&first, first.len(), x.req1); }\n"
        );
    }

    #[test]
    fn an_argument_hole_takes_a_prefix_a_root_path_and_a_trailing_comma() {
        let source = "fn f() {\n    let r = store\n        .load(\n            &record.id,\n            ::time::now(),\n        );\n    let a = flag.load(Ordering::Acquire);\n}\n";
        assert_eq!(
            apply("$s.load($id, $n) ==>> $s.fetch($id, $n)", source),
            "fn f() {\n    let r = store.fetch(&record.id, ::time::now());\n    let a = flag.load(Ordering::Acquire);\n}\n"
        );
    }

    #[test]
    fn a_hole_in_a_type_rule_takes_a_whole_generic_type() {
        let source = "fn lex(s: &str) -> Result<Vec<Token>, String> { todo() }\nfn one() -> Result<u8, String> { todo() }\n";
        assert_eq!(
            apply("-> Result<$t, String> ==>> -> Result<$t, Error>", source),
            "fn lex(s: &str) -> Result<Vec<Token>, Error> { todo() }\nfn one() -> Result<u8, Error> { todo() }\n"
        );
    }

    #[test]
    fn a_call_is_whole_before_a_method_a_range_or_a_comparison() {
        let source = "fn f(x: i8) { let c = i8::max_value().abs(); let g = i8::max_value()..2; if i8::max_value() > x {} }\n";
        assert_eq!(
            apply("i8::max_value() ==>> i8::MAX", source),
            "fn f(x: i8) { let c = i8::MAX.abs(); let g = i8::MAX..2; if i8::MAX > x {} }\n"
        );
    }

    #[test]
    fn a_macro_placeholder_is_written_with_two_dollars_and_an_unbound_one_is_refused() {
        let source = "macro_rules! m { ($t:ty) => { impl X for $t {} }; }\n";
        assert_eq!(
            apply("impl X for $$t ==>> impl X for $$t where $$t: Copy", source),
            "macro_rules! m { ($t:ty) => { impl X for $t where $t: Copy {} }; }\n"
        );
        let refused = parse_rule("impl X for $t ==>> impl X for $U")
            .unwrap_err()
            .to_string();
        assert!(
            refused.contains("$U, which the pattern does not bind"),
            "{refused}"
        );
    }

    #[test]
    fn placeholders_take_whole_trees_and_keep_their_text() {
        let source = "fn f(v: &[u8], t: T) -> Option<u8> {\n    let a = self.values.get(i + 1).unwrap();\n    let b = v.get( 2 /* two */ ).unwrap();\n    Some(a + b)\n}\n";
        let out = apply("$v.get($i).unwrap() ==>> $v.get($i)?", source);
        assert_eq!(
            out,
            "fn f(v: &[u8], t: T) -> Option<u8> {\n    let a = self.values.get(i + 1)?;\n    let b = v.get( 2 /* two */ )?;\n    Some(a + b)\n}\n"
        );
    }

    #[test]
    fn a_placeholder_never_crosses_an_operator() {
        // `x * y + 1` is `(x * y) + 1`: `y + 1` is not an expression there, so a rule for
        // `$a + 1` must leave it alone (taking `x * y` or `y` would both change the result).
        let source = "fn f(x: u8, y: u8) -> u8 { x * y + 1 }";
        assert_eq!(apply("$a + 1 ==>> $a.saturating_add(1)", source), source);
        let alone = "fn f(x: u8) -> u8 { let z = x + 1; z }";
        assert_eq!(
            apply("$a + 1 ==>> $a.saturating_add(1)", alone),
            "fn f(x: u8) -> u8 { let z = x.saturating_add(1); z }"
        );
        // A whole operand at the end of a pattern, not its first token.
        let chain = "fn g() { let ok = a == b.c(); }";
        assert_eq!(
            apply("$x == $y ==>> $x.eq(&$y)", chain),
            "fn g() { let ok = a.eq(&b.c()); }"
        );
        // Nothing in front of `self` is taken: `let` ends an operand.
        let start = "fn h() { let v = self.items.first().unwrap(); }";
        assert_eq!(
            apply("$v.first().unwrap() ==>> $v.first()?", start),
            "fn h() { let v = self.items.first()?; }"
        );
    }

    #[test]
    fn a_match_inside_a_larger_expression_is_left_alone() {
        // `x += 1 + y` is not `x += 1`; `*count += 1` is not `count += 1`.
        let source = "fn f() { x += 1 + y; *count += 1; total += 1; m.insert(k, { n += 1; n }); }";
        assert_eq!(
            apply("$a += 1 ==>> $a = $a.saturating_add(1)", source),
            "fn f() { x += 1 + y; *count += 1; total = total.saturating_add(1); m.insert(k, { n = n.saturating_add(1); n }); }"
        );
    }

    #[test]
    fn a_block_ends_an_operand() {
        // `if x == len { break; } len += 1` must not bind `$a` to `len { break; } len`.
        let source = "fn f() { loop { if x == len { break; } len += 1; } }";
        assert_eq!(
            apply("$a += 1 ==>> $a = $a.saturating_add(1)", source),
            "fn f() { loop { if x == len { break; } len = len.saturating_add(1); } }"
        );
    }

    #[test]
    fn a_repeated_placeholder_must_match_the_same_text() {
        let source = "fn f() { let _ = a == a; let _ = a == b; }";
        assert_eq!(
            apply("$x == $x ==>> true", source),
            "fn f() { let _ = true; let _ = a == b; }"
        );
    }

    #[test]
    fn matches_inside_groups_and_macros() {
        let source = "fn t() { assert!(!list.is_empty()); vec![assert!(!x.y().is_empty())]; }";
        let out = apply(
            "assert!(!$x.is_empty()) ==>> assert_ne!($x.len(), 0)",
            source,
        );
        assert_eq!(
            out,
            "fn t() { assert_ne!(list.len(), 0); vec![assert_ne!(x.y().len(), 0)]; }"
        );
    }

    /// A one-crate package at `dir`, named so its cached build is its own.
    fn crate_at(dir: &std::path::Path, name: &str) {
        std::fs::write(
            dir.join("Cargo.toml"),
            format!("[package]\nname = \"{name}\"\nversion = \"0.0.0\"\nedition = \"2024\"\n\n[workspace]\n"),
        )
        .unwrap();
    }

    #[test]
    fn the_compiler_rejected_places_are_handed_back_and_the_rest_kept() {
        let dir = std::env::temp_dir().join(format!("hydra-rewrite-verify-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("src")).unwrap();
        std::fs::write(dir.join("gate.sh"), "#!/bin/sh\n").unwrap();
        crate_at(&dir, "hydra_rewrite_verify");
        std::fs::write(
            dir.join("src/lib.rs"),
            "pub fn f(mut x: u8) -> u8 {\n    x += 1;\n    x\n}\n\npub fn g() -> i32 {\n    let mut n = 0;\n    n += 1;\n    n\n}\n",
        )
        .unwrap();
        let out = run(
            &dir,
            "$a += 1 ==>> $a = $a.saturating_add(1)",
            &opts(true),
            Instant::now(),
        )
        .unwrap();
        assert!(out.contains("handed back 1 in 1 kinds"), "{out}");
        assert!(out.contains("  ×1 [E0689] can't call method `saturating_add` on ambiguous numeric type `{integer}`"), "{out}");
        assert!(out.contains("      help: you must specify a type for this binding, like `i32`\n      at: src/lib.rs:8\n"), "{out}");
        assert!(out.contains("rewritten, compiling: 1 places kept"), "{out}");
        assert_eq!(
            std::fs::read_to_string(dir.join("src/lib.rs")).unwrap(),
            "pub fn f(mut x: u8) -> u8 {\n    x = x.saturating_add(1);\n    x\n}\n\npub fn g() -> i32 {\n    let mut n = 0;\n    n += 1;\n    n\n}\n"
        );
        std::fs::remove_dir_all(&dir).ok();
    }

    /// The fixture of the hand-back test: one place compiles, one the compiler rejects.
    fn two_places(name: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("hydra-rewrite-{name}-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("src")).unwrap();
        std::fs::write(dir.join("gate.sh"), "#!/bin/sh\n").unwrap();
        crate_at(&dir, &format!("hydra_rewrite_{name}"));
        std::fs::write(
            dir.join("src/lib.rs"),
            "pub fn f(mut x: u8) -> u8 {\n    x += 1;\n    x\n}\n\npub fn g() -> i32 {\n    let mut n = 0;\n    n += 1;\n    n\n}\n",
        )
        .unwrap();
        dir
    }

    const BUMP: &str = "$a += 1 ==>> $a = $a.saturating_add(1)";

    #[test]
    fn an_error_a_rewrite_causes_elsewhere_in_its_function_hands_that_place_back() {
        let dir = std::env::temp_dir().join(format!("hydra-rewrite-infer-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("src")).unwrap();
        std::fs::write(dir.join("gate.sh"), "#!/bin/sh\n").unwrap();
        crate_at(&dir, "hydra_rewrite_infer");
        // Naming usize makes `n` a usize, and the error is at the return two lines down.
        std::fs::write(
            dir.join("src/lib.rs"),
            "pub fn g() -> i32 {\n    let mut n = 0;\n    n += 1;\n    n\n}\n\npub fn h() -> usize {\n    let mut k = 0;\n    k += 1;\n    k\n}\n",
        )
        .unwrap();
        let options = Options {
            expect: Some("places=2 handed=1"),
            apply: true,
            ..Options::default()
        };
        let out = run(
            &dir,
            "$a += 1 ==>> $a = usize::saturating_add($a, 1)",
            &options,
            Instant::now(),
        )
        .unwrap();
        assert!(
            out.starts_with("as expected: places=2 files=1 left=0 handed=1 fixed=0 (1 kept)"),
            "{out}"
        );
        assert!(
            out.contains("[E0308] mismatched types") && out.contains("at: src/lib.rs:3"),
            "{out}"
        );
        let after = std::fs::read_to_string(dir.join("src/lib.rs")).unwrap();
        assert!(
            after.contains("    n += 1;\n")
                && after.contains("    k = usize::saturating_add(k, 1);\n"),
            "{after}"
        );
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn an_accepted_kind_is_fixed_by_the_compilers_own_suggestion() {
        let dir = two_places("accept");
        let options = Options {
            accept: Some("E0689"),
            expect: Some("places=2 handed=0 fixed=1 tests"),
            apply: true,
            ..Options::default()
        };
        let out = run(&dir, BUMP, &options, Instant::now()).unwrap();
        assert!(out.starts_with("as expected: places=2 files=1 left=0 handed=0 fixed=1 (2 kept), compiling, tests pass"), "{out}");
        assert!(out.contains("  ×1 [E0689] can't call method `saturating_add` on ambiguous numeric type `{integer}`"), "{out}");
        assert!(out.contains("      src/lib.rs: 7 +`: i32`"), "{out}");
        assert_eq!(
            std::fs::read_to_string(dir.join("src/lib.rs")).unwrap(),
            "pub fn f(mut x: u8) -> u8 {\n    x = x.saturating_add(1);\n    x\n}\n\npub fn g() -> i32 {\n    let mut n: i32 = 0;\n    n = n.saturating_add(1);\n    n\n}\n"
        );
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn a_suggestion_that_does_not_compile_hands_the_place_back_without_it() {
        let dir =
            std::env::temp_dir().join(format!("hydra-rewrite-wrongfix-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("src")).unwrap();
        std::fs::write(dir.join("gate.sh"), "#!/bin/sh\n").unwrap();
        crate_at(&dir, "hydra_rewrite_wrongfix");
        // The compiler suggests `: i32`, but `n` indexes a slice: the fix fails, the place goes back.
        let before = "pub fn g(v: &[u8]) -> u8 {\n    let mut n = 0;\n    n += 1;\n    v[n]\n}\n";
        std::fs::write(dir.join("src/lib.rs"), before).unwrap();
        let options = Options {
            accept: Some("all"),
            apply: true,
            ..Options::default()
        };
        let out = run(&dir, BUMP, &options, Instant::now()).unwrap();
        assert!(
            out.contains("handed back 1") && !out.contains("fixed by the compiler"),
            "{out}"
        );
        assert_eq!(
            std::fs::read_to_string(dir.join("src/lib.rs")).unwrap(),
            before
        );
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn a_fix_that_breaks_another_place_of_its_function_is_taken_back_not_that_place() {
        let dir =
            std::env::temp_dir().join(format!("hydra-rewrite-fixreach-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("src")).unwrap();
        std::fs::write(dir.join("gate.sh"), "#!/bin/sh\n").unwrap();
        crate_at(&dir, "hydra_rewrite_fixreach");
        // `n` is ambiguous at line 4; the compiler's `: i32` for it breaks line 5, where `n`
        // must stay a u32. Line 5 compiled before that fix and must be kept.
        std::fs::write(
            dir.join("src/lib.rs"),
            "pub fn g(m: u32) -> u32 {\n    let mut n = 0;\n    let mut k = m;\n    n += 1;\n    k += n;\n    k\n}\n",
        )
        .unwrap();
        let options = Options {
            accept: Some("E0689"),
            apply: true,
            ..Options::default()
        };
        let out = run(
            &dir,
            BUMP.replace("1 ==>>", "$b ==>>")
                .replace("(1)", "($b)")
                .as_str(),
            &options,
            Instant::now(),
        )
        .unwrap();
        // Line 5 is kept; line 4 goes back, saying the compiler's guess was tried and failed.
        assert!(out.contains("rewritten, compiling: 1 places kept"), "{out}");
        assert!(
            out.starts_with(
                "1 places in 1 files:\n  src/lib.rs:5: k += n → k = k.saturating_add(n)\n"
            ),
            "{out}"
        );
        assert!(
            out.contains("tried the compiler's `: i32`, then: [E0308] mismatched types")
                && out.contains("at: src/lib.rs:4"),
            "{out}"
        );
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn met_expectations_are_answered_in_one_line() {
        let dir = two_places("met");
        let options = Options {
            expect: Some("places=2 files=1 left=0 handed=1 tests"),
            apply: true,
            ..Options::default()
        };
        let out = run(&dir, BUMP, &options, Instant::now()).unwrap();
        let first = out.lines().next().unwrap();
        assert!(
            first.starts_with(
                "as expected: places=2 files=1 left=0 handed=1 fixed=0 (1 kept), compiling, tests pass "
            ),
            "{out}"
        );
        // Only what Claude could not foresee follows: the place the compiler rejected.
        assert!(out.contains("at: src/lib.rs:8"), "{out}");
        assert!(!out.contains("src/lib.rs:2: x += 1 →"), "{out}");
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn an_expectation_the_plan_contradicts_writes_nothing() {
        let dir = two_places("unmet");
        let before = std::fs::read_to_string(dir.join("src/lib.rs")).unwrap();
        let options = Options {
            expect: Some("places=5"),
            apply: true,
            ..Options::default()
        };
        let error = run(&dir, BUMP, &options, Instant::now())
            .unwrap_err()
            .to_string();
        assert!(
            error.starts_with(
                "nothing written, not as expected: places expected 5, is 2\n2 places in 1 files:"
            ),
            "{error}"
        );
        assert_eq!(
            std::fs::read_to_string(dir.join("src/lib.rs")).unwrap(),
            before
        );
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn an_expectation_only_the_compiler_can_judge_puts_everything_back() {
        let dir = two_places("handed");
        let before = std::fs::read_to_string(dir.join("src/lib.rs")).unwrap();
        let options = Options {
            expect: Some("handed=0"),
            apply: true,
            ..Options::default()
        };
        let error = run(&dir, BUMP, &options, Instant::now())
            .unwrap_err()
            .to_string();
        assert!(
            error.starts_with(
                "nothing kept, every file is as it was: handed expected 0, the compiler rejected 1"
            ),
            "{error}"
        );
        assert!(error.contains("at: src/lib.rs:8"), "{error}");
        assert_eq!(
            std::fs::read_to_string(dir.join("src/lib.rs")).unwrap(),
            before
        );
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn failing_tests_put_everything_back() {
        let dir = two_places("tests");
        std::fs::write(
            dir.join("src/lib.rs"),
            "pub fn f(x: u8) -> u8 {\n    x + 1\n}\n\n#[test]\nfn adds_one() {\n    assert_eq!(f(1), 2);\n}\n\n#[test]\nfn already_broken() {\n    assert_eq!(f(1), 3);\n}\n",
        )
        .unwrap();
        let before = std::fs::read_to_string(dir.join("src/lib.rs")).unwrap();
        // Adding 2 where the test pins adding 1: it compiles, and the test notices.
        let options = Options {
            expect: Some("tests"),
            apply: true,
            ..Options::default()
        };
        let error = run(
            &dir,
            "$a + 1 ==>> $a.wrapping_add(2)",
            &options,
            Instant::now(),
        )
        .unwrap_err()
        .to_string();
        assert!(
            error.starts_with("nothing kept, every file is as it was: it compiles, but 1 tests fail with it that passed without it:
  adds_one"),
            "{error}"
        );
        assert_eq!(
            std::fs::read_to_string(dir.join("src/lib.rs")).unwrap(),
            before
        );
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn tests_still_run_when_a_cargo_lint_stops_cargo_test() {
        let dir =
            std::env::temp_dir().join(format!("hydra-rewrite-cargo-lint-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("src")).unwrap();
        std::fs::create_dir_all(dir.join("unused/src")).unwrap();
        std::fs::write(dir.join("gate.sh"), "#!/bin/sh\n").unwrap();
        std::fs::write(
            dir.join("Cargo.toml"),
            "[package]\nname = \"hydra_rw_lint\"\nversion = \"0.0.0\"\nedition = \"2024\"\n\n[dependencies]\nhydra_rw_unused = { path = \"unused\" }\n\n[lints.cargo]\nunused_dependencies = \"deny\"\n\n[workspace]\nmembers = [\"unused\"]\n",
        )
        .unwrap();
        std::fs::write(
            dir.join("unused/Cargo.toml"),
            "[package]\nname = \"hydra_rw_unused\"\nversion = \"0.0.0\"\nedition = \"2024\"\n",
        )
        .unwrap();
        std::fs::write(dir.join("unused/src/lib.rs"), "").unwrap();
        std::fs::write(
            dir.join("src/lib.rs"),
            "pub fn f(x: u8) -> u8 {\n    x + 1\n}\n\n#[test]\nfn adds_one() {\n    assert_eq!(f(1), 2);\n}\n",
        )
        .unwrap();
        let before = std::fs::read_to_string(dir.join("src/lib.rs")).unwrap();
        let options = Options {
            expect: Some("tests"),
            apply: true,
            ..Options::default()
        };
        let error = run(
            &dir,
            "$a + 1 ==>> $a.wrapping_add(2)",
            &options,
            Instant::now(),
        )
        .unwrap_err()
        .to_string();
        assert!(
            error.contains(
                "1 tests fail with it that passed without it:
  adds_one"
            ),
            "{error}"
        );
        assert_eq!(
            std::fs::read_to_string(dir.join("src/lib.rs")).unwrap(),
            before
        );
        let out = run(
            &dir,
            "$a + 1 ==>> $a.wrapping_add(1)",
            &options,
            Instant::now(),
        )
        .unwrap();
        assert!(
            out.contains("tests pass") && out.contains("doc tests not run"),
            "{out}"
        );
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn a_test_failing_before_the_rewrite_is_not_its_doing() {
        let dir = two_places("baseline");
        std::fs::write(
            dir.join("src/lib.rs"),
            "pub fn f(x: u8) -> u8 {\n    x + 1\n}\n\n#[test]\nfn already_broken() {\n    assert_eq!(f(1), 3);\n}\n",
        )
        .unwrap();
        let options = Options {
            expect: Some("places=1 tests"),
            apply: true,
            ..Options::default()
        };
        let out = run(
            &dir,
            "$a + 1 ==>> $a.wrapping_add(1)",
            &options,
            Instant::now(),
        )
        .unwrap();
        assert!(
            out.contains("tests pass")
                && out.contains(
                    "1 tests fail with and without the rewrite (not its doing): already_broken"
                ),
            "{out}"
        );
        assert!(
            std::fs::read_to_string(dir.join("src/lib.rs"))
                .unwrap()
                .contains("x.wrapping_add(1)")
        );
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn printed_lines_point_into_the_file_as_it_now_is() {
        let dir = two_places("lines");
        // A replacement two lines long: the kept place above pushes the handed-back one down.
        let rule = "$a += 1 ==>> $a = $a\n        .saturating_add(1)";
        let out = run(&dir, rule, &opts(true), Instant::now()).unwrap();
        assert!(out.contains("at: src/lib.rs:9\n"), "{out}");
        let after = std::fs::read_to_string(dir.join("src/lib.rs")).unwrap();
        assert_eq!(after.lines().nth(8), Some("    n += 1;"), "{after}");
        // And the at: given back reaches exactly that place.
        let follow = Options {
            at: Some("src/lib.rs:9"),
            ..Options::default()
        };
        let plan = run(
            &dir,
            "$a += 1 ==>> $a = i32::saturating_add($a, 1)",
            &follow,
            Instant::now(),
        )
        .unwrap();
        assert!(
            plan.starts_with("1 places in 1 files:\n  src/lib.rs:9: n += 1 →"),
            "{plan}"
        );
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn a_rule_scoped_with_at_touches_only_those_places() {
        let dir = two_places("at");
        let options = Options {
            at: Some("src/lib.rs:8"),
            apply: true,
            ..Options::default()
        };
        // The answer to the kind handed back: a rule just for its places.
        // (`n.saturating_add(1_i32)` would still be a method on an ambiguous integer; naming the
        // type in the path is not.)
        let out = run(
            &dir,
            "$a += 1 ==>> $a = i32::saturating_add($a, 1)",
            &options,
            Instant::now(),
        )
        .unwrap();
        assert!(
            out.starts_with(
                "1 places in 1 files:\n  src/lib.rs:8: n += 1 → n = i32::saturating_add(n, 1)\n"
            ),
            "{out}"
        );
        assert!(out.contains("rewritten, compiling: 1 places kept"), "{out}");
        let after = std::fs::read_to_string(dir.join("src/lib.rs")).unwrap();
        assert!(
            after.contains("    x += 1;\n")
                && after.contains("    n = i32::saturating_add(n, 1);\n"),
            "{after}"
        );
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn several_rules_go_in_one_call_and_the_earlier_wins_where_both_match() {
        let dir = std::env::temp_dir().join(format!("hydra-rewrite-rules-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("src")).unwrap();
        std::fs::write(dir.join("gate.sh"), "#!/bin/sh\n").unwrap();
        crate_at(&dir, "hydra_rewrite_rules");
        std::fs::write(
            dir.join("src/lib.rs"),
            "pub fn f(x: u8, y: u8) -> u8 {\n    let a = x + 1;\n    let b = y - 1;\n    a + y\n}\n",
        )
        .unwrap();
        let rules = "// counters first\n$a + 1 ==>> $a.saturating_add(1)\n$a - 1 ==>> $a\n    .saturating_sub(1)\n$a + $b ==>> $a.wrapping_add($b)\n$a * 3 ==>> $a";
        let out = run(&dir, rules, &opts(true), Instant::now()).unwrap();
        assert!(
            out.starts_with(
                "4 rules · rule 1: 1 · rule 2: 1 · rule 3: 1 · rule 4: 0\n3 places in 1 files:"
            ),
            "{out}"
        );
        assert_eq!(
            std::fs::read_to_string(dir.join("src/lib.rs")).unwrap(),
            "pub fn f(x: u8, y: u8) -> u8 {\n    let a = x.saturating_add(1);\n    let b = y\n    .saturating_sub(1);\n    a.wrapping_add(y)\n}\n"
        );
        let error = super::parse_rules("$a + 1 ==>> $a\n$x ==>> y")
            .unwrap_err()
            .to_string();
        assert!(error.starts_with("rule 2: "), "{error}");
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn a_match_is_rewritten_exactly_where_rust_precedence_makes_it_a_whole_expression() {
        let sub = "$a.len() - $b ==>> $a.len().saturating_sub($b)";
        let add = "$a + 1 ==>> $a.saturating_add(1)";
        // Looser neighbours: the match is its own subexpression.
        assert_eq!(
            apply(sub, "if idx == b.len() - 1 { x }"),
            "if idx == b.len().saturating_sub(1) { x }"
        );
        assert_eq!(
            apply(add, "while i + 1 < n {}"),
            "while i.saturating_add(1) < n {}"
        );
        assert_eq!(
            apply(add, "let r = a + 1 - b;"),
            "let r = a.saturating_add(1) - b;"
        );
        assert_eq!(
            apply(add, "ok && i + 1 > n"),
            "ok && i.saturating_add(1) > n"
        );
        assert_eq!(
            apply("$a.unwrap() ==>> $a?", "let y = -x.unwrap();"),
            "let y = -x?;"
        );
        // Tighter neighbours: it is not, and stays as it was.
        assert_eq!(apply(add, "let r = x * y + 1;"), "let r = x * y + 1;");
        assert_eq!(apply(add, "let r = -x + 1;"), "let r = -x + 1;");
        assert_eq!(apply(add, "let r = b - a + 1;"), "let r = b - a + 1;");
        assert_eq!(
            apply("$a += $b ==>> $a = $a.saturating_add($b)", "y += d - 1;"),
            "y += d - 1;"
        );
        assert_eq!(apply(add, "let r = x + 1 as u8;"), "let r = x + 1 as u8;");
        // A brace after a bare name may open a struct literal.
        assert_eq!(
            apply(
                "$a + $b ==>> $a.wrapping_add($b)",
                "let s = a + Foo { x: 1 };"
            ),
            "let s = a + Foo { x: 1 };"
        );
    }

    #[test]
    fn a_range_and_a_field_end_an_operand_and_a_path_does_not() {
        let add = "$a + $b ==>> $a.saturating_add($b)";
        assert_eq!(
            apply(add, "let c = &v[i + 1..];"),
            "let c = &v[i.saturating_add(1)..];"
        );
        assert_eq!(
            apply(add, "let c = &v[i + 1..=n];"),
            "let c = &v[i.saturating_add(1)..=n];"
        );
        assert_eq!(
            apply(add, "let p = P { x: a + 1 };"),
            "let p = P { x: a.saturating_add(1) };"
        );
        assert_eq!(
            apply(add, "let d = a + std::u8::MAX;"),
            "let d = a.saturating_add(std::u8::MAX);"
        );
    }

    #[test]
    fn repeat_takes_nested_places_pass_by_pass_until_nothing_new() {
        let dir = std::env::temp_dir().join(format!("hydra-rewrite-repeat-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("src")).unwrap();
        std::fs::write(dir.join("gate.sh"), "#!/bin/sh\n").unwrap();
        crate_at(&dir, "hydra_rewrite_repeat");
        std::fs::write(
            dir.join("src/lib.rs"),
            "pub fn f(i: usize, j: usize, k: usize) -> usize {\n    i + 3 + j + k\n}\n",
        )
        .unwrap();
        let options = Options {
            repeat: true,
            apply: true,
            ..Options::default()
        };
        let out = run(
            &dir,
            "$a + $b ==>> $a.saturating_add($b)",
            &options,
            Instant::now(),
        )
        .unwrap();
        assert!(
            out.contains("\npass 2: places=1 files=1 handed=0 fixed=0 (1 kept), compiling"),
            "{out}"
        );
        assert!(out.contains("\npass 3: places=1"), "{out}");
        assert!(
            out.ends_with("pass 4: nothing new to rewrite, done"),
            "{out}"
        );
        assert_eq!(
            std::fs::read_to_string(dir.join("src/lib.rs")).unwrap(),
            "pub fn f(i: usize, j: usize, k: usize) -> usize {\n    i.saturating_add(3).saturating_add(j).saturating_add(k)\n}\n"
        );
        // With at: the nested places of the named line only, pass by pass; the other line stays.
        std::fs::write(
            dir.join("src/lib.rs"),
            "pub fn f(i: usize, j: usize, k: usize) -> usize {\n    i + 3 + j + k\n}\npub fn g(i: usize, j: usize) -> usize {\n    i + j + 1\n}\n",
        )
        .unwrap();
        let scoped = Options {
            repeat: true,
            at: Some("src/lib.rs:2"),
            apply: true,
            ..Options::default()
        };
        run(
            &dir,
            "$a + $b ==>> $a.saturating_add($b)",
            &scoped,
            Instant::now(),
        )
        .unwrap();
        assert_eq!(
            std::fs::read_to_string(dir.join("src/lib.rs")).unwrap(),
            "pub fn f(i: usize, j: usize, k: usize) -> usize {\n    i.saturating_add(3).saturating_add(j).saturating_add(k)\n}\npub fn g(i: usize, j: usize) -> usize {\n    i + j + 1\n}\n"
        );
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn a_looser_replacement_is_put_in_parentheses_where_its_neighbours_bind_tighter() {
        assert_eq!(
            apply("$a * 2 ==>> $a + $a", "let r = x - y * 2;"),
            "let r = x - (y + y);"
        );
        assert_eq!(
            apply("$a * 2 ==>> $a + $a", "let r = y * 2;"),
            "let r = y + y;"
        );
        assert_eq!(apply("$a * 2 ==>> $a + $a", "f(y * 2, z)"), "f(y + y, z)");
        assert_eq!(
            apply("$a.max($b) ==>> $a + $b", "let r = c * a.max(b);"),
            "let r = c * (a + b);"
        );
        // After `as` comes a type: `(x / 86400) as i64 - L` is not `i64 - L`.
        assert_eq!(
            apply(
                "$a - $b ==>> $a.saturating_sub($b)",
                "let d = (x / 86400) as i64 - L;"
            ),
            "let d = (x / 86400) as i64 - L;"
        );
    }

    #[test]
    fn a_statement_after_a_question_mark_is_whole_and_an_operand_never_starts_with_a_dot() {
        let bump = "$a += 1 ==>> $a = $a.saturating_add(1)";
        assert_eq!(
            apply(bump, "let b = v.get(p).copied()?;\nself.position += 1;"),
            "let b = v.get(p).copied()?;\nself.position = self.position.saturating_add(1);"
        );
        assert_eq!(
            apply(
                "$a.len() - 1 ==>> $a.len().saturating_sub(1)",
                "x?.len() - 1"
            ),
            "x?.len().saturating_sub(1)"
        );
    }

    #[test]
    fn a_parenthesised_operand_placed_in_a_call_keeps_one_pair() {
        // `as` binds tighter than `>>`: here the cast is of `3` alone.
        assert_eq!(
            apply(
                "$a as usize ==>> usize::from($a)",
                "let i = (c[0] & 0xF8) >> 3 as usize;"
            ),
            "let i = (c[0] & 0xF8) >> usize::from(3);"
        );
        assert_eq!(
            apply(
                "$a as usize ==>> usize::from($a)",
                "let i = ((c[0] & 0xF8) >> 3) as usize;"
            ),
            "let i = usize::from((c[0] & 0xF8) >> 3);"
        );
        assert_eq!(
            apply("$a as u64 ==>> u64::from($a)", "f((a, b) as u64)"),
            "f(u64::from((a, b)))"
        );
        assert_eq!(
            apply("$a as u64 ==>> u64::from($a)", "f((a)(b) as u64)"),
            "f(u64::from((a)(b)))"
        );
    }

    #[test]
    fn a_rule_for_expressions_never_applies_inside_types_bounds_or_where_clauses() {
        let add = "$a + $b ==>> $a.saturating_add($b)";
        let rewrite = |source: &str| {
            let rules = super::parse_rules(add).unwrap();
            super::rewrite_file(
                source,
                &rules,
                None,
                &std::collections::BTreeSet::new(),
                None,
                &[],
            )
            .unwrap()
            .text
        };
        let source = "pub fn f<Elem: Eq + Hash + Clone>(a: u8, b: u8, s: &(dyn A + B)) -> u8 where T: X + Y {\n    a + b\n}\n";
        assert_eq!(
            rewrite(source),
            "pub fn f<Elem: Eq + Hash + Clone>(a: u8, b: u8, s: &(dyn A + B)) -> u8 where T: X + Y {\n    a.saturating_add(b)\n}\n"
        );
        // An array length is an expression inside a type, and is rewritten.
        assert_eq!(
            rewrite("pub fn g(x: [u8; N + 1]) {}\n"),
            "pub fn g(x: [u8; N.saturating_add(1)]) {}\n"
        );
    }

    #[test]
    fn a_match_never_starts_inside_a_call_or_an_index_of_the_operand_before() {
        let bump = "$a += $b ==>> $a = $a.saturating_add($b)";
        assert_eq!(
            apply(bump, "*m.entry((a, b)).or_insert(0) += 1;"),
            "*m.entry((a, b)).or_insert(0) += 1;"
        );
        let add = "$a + $b ==>> $a.saturating_add($b)";
        assert_eq!(apply(add, "return a + b;"), "return a.saturating_add(b);");
        assert_eq!(
            apply(add, "let f = |x| x + 1;"),
            "let f = |x| x.saturating_add(1);"
        );
        assert_eq!(apply(add, "v[(i + 1)]"), "v[(i.saturating_add(1))]");
    }

    #[test]
    fn the_same_suggested_edit_from_two_errors_is_written_once() {
        let source = "fn f() {\n    let mut mon = 0;\n    mon += 1;\n}\n";
        let at = source.find("mon =").unwrap().saturating_add(3);
        let fix = super::Fix {
            start: at,
            end: at,
            text: ": i32".into(),
            for_place: 0,
            why: "[E0689] x".into(),
        };
        let rules = super::parse_rules("$a += 1 ==>> $a = $a.saturating_add(1)").unwrap();
        let done = super::rewrite_file(
            source,
            &rules,
            None,
            &std::collections::BTreeSet::new(),
            None,
            &[fix.clone(), fix],
        )
        .unwrap();
        assert_eq!(
            done.text,
            "fn f() {\n    let mut mon: i32 = 0;\n    mon = mon.saturating_add(1);\n}\n"
        );
    }

    #[test]
    fn attributes_templates_and_postfix_receivers_are_judged_as_rust_reads_them() {
        let unwrap = "$a.unwrap() ==>> $a?";
        assert_eq!(
            apply(unwrap, "let n = s.parse().unwrap().len();"),
            "let n = s.parse()?.len();"
        );
        assert_eq!(
            apply(unwrap, "let c = v.first().unwrap()[0];"),
            "let c = v.first()?[0];"
        );
        // `a + b.unwrap()` is still only `b.unwrap()`, and `(a + b).unwrap()` is a group.
        assert_eq!(apply(unwrap, "let n = a + b.unwrap();"), "let n = a + b?;");
        let restrict = "pub fn ==>> pub(crate) fn";
        assert_eq!(
            apply(
                restrict,
                "/// Doc.\n#[must_use]\npub fn f() {}\n#![allow(x)]\npub fn g() {}"
            ),
            "/// Doc.\n#[must_use]\npub(crate) fn f() {}\n#![allow(x)]\npub(crate) fn g() {}"
        );
        let add = "$a + $b ==>> $a.saturating_add($b)";
        assert_eq!(
            apply(add, "let t = quote! { #a + #b };\nlet n = a + b;"),
            "let t = quote! { #a + #b };\nlet n = a.saturating_add(b);"
        );
    }

    #[test]
    fn type_rules_apply_in_types_and_a_use_before_a_documented_item_is_whole() {
        let use_rule =
            "pub use crate::clients::Message; ==>> pub(crate) use crate::clients::Message;";
        assert_eq!(
            apply(
                use_rule,
                "pub use crate::clients::Message;\n/// Doc.\npub struct S;\n"
            ),
            "pub(crate) use crate::clients::Message;\n/// Doc.\npub struct S;\n"
        );
        let ty = "JoinHandle<()> ==>> JoinSet<()>";
        assert_eq!(
            apply(
                ty,
                "fn f(h: JoinHandle<()>) -> JoinHandle<()> { let v: Vec<JoinHandle<()>> = vec![]; h }\n"
            ),
            "fn f(h: JoinSet<()>) -> JoinSet<()> { let v: Vec<JoinSet<()>> = vec![]; h }\n"
        );
        // A path that only continues another is left: `tokio::task::JoinHandle<()>` is the same
        // type, but `x.JoinHandle` is not one.
        assert_eq!(
            apply(
                "Mutex<$t> ==>> parking_lot::Mutex<$t>",
                "use std::sync::Mutex;\nstruct S { m: Mutex<u8> }\n"
            ),
            "use std::sync::Mutex;\nstruct S { m: parking_lot::Mutex<u8> }\n"
        );
    }

    #[test]
    fn expectations_and_places_are_read_strictly() {
        assert!(
            super::parse_expect("places=3 left=..2 files=1.. handed=0..4 tests compiles").is_ok()
        );
        assert!(
            super::parse_expect("place=3")
                .unwrap_err()
                .to_string()
                .contains("no key `place`")
        );
        assert!(super::parse_expect("places=4..2").is_err());
        assert!(super::parse_at("src/a.rs:1,2 ./src/b.rs:7").unwrap()["src/b.rs"].contains(&7));
        assert!(super::parse_at("src/a.rs").is_err());
        assert_eq!(super::parse_range("..3"), Some((0, 3)));
        assert_eq!(super::shown_range((2, usize::MAX)), "2..");
    }

    #[test]
    fn the_projects_own_rustflags_stay_in_the_compile_check() {
        let dir = std::env::temp_dir().join(format!("hydra-rewrite-flags-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("src")).unwrap();
        std::fs::create_dir_all(dir.join(".cargo")).unwrap();
        std::fs::write(dir.join("gate.sh"), "#!/bin/sh\n").unwrap();
        crate_at(&dir, "hydra_rewrite_flags");
        std::fs::write(
            dir.join(".cargo/config.toml"),
            "[build]\nrustflags = [\"--cfg\", \"kit_flag\"]\n",
        )
        .unwrap();
        std::fs::write(
            dir.join("src/lib.rs"),
            "#[cfg(not(kit_flag))]\ncompile_error!(\"the project's flags were dropped\");\npub fn f(x: u8) -> u8 { x + 1 }\n",
        )
        .unwrap();
        let out = run(
            &dir,
            "$a + 1 ==>> $a.saturating_add(1)",
            &opts(true),
            Instant::now(),
        )
        .unwrap();
        assert!(out.contains("rewritten, compiling: 1 places kept"), "{out}");
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn a_crate_failing_a_cargo_lint_does_not_hide_another_crates_errors() {
        let dir = std::env::temp_dir().join(format!("hydra-rewrite-crates-{}", std::process::id()));
        for member in ["a", "b", "c"] {
            std::fs::create_dir_all(dir.join(member).join("src")).unwrap();
        }
        std::fs::write(dir.join("gate.sh"), "#!/bin/sh\n").unwrap();
        std::fs::write(
            dir.join("Cargo.toml"),
            "[workspace]\nmembers = [\"a\", \"b\", \"c\"]\nresolver = \"3\"\n",
        )
        .unwrap();
        let package = |name: &str, extra: &str| {
            format!(
                "[package]\nname = \"hydra_rw_{name}\"\nversion = \"0.0.0\"\nedition = \"2024\"\n{extra}"
            )
        };
        std::fs::write(
            dir.join("a/Cargo.toml"),
            package("a", "\n[dependencies]\nhydra_rw_c = { path = \"../c\" }\n\n[lints.cargo]\nunused_dependencies = \"deny\"\n"),
        )
        .unwrap();
        std::fs::write(dir.join("a/src/lib.rs"), "pub fn a() {}\n").unwrap();
        std::fs::write(dir.join("b/Cargo.toml"), package("b", "")).unwrap();
        std::fs::write(
            dir.join("b/src/lib.rs"),
            "pub fn b() -> i32 {\n    let mut n = 0;\n    n += 1;\n    n\n}\n",
        )
        .unwrap();
        std::fs::write(dir.join("c/Cargo.toml"), package("c", "")).unwrap();
        std::fs::write(
            dir.join("c/src/lib.rs"),
            "pub fn c(mut x: u8) -> u8 {\n    x += 1;\n    x\n}\n",
        )
        .unwrap();
        let out = run(
            &dir,
            "$a += 1 ==>> $a = $a.saturating_add(1)",
            &opts(true),
            Instant::now(),
        )
        .unwrap();
        assert!(out.contains("      at: b/src/lib.rs:3\n"), "{out}");
        assert!(out.contains("rewritten, compiling: 1 places kept"), "{out}");
        assert!(
            std::fs::read_to_string(dir.join("b/src/lib.rs"))
                .unwrap()
                .contains("n += 1")
        );
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn an_interrupted_rewrite_is_refused_until_restored() {
        let dir =
            std::env::temp_dir().join(format!("hydra-rewrite-journal-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("src")).unwrap();
        std::fs::write(dir.join("gate.sh"), "#!/bin/sh\n").unwrap();
        crate_at(&dir, "hydra_rewrite_journal");
        let before = "pub fn f(x: u8) -> u8 { x + 1 }\n";
        std::fs::write(
            dir.join("src/lib.rs"),
            "pub fn f(x: u8) -> u8 { x.saturating_add(1) }\n",
        )
        .unwrap();
        // What an interrupted run leaves: the record of the originals, the rewrite on disk.
        journal_write(&dir, &[("src/lib.rs".to_owned(), before.to_owned())]).unwrap();
        let error = run(
            &dir,
            "$a + 1 ==>> $a.saturating_add(1)",
            &opts(true),
            Instant::now(),
        )
        .unwrap_err();
        assert!(error.to_string().contains("interrupted"), "{error}");
        assert_eq!(
            restore(&dir).unwrap(),
            "restored 1 files to what they were before the interrupted rewrite"
        );
        assert_eq!(
            std::fs::read_to_string(dir.join("src/lib.rs")).unwrap(),
            before
        );
        assert!(restore(&dir).unwrap().starts_with("nothing to restore"));
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn code_that_did_not_compile_before_is_rewritten_and_its_old_errors_named() {
        let dir =
            std::env::temp_dir().join(format!("hydra-rewrite-already-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("src")).unwrap();
        std::fs::write(dir.join("gate.sh"), "#!/bin/sh\n").unwrap();
        crate_at(&dir, "hydra_rewrite_already");
        // `g` was broken before (a bench behind a nightly feature, in the trial): not the rule's doing.
        let before = "pub fn f(x: u8) -> u8 { x + 1 }\npub fn g() -> u8 { missing() }\n";
        std::fs::write(dir.join("src/lib.rs"), before).unwrap();
        let out = run(
            &dir,
            "$a + 1 ==>> $a.saturating_add(1)",
            &opts(true),
            Instant::now(),
        )
        .unwrap();
        assert!(
            out.contains("1 compile errors were there before the rewrite and still are"),
            "{out}"
        );
        assert!(
            out.contains("rewritten, no new compile errors: 1 places kept"),
            "{out}"
        );
        assert!(
            std::fs::read_to_string(dir.join("src/lib.rs"))
                .unwrap()
                .contains("x.saturating_add(1)")
        );
        // A rule that breaks the code anew, where no place explains it (a caller in another
        // file), is still refused, the old error aside.
        std::fs::write(
            dir.join("src/lib.rs"),
            "pub mod a;\npub fn f() -> u8 { 1 }\npub fn g() -> u8 { missing() }\n",
        )
        .unwrap();
        std::fs::write(
            dir.join("src/a.rs"),
            "pub fn h() -> u8 {\n    crate::f()\n}\n",
        )
        .unwrap();
        let only_lib = Options {
            path: Some("src/lib.rs"),
            apply: true,
            ..Options::default()
        };
        let error = run(
            &dir,
            "pub fn f() -> u8 { 1 } ==>> pub fn renamed() -> u8 { 1 }",
            &only_lib,
            Instant::now(),
        )
        .unwrap_err()
        .to_string();
        assert!(error.starts_with("nothing kept, every file is as it was: the rewrite broke the code where no rewritten place explains it"), "{error}");
        assert!(error.contains("src/a.rs:2"), "{error}");
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn a_rewrite_that_breaks_a_file_writes_nothing() {
        let dir = crate::testutil::temp_dir("rewrite-broken");
        std::fs::create_dir_all(dir.join("src")).unwrap();
        std::fs::write(dir.join("gate.sh"), "#!/bin/sh\n").unwrap();
        crate_at(&dir, "hydra_rewrite_broken");
        std::fs::write(dir.join("src/lib.rs"), "fn f(x: u8) -> u8 { x + 1 }\n").unwrap();
        let error = run(&dir, "$a + 1 ==>> $a +", &opts(true), Instant::now()).unwrap_err();
        assert!(error.to_string().starts_with("nothing written"), "{error}");
        assert_eq!(
            std::fs::read_to_string(dir.join("src/lib.rs")).unwrap(),
            "fn f(x: u8) -> u8 { x + 1 }\n"
        );
        let plan = run(
            &dir,
            "$a + 1 ==>> $a.saturating_add(1)",
            &opts(false),
            Instant::now(),
        )
        .unwrap();
        assert!(
            plan.starts_with("1 places in 1 files:\n  src/lib.rs:1: x + 1 → x.saturating_add(1)\n"),
            "{plan}"
        );
        run(
            &dir,
            "$a + 1 ==>> $a.saturating_add(1)",
            &opts(true),
            Instant::now(),
        )
        .unwrap();
        assert_eq!(
            std::fs::read_to_string(dir.join("src/lib.rs")).unwrap(),
            "fn f(x: u8) -> u8 { x.saturating_add(1) }\n"
        );
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn rules_that_cannot_work_are_refused() {
        assert!(parse_rule("no arrow").is_err());
        assert!(parse_rule("$x ==>> y").is_err());
        assert!(parse_rule(" ==>> y").is_err());
    }
}
