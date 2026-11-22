//! hydra: the kit's local speed tool.
//!
//! Parallel, cached and zero-trace: it reads a repository and writes nothing into it. Its
//! cache and records live in a state directory outside every repository.
//!
//! ```text
//! hydra fp [repo]                fingerprint of the sources, manifests, lock and SQL
//! hydra map [repo] [--path P] [--grep T] [--budget N]   the public surface, one line per item
//! hydra count <target> [repo]    changed lines against <target>, as AGENTS.md counts them
//! hydra audit [repo]            the gate's design rules (Machine line, owned data), in milliseconds
//! hydra check [repo] [--base <branch>] [--path P] [--lint L] [--budget N]   compile and lint problems,
//!                                placed in their items: changed files, or everything under --path
//! hydra split <target> [repo] [--files]  a merge-request split proposal for the change
//! hydra gate [repo] [--fast]     the gate with a short report; a verdict still true is cached
//!
//! hydra brief [repo] [--base B]   the change in progress: items touched, what they can break, tests to run
//! hydra ctx <name|path:line> [repo]   one item, all a change needs: window, uses, users, tests
//! hydra index [repo]             build or refresh the code index (incremental; usually not needed)
//! hydra find <name> [repo]       where an item is defined: exact line span and signature
//! hydra refs <name> [repo]       every use, by line and column, with the item it sits in
//! hydra outline <file|dir> [repo]   every item of a file with its line span, nested
//! hydra impact <name> [repo]     what uses it, transitively, and the tests that reach it
//! hydra graph [repo]             the crates, their roles, their edges and sizes
//! hydra grep <pattern> [repo]    ripgrep's engine, each hit labelled with its item
//! hydra exact [repo]            resolve every reference with rust-analyzer (seconds; ctx then answers exactly)
//! hydra edit <item> <file|-> [repo]   replace one item by name with new text, parse-checked
//! hydra rewrite '<pat> ==>> <rep>' [repo] [--path P] [--apply]   one rule, every place it matches
//! hydra mcp                      serve every command as an MCP tool over stdio, index kept in memory
//! hydra rename <item> <new> [repo] [--apply] [--all]   a type-exact rename everywhere, planned or applied
//! hydra mutants [repo]          only the mutation step: changed code no test notices, placed
//! hydra test [repo] [--target ITEM]   the tests that reach an item (or the change), failures placed
//! hydra wishes                  what Claude needed and hydra could not give, most asked first
//!
//! Query options: --path <prefix> --kind <kind> --budget <lines> (0: no limit) --depth <n>.
//! A name is `name`, `Owner::name`, or `~text` (contains, any case).
//! ```

mod audit;
mod background;
mod brief;
mod check;
mod count;
mod ctx;
mod edit;
mod error;
mod exact;
mod features;
mod fingerprint;
mod gate;
mod index;
mod macros;
mod map;
mod mapped;
mod mcp;
mod meta;
mod oracle;
mod perf;
mod query;
mod reach;
mod rename;
mod rewrite;
mod roles;
mod search;
mod select;
mod shape;
mod split;
mod state;
mod symbol;
mod test;
#[cfg(test)]
mod testutil;
mod walk;
mod wish;

use std::io::Write as _;
use std::path::PathBuf;
use std::process::ExitCode;
use std::time::Instant;

use error::{Error, Report, Result};

/// Every answer says what it costs to read: `~N tokens` on its last line, added where the
/// command did not count it (about four characters a token).
pub(crate) fn with_tokens(text: &str) -> String {
    let last = text.lines().last().unwrap_or("");
    if last.contains("tokens") || text.is_empty() {
        return text.to_owned();
    }
    format!("{text} ~{} tokens", text.len().div_ceil(4))
}

fn main() -> ExitCode {
    let started = Instant::now();
    let args: Vec<String> = std::env::args().skip(1).collect();
    // As cargo's workspace wrapper (the rewrite's compile check): the project's own rustc
    // call, every flag kept, with lints capped. The question there is "does it compile".
    if std::env::var_os(rewrite::CAP_LINTS).is_some() {
        return rewrite::rustc_capped(&args);
    }
    // The server speaks its own protocol on standard output: nothing else may be printed.
    if args.first().map(String::as_str) == Some("mcp") {
        return mcp::serve();
    }
    match run(&args, started) {
        Ok(report) => {
            let mut out = std::io::stdout().lock();
            if writeln!(out, "{}", with_tokens(&report.text)).is_err() {
                return ExitCode::from(2);
            }
            ExitCode::from(report.code)
        }
        Err(error) => {
            let mut err = std::io::stderr().lock();
            if writeln!(err, "hydra: {error}").is_err() {
                return ExitCode::from(2);
            }
            ExitCode::from(error.code())
        }
    }
}

