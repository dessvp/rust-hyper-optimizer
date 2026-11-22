//! `hydra reach`: which tests run each function, measured.
//!
//! No reading of the code says for certain which tests reach a function: through a generic, a
//! trait object, a trait's default method, a fixture or a macro, the call that runs it is
//! decided by types the reader would have to solve. Running the tests says it exactly. So the
//! test binaries are built with coverage instrumentation (`-C instrument-coverage`, in hydra's
//! own target directory), each test runs alone with its own profile, and each profile's
//! executed functions are placed in the source by the binary's coverage map: by file and line,
//! never by name, so a monomorphised generic, a macro's expansion and a closure land on the
//! code they came from.
//!
//! The result, stored with the tree's fingerprint, answers "which tests run the code between
//! these lines" for every function in the workspace; "none" from it is a measurement, not a
//! guess. It is built with every feature on (or the default features when those do not
//! build), and says which.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use crate::error::{Error, Result};

const REACH_FILE: &str = "reach.map";
const MAGIC: &str = "HYDRA-REACH 1";
/// A test that runs longer than this is stopped: its profile so far still counts.
const TEST_SECONDS: u64 = 120;

/// One test: the cargo arguments that select its target, and its libtest name.
pub(crate) struct Test {
    /// `-p name --lib`, `-p name --test api`, `-p name --bin tool`.
    pub(crate) target: String,
    pub(crate) name: String,
    /// Whether its run left a profile. One that did not (stopped at the limit, killed) ran
    /// code no map says: an answer runs it with the measured ones, never counts it out.
    pub(crate) measured: bool,
}

/// The measured map: every test, and per file each executed function's first line with the
/// tests that ran it.
pub(crate) struct Reach {
    pub(crate) digest: String,
    /// `all` or `default`: the features the tests were built with.
    pub(crate) features: String,
    pub(crate) tests: Vec<Test>,
    hits: HashMap<String, Vec<(u32, Vec<u32>)>>,
}

impl Reach {
    /// The tests that ran code of `path` between `start` and `end`: `None` when no instrumented
    /// function begins there (code a proc macro rewrote, cfg-inactive code, a generic never
    /// instantiated), so it was not measured; an empty set when it was, and no test ran it.
    pub(crate) fn measured(&self, path: &str, start: u32, end: u32) -> Option<BTreeSet<u32>> {
        let mut placed = false;
        let mut tests = BTreeSet::new();
        for (line, ran) in self.hits.get(path).into_iter().flatten() {
            if start <= *line && *line <= end {
                placed = true;
                tests.extend(ran.iter().copied());
            }
        }
        placed.then_some(tests)
    }

    pub(crate) fn test(&self, id: u32) -> Option<&Test> {
        self.tests.get(usize::try_from(id).ok()?)
    }
}

/// The stored map of `repo`, and whether it was measured on the tree as it is now. A missing or
/// stale map starts a measurement in the background, which later answers use.
pub(crate) fn load(repo: &Path) -> Option<(Reach, bool)> {
    let dir = crate::state::dir_for(repo).ok()?;
    let stored = std::fs::read_to_string(dir.join(REACH_FILE))
        .ok()
        .and_then(|text| read(&text));
    let fresh = stored
        .as_ref()
        .is_some_and(|reach| reach.digest == crate::fingerprint::compute(repo, &dir).digest);
    if !fresh {
        crate::background::REACH.start(repo);
    }
    stored.map(|reach| (reach, fresh))
}

/// Where the measurement of `repo` stands, for an answer that could not use it.
pub(crate) fn condition(repo: &Path) -> String {
    let job = crate::background::REACH;
    if job.running(repo) {
        "the tests are being measured in the background (hydra reach)".to_owned()
    } else if let Some(reason) = job.failure(repo) {
        format!("the tests could not be measured on this code: {reason}")
    } else {
        "the tests are measured on the next question (hydra reach)".to_owned()
    }
}

/// Builds the map as the background job: claimed while it runs, a failure kept.
pub(crate) fn build(repo: &Path, started: Instant) -> Result<String> {
    crate::background::REACH.run(repo, || build_now(repo, started))
}

