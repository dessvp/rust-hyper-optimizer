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
//! hydra check [repo] [--base <branch>]   the gate's lint passes, only problems in changed files
//! hydra split <target> [repo] [--files]  a merge-request split proposal for the change
//! hydra gate [repo] [--fast]     the gate with a short report; a verdict still true is cached
//! ```

mod audit;
mod check;
mod count;
mod error;
mod fingerprint;
mod gate;
mod map;
mod split;
mod state;
#[cfg(test)]
mod testutil;
mod walk;

use std::io::Write as _;
use std::path::PathBuf;
use std::process::ExitCode;
use std::time::Instant;

use error::{Error, Report, Result};

fn main() -> ExitCode {
    let started = Instant::now();
    let args: Vec<String> = std::env::args().skip(1).collect();
    match run(&args, started) {
        Ok(report) => {
            let mut out = std::io::stdout().lock();
            if writeln!(out, "{}", report.text).is_err() {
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
check [repo] [--base <branch>] | split <target> [repo] [--files] | gate [repo] [--fast]";

fn run(args: &[String], started: Instant) -> Result<Report> {
    let mut it = args.iter().map(String::as_str);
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
        Some("audit") => {
            let repo = repo_arg(it.next())?;
            Ok(audit::run(&repo, started))
        }
        Some("check") => {
            let (positional, base, _) =
                options(it, "check [repo] [--base <branch>]", &[], Some("--base"))?;
            let repo = repo_arg(positional.first().copied())?;
            check::run(&repo, base, started)
        }
        Some("split") => {
            let (positional, _, flags) =
                options(it, "split <target> [repo] [--files]", &["--files"], None)?;
            let target = positional
                .first()
                .ok_or_else(|| Error::usage("split <target> [repo] [--files]"))?;
            let repo = repo_arg(positional.get(1).copied())?;
            split::run(target, &repo, flags.contains(&"--files"), started).map(Report::ok)
        }
        Some("gate") => {
            let (positional, _, flags) = options(it, "gate [repo] [--fast]", &["--fast"], None)?;
            let repo = repo_arg(positional.first().copied())?;
            gate::run(&repo, flags.contains(&"--fast"), started)
        }
        Some("-h" | "--help") | None => Ok(Report::ok(String::from(USAGE))),
        Some(other) => Err(Error::usage(&format!("unknown command: {other}"))),
    }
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

fn repo_arg(arg: Option<&str>) -> Result<PathBuf> {
    let path = match arg {
        Some(path) => PathBuf::from(path),
        None => std::env::current_dir()?,
    };
    Ok(path.canonicalize()?)
}