const USAGE: &str = "usage: hydra fp [repo] | map [repo] [--path P] [--grep T] [--budget N] | audit [repo] | count <target> [repo] | \
check [repo] [--target ITEM] [--path P] [--lint L [--shapes]] [--new] [--budget N] [--base <branch>] | split <target> [repo] [--files] | gate [repo] [--fast] [--no-fix] | \
brief [repo] [--base B] | ctx <name|path:line> [repo] | index [repo] | find <name> [repo] | refs <name> [repo] | outline <file|dir> [repo] | impact <name> [repo] [--depth N] | \
graph [repo] | grep <pattern> [repo] [-i] [--rs] [-F] | exact [repo] | edit <item|file.rs> <file|-> [repo] [--insert after|before|end] | edit <item> --delete [repo] | mcp | rename <item> <new> [repo] [--apply] [--all] | rewrite '<pattern> ==>> <replacement>' [repo] [--path P] [--at 'F:L,L …'] [--expect 'places=N … tests'] [--accept 'E0689 …'|all] [--repeat] [--apply] | rewrite --suggested <lint> [repo] [--path P] [--expect …] [--apply] | rewrite --restore [repo] | mutants [repo] | path <from> <to> [repo] | allocs <item> [repo] [--depth N] | bench [repo] [--bench B] [--filter F] [--save NAME] [--against NAME] | test [repo] [--target ITEM] [--base B] | features [repo] [--test] | oracle [repo] [--sample N] [--target ITEM] | reach [repo] | wish <what you wanted> [--instead <what you did>] | wishes  (query options: --path P --kind K --budget N)";

/// `hydra <command> --help`: that command's usage, from the one list of them.
fn help(command: &str) -> Result<Report> {
    let found: Vec<&str> = USAGE
        .trim_start_matches("usage: hydra ")
        .split(" | ")
        .map(str::trim)
        .filter(|usage| usage.split_whitespace().next() == Some(command))
        .collect();
    if found.is_empty() {
        return Err(Error::usage(&format!("unknown command: {command}")));
    }
    Ok(Report::ok(format!(
        "usage: hydra {}",
        found.join("\n       hydra ")
    )))
}

/// The commands `engine` answers from the code index.
const ENGINE: [&str; 10] = [
    "ctx", "find", "refs", "outline", "impact", "graph", "index", "grep", "path", "allocs",
];
/// The commands `act` runs: tools, the gate, edits.
const ACT: [&str; 14] = [
    "check", "split", "gate", "mutants", "brief", "edit", "rename", "rewrite", "exact", "test",
    "bench", "features", "oracle", "reach",
];

fn run(args: &[String], started: Instant) -> Result<Report> {
    let mut it = args.iter().map(String::as_str);
    if let Some(command) = args.first()
        && args
            .iter()
            .skip(1)
            .any(|arg| arg == "--help" || arg == "-h")
    {
        return help(command);
    }
    match it.next() {
        Some("fp") => {
            let repo = repo_arg(it.next())?;
            fingerprint::run(&repo, started).map(Report::ok)
        }
        Some("map") => {
            let (repo, options) = map_options(it)?;
            Ok(Report::ok(map::run(&repo, &options, started)))
        }
        Some("count") => {
            let target = it
                .next()
                .ok_or_else(|| Error::usage("count <target> [repo]"))?;
            let repo = repo_arg(it.next())?;
            count::run(target, &repo, started).map(Report::ok)
        }
        Some("wishes") => wish::report().map(Report::ok),
        Some("wish") => {
            let parsed = Parsed::read(it, &["--instead"], &[])?;
            let wanted = parsed.positional.join(" ");
            wish::wish(&wanted, parsed.value("--instead")).map(Report::ok)
        }
        Some("audit") => {
            let repo = repo_arg(it.next())?;
            Ok(audit::run(&repo, started))
        }
        Some(command) if ENGINE.contains(&command) => engine(command, it, started),
        Some(command) if ACT.contains(&command) => act(command, it, started),
        Some("-h" | "--help") | None => Ok(Report::ok(String::from(USAGE))),
        Some(other) => Err(Error::usage(&format!("unknown command: {other}"))),
    }
}