/// Builds the map: instrumented test binaries, each test alone, each profile placed.
fn build_now(repo: &Path, started: Instant) -> Result<String> {
    let dir = crate::state::dir_for(repo)?;
    let (tools, toolchain) = llvm_tools(repo)?;
    let target_dir = dir.join("reach-target");
    let digest = crate::fingerprint::compute(repo, &dir).digest;
    let (binaries, features) = instrumented_binaries(repo, &target_dir, toolchain)?;
    let built = Instant::now();
    let profiles = dir.join("reach-profiles");
    drop(std::fs::remove_dir_all(&profiles));
    std::fs::create_dir_all(&profiles)?;
    let libraries = crate::rewrite::library_path(
        repo,
        &binaries
            .iter()
            .map(|b| (b.executable.clone(), b.package.clone()))
            .collect::<Vec<_>>(),
    );
    // Every test of every binary, then all of them at once, each alone in its process.
    let mut tests: Vec<(usize, String)> = Vec::new();
    for (at, binary) in binaries.iter().enumerate() {
        tests.extend(list(binary, &libraries)?.into_iter().map(|name| (at, name)));
    }
    let runs: Vec<Option<BTreeSet<String>>> = {
        use rayon::prelude::*;
        tests
            .par_iter()
            .enumerate()
            .map(|(id, (binary_at, name))| {
                let binary = binaries.get(*binary_at)?;
                run_one(binary, *binary_at, name, id, &profiles, &libraries, &tools).ok()
            })
            .collect()
    };
    let ran = Instant::now();
    // Each binary's functions placed by its coverage map, from one of its profiles.
    let mut places: HashMap<String, (String, u32)> = HashMap::new();
    // A binary whose coverage map cannot be read (llvm-cov says nothing for it) places none of
    // its own functions; the others still place theirs, and the summary counts it.
    let mut unplaced = 0usize;
    for (at, binary) in binaries.iter().enumerate() {
        let sample = profiles.join(format!("b{at}.profdata"));
        if sample.exists() {
            match functions_of(repo, binary, &sample, &tools) {
                Ok(found) => places.extend(found),
                Err(_) => unplaced = unplaced.saturating_add(1),
            }
        }
    }
    let mut hits: HashMap<String, BTreeMap<u32, Vec<u32>>> = HashMap::new();
    // Every placed function is listed, run or not: a file with none run is still measured.
    for (path, line) in places.values() {
        hits.entry(path.clone())
            .or_default()
            .entry(*line)
            .or_default();
    }
    for (id, covered) in runs.iter().enumerate() {
        let Some(covered) = covered else { continue };
        let Ok(id) = u32::try_from(id) else { continue };
        for function in covered {
            if let Some((path, line)) = places.get(function) {
                hits.entry(path.clone())
                    .or_default()
                    .entry(*line)
                    .or_default()
                    .push(id);
            }
        }
    }
    drop(std::fs::remove_dir_all(&profiles));
    let reach = Reach {
        digest,
        features,
        tests: tests
            .iter()
            .enumerate()
            .map(|(id, (binary_at, name))| Test {
                measured: runs.get(id).is_some_and(Option::is_some),
                target: binaries
                    .get(*binary_at)
                    .map_or_else(String::new, |b| b.target.clone()),
                name: name.clone(),
            })
            .collect(),
        hits: hits
            .into_iter()
            .map(|(path, lines)| {
                let mut lines: Vec<(u32, Vec<u32>)> = lines.into_iter().collect();
                for (_, ids) in &mut lines {
                    ids.sort_unstable();
                    ids.dedup();
                }
                (path, lines)
            })
            .collect(),
    };
    std::fs::write(dir.join(REACH_FILE), write(&reach))?;
    let measured = runs.iter().filter(|run| run.is_some()).count();
    Ok(format!(
        "reach {} tests in {} binaries ({} measured, {unplaced} binaries whose coverage map could not be read), {} functions placed in {} files, features {} · build {} · runs {} · placing {}",
        reach.tests.len(),
        binaries.len(),
        measured,
        places.len(),
        reach.hits.len(),
        reach.features,
        seconds(built.duration_since(started)),
        seconds(ran.duration_since(built)),
        seconds(ran.elapsed()),
    ))
}

fn seconds(duration: Duration) -> String {
    format!("{:.1}s", duration.as_secs_f64())
}

/// `llvm-profdata` and `llvm-cov` of the repository's toolchain.
struct Tools {
    profdata: PathBuf,
    cov: PathBuf,
}

