//! hydra: the kit's local speed tool.
//!
//! Parallel, cached and zero-trace: it reads a repository and writes nothing into it. Its
//! cache and records live in a state directory outside every repository.
//!
//! ```text
//! hydra fp [repo]                fingerprint of the sources, manifests, lock and SQL
//! hydra map [repo]               the public surface, one line per item
//! hydra count <target> [repo]    changed lines against <target>, as AGENTS.md counts them
//! ```

mod count;
mod error;
mod fingerprint;
mod map;
mod state;
mod walk;

use std::io::Write as _;
use std::path::PathBuf;
use std::process::ExitCode;
use std::time::Instant;

use error::{Error, Result};

fn main() -> ExitCode {
    let started = Instant::now();
    let args: Vec<String> = std::env::args().skip(1).collect();
    match run(&args, started) {
        Ok(line) => {
            let mut out = std::io::stdout().lock();
            if writeln!(out, "{line}").is_err() {
                return ExitCode::from(2);
            }
            ExitCode::SUCCESS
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

fn run(args: &[String], started: Instant) -> Result<String> {
    let mut it = args.iter().map(String::as_str);
    match it.next() {
        Some("fp") => {
            let repo = repo_arg(it.next())?;
            fingerprint::run(&repo, started)
        }
        Some("map") => {
            let repo = repo_arg(it.next())?;
            Ok(map::run(&repo, started))
        }
        Some("count") => {
            let target = it
                .next()
                .ok_or_else(|| Error::usage("count <target> [repo]"))?;
            let repo = repo_arg(it.next())?;
            count::run(target, &repo, started)
        }
        Some("-h" | "--help") | None => Ok(String::from(
            "usage: hydra fp [repo] | hydra map [repo] | hydra count <target> [repo]",
        )),
        Some(other) => Err(Error::usage(&format!("unknown command: {other}"))),
    }
}

fn repo_arg(arg: Option<&str>) -> Result<PathBuf> {
    let path = match arg {
        Some(path) => PathBuf::from(path),
        None => std::env::current_dir()?,
    };
    Ok(path.canonicalize()?)
}