/// The code-index commands: `find`, `refs`, `outline`, `impact`, `graph`, `index`, `grep`.
fn engine<'a>(
    command: &str,
    mut it: impl Iterator<Item = &'a str>,
    started: Instant,
) -> Result<Report> {
    match command {
        "ctx" | "find" | "refs" | "outline" | "impact" => {
            let parsed = Parsed::read(
                it,
                &["--path", "--kind", "--budget", "--depth"],
                &["--body"],
            )?;
            let query = parsed
                .positional
                .first()
                .ok_or_else(|| Error::usage(&format!("{command} <name> [repo]")))?;
            let repo = repo_arg(parsed.positional.get(1).copied())?;
            let options = parsed.query_options()?;
            match command {
                "ctx" if parsed.flag("--body") => {
                    ctx::run_with_body(&repo, query, &options, started)
                }
                "ctx" => ctx::run(&repo, query, &options, started),
                "find" => query::find(&repo, query, &options, started),
                "refs" => query::refs(&repo, query, &options, started),
                "outline" => query::outline(&repo, query, &options, started),
                _ => query::impact(&repo, query, &options, started),
            }
            .map(Report::ok)
        }
        "path" => {
            let parsed = Parsed::read(it, &[], &[])?;
            let (Some(from), Some(to)) = (parsed.positional.first(), parsed.positional.get(1))
            else {
                return Err(Error::usage("path <from> <to> [repo]"));
            };
            let repo = repo_arg(parsed.positional.get(2).copied())?;
            perf::path(&repo, from, to, started).map(Report::ok)
        }
        "allocs" => {
            let parsed = Parsed::read(it, &["--depth"], &[])?;
            let target = parsed
                .positional
                .first()
                .ok_or_else(|| Error::usage("allocs <item> [repo] [--depth N]"))?;
            let repo = repo_arg(parsed.positional.get(1).copied())?;
            let depth = parsed.number("--depth", 2)?;
            perf::allocs(&repo, target, depth, started).map(Report::ok)
        }
        "graph" => {
            let parsed = Parsed::read(it, &["--path", "--budget"], &[])?;
            let repo = repo_arg(parsed.positional.first().copied())?;
            query::graph(&repo, &parsed.query_options()?, started).map(Report::ok)
        }
        "index" => {
            let repo = repo_arg(it.next())?;
            let index = query::open(&repo)?;
            let items: usize = index.files.iter().map(|f| f.items.len()).sum();
            let refs = index.ref_count();
            let bad = index.files.iter().filter(|f| !f.parsed).count();
            Ok(Report::ok(format!(
                "index {} files ({} parsed now, {bad} do not parse, listed by {}), {items} items, {refs} references {}{}",
                index.files.len(),
                index.parsed_now,
                index.listing,
                fingerprint::elapsed(started),
                index.note
            )))
        }
        _ => {
            let parsed = Parsed::read(it, &["--path", "--budget"], &["-i", "--rs", "-F"])?;
            let pattern = parsed.positional.first().ok_or_else(|| {
                Error::usage("grep <pattern> [repo] [--path P] [-i] [--rs] [--budget N]")
            })?;
            let repo = repo_arg(parsed.positional.get(1).copied())?;
            let options = search::Options {
                path: parsed.value("--path").map(str::to_owned),
                ignore_case: parsed.flag("-i"),
                rust_only: parsed.flag("--rs"),
                budget: parsed.number("--budget", query::Options::DEFAULT_BUDGET)?,
                literal: parsed.flag("-F"),
            };
            search::grep(&repo, pattern, &options, started).map(Report::ok)
        }
    }
}

/// The commands that run tools or write: the gate, the lint passes, edits and renames.
/// `features` and `bench`: the builds beyond the one `check` and `test` make.
fn builds<'a>(
    command: &str,
    it: impl Iterator<Item = &'a str>,
    started: Instant,
) -> Result<Report> {
    if command == "features" {
        let parsed = Parsed::read(it, &[], &["--test"])?;
        let repo = repo_arg(parsed.positional.first().copied())?;
        return features::run(&repo, parsed.flag("--test"), started).map(Report::ok);
    }
    let parsed = Parsed::read(it, &["--bench", "--filter", "--save", "--against"], &[])?;
    let repo = repo_arg(parsed.positional.first().copied())?;
    let how = perf::BenchOptions {
        bench: parsed.value("--bench"),
        filter: parsed.value("--filter"),
        save: parsed.value("--save"),
        against: parsed.value("--against"),
    };
    perf::bench(&repo, &how, started).map(Report::ok)
}