/// The coverage tools, and the toolchain to build with so they read its profiles: the
/// project's own when it carries them, else the one hydra is pinned to, which does (the
/// tools must be of the compiler that wrote the profiles).
fn llvm_tools(repo: &Path) -> Result<(Tools, Option<&'static str>)> {
    let own = crate::exact::own_toolchain();
    for toolchain in [None, Some(own)] {
        let mut rustc = Command::new("rustc");
        rustc.current_dir(repo).args(["--print", "target-libdir"]);
        if let Some(toolchain) = toolchain {
            rustc.env("RUSTUP_TOOLCHAIN", toolchain);
        }
        let output = rustc.output()?;
        let libdir = PathBuf::from(String::from_utf8_lossy(&output.stdout).trim());
        let bin = libdir
            .parent()
            .map(|target| target.join("bin"))
            .unwrap_or_default();
        let tools = Tools {
            profdata: bin.join("llvm-profdata"),
            cov: bin.join("llvm-cov"),
        };
        if tools.profdata.exists() && tools.cov.exists() {
            return Ok((tools, toolchain));
        }
    }
    Err(Error::external(&format!(
        "reach: neither the project's toolchain nor hydra's ({own}) has llvm-tools: `rustup component add llvm-tools --toolchain {own}` installs them"
    )))
}

/// A test binary cargo built: where it is, its package's directory, and its cargo target.
struct Binary {
    executable: String,
    package: PathBuf,
    target: String,
}

/// Builds every test binary with coverage instrumentation, every feature on, else the default
/// ones.
fn instrumented_binaries(
    repo: &Path,
    target_dir: &Path,
    toolchain: Option<&str>,
) -> Result<(Vec<Binary>, String)> {
    let meta = crate::meta::of(repo);
    let root = repo.canonicalize()?;
    for (features, args) in [("all", &["--all-features"][..]), ("default", &[][..])] {
        let mut cargo = crate::rewrite::lints_capped(repo)?;
        cargo
            .env("CARGO_TARGET_DIR", target_dir)
            .env("RUSTFLAGS", "-C instrument-coverage")
            .args([
                "test",
                "--workspace",
                "--no-run",
                "--message-format=json",
                "-q",
            ])
            .args(args);
        if let Some(toolchain) = toolchain {
            cargo.env("RUSTUP_TOOLCHAIN", toolchain);
        }
        let output = cargo.output()?;
        // A `[lints.cargo]` lint fails cargo after every binary is built: they are there.
        if !output.status.success()
            && !crate::rewrite::finalize_only(&String::from_utf8_lossy(&output.stderr))
        {
            continue;
        }
        let stdout = String::from_utf8_lossy(&output.stdout);
        let binaries = stdout
            .lines()
            .filter_map(|line| {
                let value: serde_json::Value = serde_json::from_str(line).ok()?;
                if value.get("reason")?.as_str()? != "compiler-artifact"
                    || value.pointer("/profile/test")?.as_bool() != Some(true)
                {
                    return None;
                }
                let executable = value.get("executable")?.as_str()?.to_owned();
                let manifest = Path::new(value.get("manifest_path")?.as_str()?);
                let package = manifest.parent()?.to_path_buf();
                let name = value.pointer("/target/name")?.as_str()?;
                let kind = value.pointer("/target/kind/0")?.as_str()?;
                // The package by its directory, as cargo metadata names it (a package id leaves
                // the name out when the directory carries it: `path+file:///…/serde-xml-rs#0.8.2`).
                let relative = package.strip_prefix(&root).ok()?.to_str()?.to_owned();
                let package_name = meta
                    .as_ref()?
                    .packages
                    .iter()
                    .find(|known| known.dir == relative)?
                    .name
                    .clone();
                let selector = match kind {
                    "lib" | "rlib" | "proc-macro" | "cdylib" | "dylib" | "staticlib" => {
                        "--lib".to_owned()
                    }
                    "bin" => format!("--bin {name}"),
                    "test" => format!("--test {name}"),
                    "bench" => format!("--bench {name}"),
                    "example" => format!("--example {name}"),
                    _ => return None,
                };
                Some(Binary {
                    executable,
                    package,
                    target: format!("-p {package_name} {selector}"),
                })
            })
            .collect();
        return Ok((binaries, features.to_owned()));
    }
    Err(Error::external(
        "reach: the tests do not build with coverage instrumentation, with every feature or the default ones",
    ))
}