fn act<'a>(
    command: &str,
    mut it: impl Iterator<Item = &'a str>,
    started: Instant,
) -> Result<Report> {
    match command {
        "features" | "bench" => builds(command, it, started),
        "check" => {
            let parsed = Parsed::read(
                it,
                &["--base", "--path", "--lint", "--budget", "--target"],
                &["--shapes", "--new"],
            )?;
            let repo = repo_arg(parsed.positional.first().copied())?;
            let focus = check::Focus {
                target: parsed.value("--target").map(str::to_owned),
                path: parsed.value("--path").map(str::to_owned),
                lint: parsed.value("--lint").map(str::to_owned),
                budget: parsed
                    .value("--budget")
                    .map(str::parse)
                    .transpose()
                    .map_err(|_| Error::usage("--budget takes a number"))?,
                shapes: parsed.flag("--shapes"),
                new: parsed.flag("--new"),
            };
            check::run(&repo, parsed.value("--base"), &focus, started)
        }
        "split" => {
            let (positional, _, flags) =
                options(it, "split <target> [repo] [--files]", &["--files"], None)?;
            let target = positional
                .first()
                .ok_or_else(|| Error::usage("split <target> [repo] [--files]"))?;
            let repo = repo_arg(positional.get(1).copied())?;
            split::run(target, &repo, flags.contains(&"--files"), started).map(Report::ok)
        }
        "gate" => {
            let (positional, _, flags) = options(
                it,
                "gate [repo] [--fast] [--no-fix]",
                &["--fast", "--no-fix"],
                None,
            )?;
            let repo = repo_arg(positional.first().copied())?;
            let mode = if flags.contains(&"--fast") {
                gate::Mode::Fast
            } else {
                gate::Mode::Full
            };
            gate::run_fixing(&repo, mode, !flags.contains(&"--no-fix"), started)
        }
        "mutants" => {
            let repo = repo_arg(it.next())?;
            gate::run(&repo, gate::Mode::Mutants, started)
        }
        "brief" => {
            let parsed = Parsed::read(it, &["--base"], &[])?;
            let repo = repo_arg(parsed.positional.first().copied())?;
            brief::run(&repo, parsed.value("--base"), started).map(Report::ok)
        }
        "edit" => edit_command(it, started),
        "rename" => {
            let parsed = Parsed::read(it, &[], &["--apply", "--all"])?;
            let (Some(target), Some(new)) = (parsed.positional.first(), parsed.positional.get(1))
            else {
                return Err(Error::usage(
                    "rename <item> <new-name> [repo] [--apply] [--all]",
                ));
            };
            let repo = repo_arg(parsed.positional.get(2).copied())?;
            let how = rename::How {
                apply: parsed.flag("--apply"),
                all: parsed.flag("--all"),
            };
            rename::run(&repo, target, new, how, started).map(Report::ok)
        }
        "exact" => {
            let repo = repo_arg(it.next())?;
            exact::build(&repo, started).map(Report::ok)
        }
        "reach" => {
            let repo = repo_arg(it.next())?;
            reach::build(&repo, started).map(Report::ok)
        }
        "oracle" => {
            let parsed = Parsed::read(it, &["--sample", "--target"], &[])?;
            let repo = repo_arg(parsed.positional.first().copied())?;
            let sample = parsed.number("--sample", oracle::DEFAULT_SAMPLE)?;
            oracle::run(&repo, sample, parsed.value("--target"), started).map(Report::ok)
        }
        "rewrite" => rewrite_command(it, started),
        "test" => {
            let parsed = Parsed::read(it, &["--target", "--base"], &[])?;
            let repo = repo_arg(parsed.positional.first().copied())?;
            test::run(
                &repo,
                parsed.value("--target"),
                parsed.value("--base"),
                started,
            )
            .map(Report::ok)
        }
        other => Err(Error::usage(&format!("unknown command: {other}"))),
    }
}

/// `edit <item|file.rs> <file|-> [repo] [--insert after|before|end]`, or `edit <item> --delete`.
fn edit_command<'a>(it: impl Iterator<Item = &'a str>, started: Instant) -> Result<Report> {
    let parsed = Parsed::read(it, &["--insert"], &["--delete"])?;
    if parsed.flag("--delete") {
        let target = parsed
            .positional
            .first()
            .ok_or_else(|| Error::usage("edit <item> --delete [repo]"))?;
        let repo = repo_arg(parsed.positional.get(1).copied())?;
        return edit::delete(&repo, target, started).map(Report::ok);
    }
    let (Some(target), Some(from)) = (parsed.positional.first(), parsed.positional.get(1)) else {
        return Err(Error::usage(
            "edit <item|file.rs> <file with the new text, or -> [repo] [--insert after|before|end]",
        ));
    };
    let repo = repo_arg(parsed.positional.get(2).copied())?;
    match parsed.value("--insert") {
        Some(at) => edit::insert_from(&repo, target, edit::Insert::parse(at)?, from, started)
            .map(Report::ok),
        None => edit::run_from(&repo, target, from, started).map(Report::ok),
    }
}

/// `rewrite '<pattern> ==>> <replacement>' [repo] [--path P] [--at …] [--expect …] [--apply]`,
/// or `rewrite --restore [repo]`.
fn rewrite_command<'a>(it: impl Iterator<Item = &'a str>, started: Instant) -> Result<Report> {
    let parsed = Parsed::read(
        it,
        &["--path", "--at", "--expect", "--accept", "--suggested"],
        &["--apply", "--restore", "--repeat"],
    )?;
    if parsed.flag("--restore") {
        let repo = repo_arg(parsed.positional.first().copied())?;
        return rewrite::restore(&repo).map(Report::ok);
    }
    if let Some(lint) = parsed.value("--suggested") {
        let repo = repo_arg(parsed.positional.first().copied())?;
        let options = rewrite::Options {
            path: parsed.value("--path"),
            at: parsed.value("--at"),
            expect: parsed.value("--expect"),
            accept: parsed.value("--accept"),
            repeat: parsed.flag("--repeat"),
            apply: parsed.flag("--apply"),
        };
        return rewrite::run_suggested(&repo, lint, &options, started).map(Report::ok);
    }
    let rule = parsed.positional.first().ok_or_else(|| {
        Error::usage("rewrite '<pattern> ==>> <replacement>' [repo] [--path P] [--at 'F:L,L …'] [--expect 'places=N … tests'] [--accept 'E0689 …'|all] [--repeat] [--apply] | rewrite --restore [repo]")
    })?;
    let repo = repo_arg(parsed.positional.get(1).copied())?;
    let options = rewrite::Options {
        path: parsed.value("--path"),
        at: parsed.value("--at"),
        expect: parsed.value("--expect"),
        accept: parsed.value("--accept"),
        repeat: parsed.flag("--repeat"),
        apply: parsed.flag("--apply"),
    };
    rewrite::run(&repo, rule, &options, started).map(Report::ok)
}

/// `map [repo] [--path <prefix>] [--grep <text>] [--budget <lines>]`.
fn map_options<'a>(mut args: impl Iterator<Item = &'a str>) -> Result<(PathBuf, map::Options)> {
    const USAGE: &str = "map [repo] [--path <prefix>] [--grep <text>] [--budget <lines>]";
    let mut repo: Option<&str> = None;
    let mut options = map::Options {
        path: None,
        grep: None,
        budget: map::Options::DEFAULT_BUDGET,
    };
    while let Some(arg) = args.next() {
        match arg {
            "--path" => {
                options.path = Some(args.next().ok_or_else(|| Error::usage(USAGE))?.to_owned());
            }
            "--grep" => {
                options.grep = Some(args.next().ok_or_else(|| Error::usage(USAGE))?.to_owned());
            }
            "--budget" => {
                let value = args.next().ok_or_else(|| Error::usage(USAGE))?;
                options.budget = value.parse().map_err(|_| Error::usage(USAGE))?;
            }
            flag if flag.starts_with('-') => return Err(Error::usage(USAGE)),
            positional => {
                if repo.replace(positional).is_some() {
                    return Err(Error::usage(USAGE));
                }
            }
        }
    }
    Ok((repo_arg(repo)?, options))
}