/// A binary's tests, less the ignored ones.
fn list(binary: &Binary, libraries: &std::ffi::OsString) -> Result<Vec<String>> {
    let names = |ignored: bool| -> Result<Vec<String>> {
        let mut command = Command::new(&binary.executable);
        command
            .args(["--list", "--format", "terse"])
            .current_dir(&binary.package)
            .env("CARGO_MANIFEST_DIR", &binary.package)
            .env("DYLD_FALLBACK_LIBRARY_PATH", libraries)
            .env("LD_LIBRARY_PATH", libraries)
            .env("LLVM_PROFILE_FILE", "/dev/null")
            .stdin(Stdio::null())
            .stderr(Stdio::null());
        if ignored {
            command.arg("--ignored");
        }
        let output = command.output()?;
        Ok(String::from_utf8_lossy(&output.stdout)
            .lines()
            .filter_map(|line| line.strip_suffix(": test"))
            .map(str::to_owned)
            .collect())
    };
    let ignored: BTreeSet<String> = names(true)?.into_iter().collect();
    Ok(names(false)?
        .into_iter()
        .filter(|name| !ignored.contains(name))
        .collect())
}

/// Runs one test alone with its own profile (its child processes too) and answers with the
/// functions it executed, by their symbol names. The binary's first test keeps its profile as
/// the binary's sample, from which its functions are placed.
fn run_one(
    binary: &Binary,
    binary_at: usize,
    name: &str,
    id: usize,
    profiles: &Path,
    libraries: &std::ffi::OsString,
    tools: &Tools,
) -> Result<BTreeSet<String>> {
    let pattern = profiles.join(format!("t{id}-%p-%m.profraw"));
    let mut child = Command::new(&binary.executable)
        .args(["--exact", name, "--test-threads=1", "-q"])
        .current_dir(&binary.package)
        .env("CARGO_MANIFEST_DIR", &binary.package)
        .env("DYLD_FALLBACK_LIBRARY_PATH", libraries)
        .env("LD_LIBRARY_PATH", libraries)
        .env("LLVM_PROFILE_FILE", &pattern)
        .env_remove("RUSTC_WORKSPACE_WRAPPER")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()?;
    let deadline = Instant::now()
        .checked_add(Duration::from_secs(TEST_SECONDS))
        .unwrap_or_else(Instant::now);
    while child.try_wait()?.is_none() {
        if Instant::now() > deadline {
            drop(child.kill());
            drop(child.wait());
            break;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    let prefix = format!("t{id}-");
    let raw: Vec<PathBuf> = std::fs::read_dir(profiles)?
        .filter_map(std::result::Result::ok)
        .map(|entry| entry.path())
        .filter(|path| {
            path.file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.starts_with(&prefix) && n.ends_with(".profraw"))
        })
        .collect();
    if raw.is_empty() {
        return Err(Error::external("reach: a test wrote no profile"));
    }
    let output = Command::new(&tools.profdata)
        .args(["show", "--all-functions", "--covered"])
        .args(&raw)
        .output()?;
    let covered = String::from_utf8_lossy(&output.stdout)
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty() && !line.contains(' '))
        .map(str::to_owned)
        .collect();
    // The binary's sample: the first test to finish keeps its profile, merged.

    let sample = profiles.join(format!("b{binary_at}.profdata"));
    if !sample.exists() {
        let merged = profiles.join(format!("b{binary_at}.{id}.profdata"));
        let status = Command::new(&tools.profdata)
            .args(["merge", "-sparse"])
            .args(&raw)
            .arg("-o")
            .arg(&merged)
            .status()?;
        if status.success() {
            drop(std::fs::rename(&merged, &sample));
        }
    }
    for path in &raw {
        drop(std::fs::remove_file(path));
    }
    Ok(covered)
}

/// Every instrumented function of a binary in this repository: its symbol name, and the file
/// (relative to the repository) and first line of its code.
fn functions_of(
    repo: &Path,
    binary: &Binary,
    sample: &Path,
    tools: &Tools,
) -> Result<HashMap<String, (String, u32)>> {
    let output = Command::new(&tools.cov)
        .args(["export", "--format=text", "--skip-expansions"])
        .arg(format!("--instr-profile={}", sample.display()))
        .arg(&binary.executable)
        .output()?;
    let value: serde_json::Value = serde_json::from_slice(&output.stdout)
        .map_err(|error| Error::external(&format!("reach: llvm-cov export: {error}")))?;
    let root = repo.canonicalize()?;
    let mut places = HashMap::new();
    let functions = value
        .pointer("/data/0/functions")
        .and_then(serde_json::Value::as_array)
        .into_iter()
        .flatten();
    for function in functions {
        let Some(name) = function.get("name").and_then(serde_json::Value::as_str) else {
            continue;
        };
        let Some(region) = function
            .pointer("/regions/0")
            .and_then(serde_json::Value::as_array)
        else {
            continue;
        };
        let line = region
            .first()
            .and_then(serde_json::Value::as_u64)
            .and_then(|line| u32::try_from(line).ok());
        let file = region
            .get(5)
            .and_then(serde_json::Value::as_u64)
            .and_then(|at| usize::try_from(at).ok())
            .and_then(|at| function.pointer(&format!("/filenames/{at}")))
            .and_then(serde_json::Value::as_str);
        let (Some(line), Some(file)) = (line, file) else {
            continue;
        };
        let Ok(relative) = Path::new(file).strip_prefix(&root) else {
            continue;
        };
        let Some(relative) = relative.to_str() else {
            continue;
        };
        places.insert(name.to_owned(), (relative.to_owned(), line));
    }
    Ok(places)
}