/// Splits arguments into positional ones, the value of one option, and the boolean flags
/// that were given. Anything else starting with `-` is a usage error.
fn options<'a>(
    args: impl Iterator<Item = &'a str>,
    usage: &str,
    flags: &[&'static str],
    valued: Option<&str>,
) -> Result<(Vec<&'a str>, Option<&'a str>, Vec<&'static str>)> {
    let mut positional = Vec::new();
    let mut value = None;
    let mut given = Vec::new();
    let mut args = args;
    while let Some(arg) = args.next() {
        if let Some(flag) = flags.iter().find(|flag| **flag == arg) {
            given.push(*flag);
        } else if valued == Some(arg) {
            value = Some(args.next().ok_or_else(|| Error::usage(usage))?);
        } else if arg.starts_with('-') {
            return Err(Error::usage(usage));
        } else {
            positional.push(arg);
        }
    }
    Ok((positional, value, given))
}

/// Positional arguments, valued options and flags, read in one pass.
struct Parsed<'a> {
    positional: Vec<&'a str>,
    values: Vec<(&'static str, &'a str)>,
    flags: Vec<&'static str>,
}

impl<'a> Parsed<'a> {
    fn read(
        mut args: impl Iterator<Item = &'a str>,
        valued: &[&'static str],
        flags: &[&'static str],
    ) -> Result<Self> {
        let mut parsed = Self {
            positional: Vec::new(),
            values: Vec::new(),
            flags: Vec::new(),
        };
        while let Some(arg) = args.next() {
            if let Some(name) = valued.iter().find(|name| **name == arg) {
                let value = args
                    .next()
                    .ok_or_else(|| Error::usage(&format!("{arg} needs a value")))?;
                parsed.values.push((name, value));
            } else if let Some(flag) = flags.iter().find(|flag| **flag == arg) {
                parsed.flags.push(flag);
            } else if arg.starts_with('-') && arg != "-" {
                return Err(Error::usage(&format!("unknown option: {arg}")));
            } else {
                parsed.positional.push(arg);
            }
        }
        Ok(parsed)
    }

    fn value(&self, name: &str) -> Option<&'a str> {
        self.values
            .iter()
            .rev()
            .find(|(given, _)| *given == name)
            .map(|(_, value)| *value)
    }

    fn flag(&self, name: &str) -> bool {
        self.flags.contains(&name)
    }

    fn number(&self, name: &str, default: usize) -> Result<usize> {
        self.value(name).map_or(Ok(default), |value| {
            value
                .parse()
                .map_err(|_| Error::usage(&format!("{name} takes a number, not {value}")))
        })
    }

    fn query_options(&self) -> Result<query::Options> {
        let kind = self
            .value("--kind")
            .map(|text| {
                index::Kind::parse(text).ok_or_else(|| {
                    Error::usage(&format!(
                        "unknown kind {text}: fn method struct enum variant union trait impl mod const static type macro"
                    ))
                })
            })
            .transpose()?;
        Ok(query::Options {
            path: self.value("--path").map(str::to_owned),
            kind,
            budget: self.number("--budget", query::Options::DEFAULT_BUDGET)?,
            depth: self.number("--depth", query::Options::DEFAULT_DEPTH)?,
        })
    }
}

fn repo_arg(arg: Option<&str>) -> Result<PathBuf> {
    let path = match arg {
        Some(path) => PathBuf::from(path),
        None => std::env::current_dir()?,
    };
    if !path.is_dir() {
        return Err(Error::usage(&format!(
            "repo: no directory at {} (the repository comes after the item: hydra <command> <item> [repo])",
            path.display()
        )));
    }
    Ok(path.canonicalize()?)
}

#[cfg(test)]
mod tests {
    use super::{USAGE, run};
    use std::time::Instant;

    #[test]
    fn every_answer_ends_with_its_token_cost_once() {
        assert_eq!(
            super::with_tokens("map 2 files 18ms"),
            "map 2 files 18ms ~4 tokens"
        );
        let counted = "ctx x · 3 files 2ms ~40 tokens";
        assert_eq!(super::with_tokens(counted), counted);
        assert_eq!(super::with_tokens(""), "");
    }

    /// Every command the usage names reaches a handler: a bad option is that handler's error,
    /// never "unknown command".
    #[test]
    fn every_listed_command_is_routed() {
        let commands: Vec<&str> = USAGE
            .trim_start_matches("usage: hydra ")
            .split(" | ")
            .filter_map(|usage| usage.split_whitespace().next())
            .filter(|command| *command != "mcp")
            .collect();
        assert!(commands.len() >= 20, "{commands:?}");
        for command in commands {
            let args = vec![command.to_owned(), String::from("--no-such-option")];
            if let Err(error) = run(&args, Instant::now()) {
                assert!(
                    !error.to_string().starts_with("unknown command"),
                    "{command}: {error}"
                );
            }
        }
    }
}