fn write(reach: &Reach) -> String {
    let mut out = String::new();
    writeln!(out, "{MAGIC}").ok();
    writeln!(out, "digest\t{}", reach.digest).ok();
    writeln!(out, "features\t{}", reach.features).ok();
    for test in &reach.tests {
        writeln!(
            out,
            "test\t{}\t{}\t{}",
            test.target,
            test.name,
            u8::from(test.measured)
        )
        .ok();
    }
    let mut paths: Vec<&String> = reach.hits.keys().collect();
    paths.sort();
    for path in paths {
        for (line, tests) in reach.hits.get(path).into_iter().flatten() {
            let ids: Vec<String> = tests.iter().map(u32::to_string).collect();
            writeln!(out, "hit\t{path}\t{line}\t{}", ids.join(",")).ok();
        }
    }
    out
}

fn read(text: &str) -> Option<Reach> {
    let mut lines = text.lines();
    (lines.next()? == MAGIC).then_some(())?;
    let mut reach = Reach {
        digest: String::new(),
        features: String::new(),
        tests: Vec::new(),
        hits: HashMap::new(),
    };
    for line in lines {
        let mut fields = line.split('\t');
        match fields.next()? {
            "digest" => fields.next()?.clone_into(&mut reach.digest),
            "features" => fields.next()?.clone_into(&mut reach.features),
            "test" => reach.tests.push(Test {
                measured: fields.clone().nth(2) != Some("0"),
                target: fields.next()?.to_owned(),
                name: fields.next()?.to_owned(),
            }),
            "hit" => {
                let path = fields.next()?.to_owned();
                let at: u32 = fields.next()?.parse().ok()?;
                let ids: Vec<u32> = fields
                    .next()
                    .unwrap_or_default()
                    .split(',')
                    .filter(|id| !id.is_empty())
                    .filter_map(|id| id.parse().ok())
                    .collect();
                reach.hits.entry(path).or_default().push((at, ids));
            }
            _ => {}
        }
    }
    Some(reach)
}

#[cfg(test)]
mod tests {
    use super::{Reach, Test, read, write};

    #[test]
    fn a_map_reads_back_as_written_and_answers_by_lines() {
        let mut reach = Reach {
            digest: "d".to_owned(),
            features: "all".to_owned(),
            tests: vec![
                Test {
                    target: "-p a --lib".to_owned(),
                    name: "t::one".to_owned(),
                    measured: true,
                },
                Test {
                    target: "-p a --test api".to_owned(),
                    name: "two".to_owned(),
                    measured: false,
                },
            ],
            hits: std::collections::HashMap::new(),
        };
        reach.hits.insert(
            "src/lib.rs".to_owned(),
            vec![(3, vec![0, 1]), (9, vec![]), (20, vec![1])],
        );
        let back = read(&write(&reach)).unwrap();
        assert_eq!(back.tests.len(), 2);
        // Measured and run, measured and run by none, not measured at all.
        assert_eq!(back.measured("src/lib.rs", 1, 10).map(|t| t.len()), Some(2));
        assert_eq!(back.measured("src/lib.rs", 8, 12).map(|t| t.len()), Some(0));
        assert_eq!(back.measured("src/lib.rs", 30, 40), None);
        assert_eq!(back.measured("src/other.rs", 1, 99), None);
        assert_eq!(back.test(1).map(|t| t.name.as_str()), Some("two"));
        assert_eq!(
            back.tests.iter().map(|t| t.measured).collect::<Vec<_>>(),
            [true, false]
        );
        assert_eq!(back.features, "all");
    }
}
