//! What performance work asks of the code: the call path from a benchmark to the function it
//! measures, the places that allocate or copy on that path, and a benchmark run read the way
//! a decision needs it (each result, its change against the last run, and whether that change
//! is beyond the noise).
//!
//! Paths and calls are by name, like `impact`: a guide to what to read, said as such.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::fmt::Write as _;
use std::path::Path;
use std::time::Instant;

use crate::error::{Error, Result};
use crate::index::{File, Index, Item};
use crate::query::{self, Options};

/// The standard macros whose names a workspace function may share.
const STD_MACROS: [&str; 16] = [
    "format",
    "vec",
    "write",
    "writeln",
    "print",
    "println",
    "eprint",
    "eprintln",
    "assert",
    "assert_eq",
    "assert_ne",
    "panic",
    "matches",
    "debug_assert",
    "dbg",
    "concat",
];

/// How far a path is searched, in calls.
const PATH_DEPTH: usize = 12;

/// An item, as `(file, item)` positions in the index.
type At = (usize, usize);

fn item(index: &Index, at: At) -> Option<(&File, &Item)> {
    let file = index.files.get(at.0)?;
    Some((file, file.items.get(at.1)?))
}

fn one(index: &Index, target: &str) -> Result<At> {
    let options = Options {
        path: None,
        kind: None,
        budget: 0,
        depth: 0,
    };
    let found = crate::ctx::resolve(index, target, &options);
    match found.as_slice() {
        [only] => Ok(*only),
        [] => Err(Error::usage(&format!(
            "nothing matches {target}: try hydra find ~{target}, or give path:line"
        ))),
        many => Err(Error::usage(&format!(
            "{} items match {target}: name exactly one (Owner::name, module::name, or path:line)",
            many.len()
        ))),
    }
}

/// The workspace items an item calls or names, by name: the definitions of the names its own
/// references carry.
fn callees(index: &Index, at: At) -> Vec<At> {
    let Some((file, _)) = item(index, at) else {
        return Vec::new();
    };
    let holder = u32::try_from(at.1).ok();
    let names: BTreeSet<u32> = file
        .refs
        .iter()
        .filter(|reference| reference.item == holder)
        .map(|reference| reference.name)
        .collect();
    // `format!(…)` names `format`: a standard macro, not the workspace's `fn format`.
    let macros: BTreeSet<u32> = STD_MACROS
        .iter()
        .filter_map(|name| index.id(name))
        .collect();
    let mut out: Vec<At> = names
        .into_iter()
        .filter(|name| !macros.contains(name))
        .flat_map(|name| index.definitions(name))
        .filter(|next| *next != at)
        .filter(|next| item(index, *next).is_some_and(|(_, it)| it.kind.is_callable()))
        .collect();
    // An item nested in this one (a closure's helper, a local fn) is part of it.
    out.extend(
        file.items
            .iter()
            .enumerate()
            .filter(|(inner_at, inner)| {
                *inner_at != at.1
                    && item(index, at).is_some_and(|(_, outer)| {
                        outer.start <= inner.start && inner.end <= outer.end
                    })
            })
            .map(|(inner_at, _)| (at.0, inner_at)),
    );
    out.sort_unstable();
    out.dedup();
    out
}

fn label(index: &Index, at: At) -> String {
    item(index, at).map_or_else(String::new, |(file, it)| {
        format!(
            "{} {} {}:{}-{}",
            it.kind_name(),
            it.qualified(),
            file.path,
            it.start,
            it.end
        )
    })
}

/// `hydra path <from> <to>`: the shortest chain of calls from one item to another.
pub(crate) fn path(repo: &Path, from: &str, to: &str, started: Instant) -> Result<String> {
    let index = query::open(repo)?;
    let start = one(&index, from)?;
    let goal = one(&index, to)?;
    let mut came_from: BTreeMap<At, At> = BTreeMap::new();
    let mut seen: BTreeSet<At> = BTreeSet::from([start]);
    let mut queue: VecDeque<(At, usize)> = VecDeque::from([(start, 0_usize)]);
    let mut reached = start == goal;
    while let Some((at, depth)) = queue.pop_front() {
        if reached || depth >= PATH_DEPTH {
            break;
        }
        for next in callees(&index, at) {
            if seen.insert(next) {
                came_from.insert(next, at);
                if next == goal {
                    reached = true;
                    break;
                }
                queue.push_back((next, depth.saturating_add(1)));
            }
        }
    }
    let mut out = String::new();
    if reached {
        let mut chain = vec![goal];
        let mut at = goal;
        while let Some(before) = came_from.get(&at) {
            chain.push(*before);
            at = *before;
        }
        chain.reverse();
        writeln!(
            out,
            "path ({} calls, by name):",
            chain.len().saturating_sub(1)
        )
        .ok();
        for (step, at) in chain.iter().enumerate() {
            writeln!(out, "  {step}. {}", label(&index, *at)).ok();
        }
    } else {
        writeln!(
            out,
            "no path from {from} to {to} within {PATH_DEPTH} calls by name ({} items reached); a call through a trait object or a callback is not followed",
            seen.len()
        )
        .ok();
    }
    query::footer(&mut out, &format!("path {from} → {to}"), &index, started);
    Ok(out)
}

/// What allocates or copies, by the words that do it. Each with a short name for the report.
const ALLOCATES: [(&str, &str); 22] = [
    ("Vec::new(", "Vec::new"),
    ("Vec::with_capacity(", "Vec::with_capacity"),
    ("vec![", "vec!"),
    ("String::new(", "String::new"),
    ("String::from(", "String::from"),
    ("String::with_capacity(", "String::with_capacity"),
    ("format!(", "format!"),
    (".to_string()", "to_string"),
    (".to_owned()", "to_owned"),
    (".to_vec()", "to_vec"),
    (".clone()", "clone"),
    (".cloned()", "cloned"),
    (".collect", "collect"),
    ("Box::new(", "Box::new"),
    ("Rc::new(", "Rc::new"),
    ("Arc::new(", "Arc::new"),
    ("HashMap::new(", "HashMap::new"),
    ("BTreeMap::new(", "BTreeMap::new"),
    ("HashSet::new(", "HashSet::new"),
    (".push(", "push (may grow)"),
    (".push_str(", "push_str (may grow)"),
    (".extend(", "extend (may grow)"),
];

/// The lines of `it` (less the items nested in it, listed themselves) that allocate or copy,
/// each as `line names`; every name found is counted in `kinds`.
fn alloc_lines(
    source: &str,
    file: &File,
    it: &Item,
    kinds: &mut BTreeMap<&'static str, usize>,
) -> Vec<String> {
    let nested: Vec<(u32, u32)> = file
        .items
        .iter()
        .filter(|inner| !std::ptr::eq(*inner, it) && it.start <= inner.start && inner.end <= it.end)
        .map(|inner| (inner.start, inner.end))
        .collect();
    let mut hits: Vec<String> = Vec::new();
    for (number, line) in source.lines().enumerate() {
        let number = u32::try_from(number).unwrap_or(u32::MAX).saturating_add(1);
        let code = line.split("//").next().unwrap_or("");
        if number < it.start
            || number > it.end
            || nested
                .iter()
                .any(|(from, to)| *from <= number && number <= *to)
        {
            continue;
        }
        let found: Vec<&'static str> = ALLOCATES
            .iter()
            .filter(|(word, _)| code.contains(word))
            .map(|(_, name)| *name)
            .collect();
        if found.is_empty() {
            continue;
        }
        for name in &found {
            let count = kinds.entry(name).or_insert(0_usize);
            *count = count.saturating_add(1);
        }
        hits.push(format!("{number} {}", found.join(", ")));
    }
    hits
}

/// `hydra allocs <item> [--depth N]`: the lines that allocate or copy, in the item and in what
/// it calls (by name) up to `depth` calls down.
pub(crate) fn allocs(repo: &Path, target: &str, depth: usize, started: Instant) -> Result<String> {
    let index = query::open(repo)?;
    let start = one(&index, target)?;
    let mut levels: Vec<Vec<At>> = vec![vec![start]];
    let mut seen: BTreeSet<At> = BTreeSet::from([start]);
    for _ in 0..depth {
        let next: Vec<At> = levels
            .last()
            .into_iter()
            .flatten()
            .flat_map(|at| callees(&index, *at))
            .filter(|at| item(&index, *at).is_some_and(|(_, it)| !it.test))
            .filter(|at| seen.insert(*at))
            .collect();
        if next.is_empty() {
            break;
        }
        levels.push(next);
    }
    let mut sources: BTreeMap<usize, String> = BTreeMap::new();
    let mut out = String::new();
    let mut total = 0_usize;
    let mut kinds: BTreeMap<&'static str, usize> = BTreeMap::new();
    for (level, ats) in levels.iter().enumerate() {
        for at in ats {
            let Some((file, it)) = item(&index, *at) else {
                continue;
            };
            let source = sources.entry(at.0).or_insert_with(|| {
                std::fs::read_to_string(repo.join(&file.path)).unwrap_or_default()
            });
            let hits = alloc_lines(source, file, it, &mut kinds);
            if hits.is_empty() {
                continue;
            }
            total = total.saturating_add(hits.len());
            writeln!(out, "{} (depth {level}):", label(&index, *at)).ok();
            for hit in hits.iter().take(12) {
                writeln!(out, "  {hit}").ok();
            }
            if hits.len() > 12 {
                writeln!(out, "  · {} more lines", hits.len().saturating_sub(12)).ok();
            }
        }
    }
    let reached: usize = levels.iter().map(Vec::len).sum();
    if total == 0 {
        writeln!(
            out,
            "no allocating or copying call in {target} or the {} items it reaches within {depth} calls",
            reached.saturating_sub(1)
        )
        .ok();
    } else {
        let mut ranked: Vec<(&str, usize)> = kinds.into_iter().collect();
        ranked.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(b.0)));
        let summary: Vec<String> = ranked
            .iter()
            .map(|(name, n)| format!("{n} {name}"))
            .collect();
        writeln!(
            out,
            "{total} lines in {reached} items within {depth} calls, by name: {} · a guide to read, not a profile",
            summary.join(" · ")
        )
        .ok();
    }
    query::footer(&mut out, &format!("allocs {target}"), &index, started);
    Ok(out)
}

/// One benchmark's result, as criterion prints it.
#[derive(Default)]
struct Bench {
    name: String,
    time: String,
    change: String,
    verdict: String,
    /// The width of the time's confidence interval against its estimate, in percent.
    spread: f64,
}

/// A libtest (`#[bench]`, the bencher crate) result line: `test clone_512 ... bench:  24 ns/iter
/// (+/- 1)`, its spread the `+/-` against the time.
fn libtest_bench(line: &str) -> Option<Bench> {
    let rest = line.strip_prefix("test ")?;
    let (name, result) = rest.split_once(" ... bench:")?;
    let (time, spread) = result.split_once("ns/iter")?;
    let estimate: f64 = time.trim().replace(',', "").parse().ok()?;
    let plus_minus: f64 = spread
        .trim()
        .trim_start_matches("(+/-")
        .trim_end_matches(')')
        .trim()
        .replace(',', "")
        .parse()
        .unwrap_or(0.0);
    Some(Bench {
        name: name.trim().to_owned(),
        time: format!("{} ns", time.trim()),
        spread: if estimate > 0.0 {
            plus_minus * 2.0 / estimate * 100.0
        } else {
            0.0
        },
        ..Bench::default()
    })
}

/// A libtest result's baseline, kept by hydra (libtest keeps none): `name<TAB>time` lines.
fn libtest_baseline(repo: &Path, name: &str) -> Result<std::path::PathBuf> {
    Ok(crate::state::dir_for(repo)?.join(format!("bench-{name}.tsv")))
}

/// Against a saved libtest baseline: each result's change and whether it is more than its
/// spread (`+/-`), the only noise libtest reports.
fn compare_libtest(benches: &mut [Bench], saved: &str) {
    for bench in benches.iter_mut() {
        let Some(before) = saved.lines().find_map(|line| {
            let (name, time) = line.split_once('\t')?;
            (name == bench.name)
                .then(|| time.parse::<f64>().ok())
                .flatten()
        }) else {
            continue;
        };
        let now: f64 = bench
            .time
            .trim_end_matches(" ns")
            .replace(',', "")
            .parse()
            .unwrap_or(0.0);
        if before <= 0.0 || now <= 0.0 {
            bench.change = String::from("0 ns");
            bench.verdict = String::from("under a nanosecond: too fast for libtest to compare");
            continue;
        }
        let change = (now - before) / before * 100.0;
        bench.change = format!("{change:+.2}%");
        bench.verdict = if change.abs() * 2.0 <= bench.spread {
            String::from("within its spread")
        } else if change < 0.0 {
            String::from("faster")
        } else {
            String::from("slower")
        };
    }
}

/// A time as criterion writes it (`1.3888 ms`, `473.36 ns`), in nanoseconds.
fn nanos(value: &str, unit: &str) -> Option<f64> {
    let number: f64 = value.parse().ok()?;
    let scale = match unit {
        "ps" => 0.001,
        "ns" => 1.0,
        "µs" | "us" => 1_000.0,
        "ms" => 1_000_000.0,
        "s" => 1_000_000_000.0,
        _ => return None,
    };
    Some(number * scale)
}

/// Criterion's report, read: `name  time: [low est high]`, then `change: […]` and a verdict.
fn read_benches(output: &str) -> Vec<Bench> {
    let mut benches: Vec<Bench> = Vec::new();
    let mut last_name = String::new();
    for line in output.lines() {
        let trimmed = line.trim();
        if let Some(bench) = libtest_bench(trimmed) {
            benches.push(bench);
            continue;
        }
        if let Some((name, rest)) = line.split_once("time:") {
            let name = if name.trim().is_empty() {
                last_name.clone()
            } else {
                name.trim().to_owned()
            };
            let inside = rest
                .trim()
                .trim_start_matches('[')
                .trim_end_matches(']')
                .to_owned();
            let words: Vec<&str> = inside.split_whitespace().collect();
            let spread = match words.as_slice() {
                [low, low_unit, est, est_unit, high, high_unit] => {
                    match (
                        nanos(low, low_unit),
                        nanos(est, est_unit),
                        nanos(high, high_unit),
                    ) {
                        (Some(low), Some(est), Some(high)) if est > 0.0 => {
                            (high - low) / est * 100.0
                        }
                        _ => 0.0,
                    }
                }
                _ => 0.0,
            };
            let estimate = words
                .get(2..4)
                .map_or_else(|| inside.clone(), |pair| pair.join(" "));
            benches.push(Bench {
                name,
                time: estimate,
                spread,
                ..Bench::default()
            });
        } else if !trimmed.is_empty()
            // A name may hold `::`; a message (`Warning: …`) holds `: `.
            && !trimmed.contains(": ")
            && !trimmed.starts_with("Benchmarking")
            && !trimmed.starts_with("Found")
            && !trimmed.starts_with("Gnuplot")
            && !line.starts_with(' ')
        {
            trimmed.clone_into(&mut last_name);
        }
        if let Some(bench) = benches.last_mut() {
            if let Some(rest) = trimmed.strip_prefix("change:") {
                let words: Vec<&str> = rest.split_whitespace().collect();
                // `[-20.511% -20.208% -19.894%] (p = 0.00 < 0.05)`: the middle one.
                bench.change = words.get(1).map_or_else(String::new, |w| (*w).to_owned());
            } else if trimmed.starts_with("Performance has improved")
                || trimmed.starts_with("Performance has regressed")
                || trimmed.starts_with("No change in performance")
                || trimmed.starts_with("Change within noise")
            {
                trimmed.trim_end_matches('.').clone_into(&mut bench.verdict);
            }
        }
    }
    benches
}

/// `hydra bench [repo] [--bench B] [--filter F] [--save NAME] [--against NAME]`: the
/// criterion benchmarks run, each result on one line with its change and whether it is real.
pub(crate) fn bench(repo: &Path, how: &BenchOptions<'_>, started: Instant) -> Result<String> {
    // Lints capped, as `hydra_test` builds: a lint (`unsafe_code = "forbid"`) is the gate's to
    // judge, not a reason the benchmarks cannot run.
    let mut command = crate::rewrite::lints_capped(repo)?;
    // Bench targets only: a lib or bin built for `cargo bench` runs libtest's harness, which
    // refuses criterion's options (`--save-baseline`).
    command.arg("bench").arg("--workspace");
    if let Some(name) = how.bench {
        command.args(["--bench", name]);
    } else {
        command.arg("--benches");
    }
    command.arg("--");
    if let Some(filter) = how.filter {
        command.arg(filter);
    }
    // Criterion keeps baselines itself; libtest's benches take no such options, so hydra keeps
    // theirs.
    let criterion = uses_criterion(repo);
    if criterion {
        if let Some(name) = how.save {
            command.args(["--save-baseline", name]);
        }
        if let Some(name) = how.against {
            command.args(["--baseline", name]);
        }
    }
    let output = command.stdin(std::process::Stdio::null()).output()?;
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    let mut benches = read_benches(&stdout);
    if !criterion {
        libtest_baselines(repo, how, &mut benches)?;
    }
    let mut out = String::new();
    if !output.status.success() && benches.is_empty() {
        let errors: Vec<&str> = stderr
            .lines()
            .filter(|line| line.starts_with("error"))
            .take(6)
            .collect();
        return Err(Error::external(&format!(
            "cargo bench failed: {}",
            if errors.is_empty() {
                stderr.lines().last().unwrap_or("").to_owned()
            } else {
                errors.join(" · ")
            }
        )));
    }
    if benches.is_empty() {
        writeln!(
            out,
            "no benchmark result in the output (criterion's or libtest's): no benchmark matched the filter"
        )
        .ok();
    }
    let mut noisy = 0_usize;
    for bench in &benches {
        let change = if bench.change.is_empty() {
            String::from("no earlier run to compare")
        } else {
            format!("{} · {}", bench.change, bench.verdict)
        };
        let noisy_note = if bench.spread > 5.0 {
            noisy = noisy.saturating_add(1);
            format!(" · NOISY (±{:.0}%)", bench.spread / 2.0)
        } else {
            String::new()
        };
        writeln!(
            out,
            "  {}  {}  {change}{noisy_note}",
            bench.name, bench.time
        )
        .ok();
    }
    if noisy > 0 {
        writeln!(
            out,
            "{noisy} results spread more than 5%: a change smaller than that is not shown by this run; close other work and run again"
        )
        .ok();
    }
    write!(
        out,
        "bench: {} results{}{} {}",
        benches.len(),
        how.save
            .map_or_else(String::new, |name| format!(", saved as baseline {name}")),
        how.against.map_or_else(String::new, |name| format!(
            ", compared with baseline {name}"
        )),
        crate::fingerprint::elapsed(started)
    )
    .ok();
    Ok(out)
}

/// `against=` and `save=` for libtest's benches, which keep no baselines of their own.
fn libtest_baselines(repo: &Path, how: &BenchOptions<'_>, benches: &mut [Bench]) -> Result<()> {
    if let Some(name) = how.against {
        let saved = std::fs::read_to_string(libtest_baseline(repo, name)?).map_err(|_| {
            Error::usage(&format!(
                "no baseline {name}: save one first with hydra_bench save={name}"
            ))
        })?;
        compare_libtest(benches, &saved);
    }
    if let Some(name) = how.save {
        let mut lines = String::new();
        for bench in benches.iter() {
            writeln!(
                lines,
                "{}\t{}",
                bench.name,
                bench.time.trim_end_matches(" ns").replace(',', "")
            )
            .ok();
        }
        std::fs::write(libtest_baseline(repo, name)?, lines)?;
    }
    Ok(())
}

/// Whether any manifest of the repository depends on criterion.
fn uses_criterion(repo: &Path) -> bool {
    let mut manifests = vec![repo.join("Cargo.toml")];
    manifests.extend(
        crate::query::crates(repo)
            .iter()
            .map(|krate| repo.join(&krate.dir).join("Cargo.toml")),
    );
    manifests.iter().any(|manifest| {
        std::fs::read_to_string(manifest).is_ok_and(|text| {
            text.lines()
                .any(|line| line.trim_start().starts_with("criterion"))
        })
    })
}

/// What `hydra bench` runs.
#[derive(Default)]
pub(crate) struct BenchOptions<'a> {
    pub(crate) bench: Option<&'a str>,
    pub(crate) filter: Option<&'a str>,
    pub(crate) save: Option<&'a str>,
    pub(crate) against: Option<&'a str>,
}

#[cfg(test)]
mod tests {
    use super::read_benches;

    #[test]
    fn libtest_bench_lines_are_read_and_compared_with_a_saved_baseline() {
        let mut benches = read_benches(
            "running 2 tests\ntest clone_512 ... bench:          24 ns/iter (+/- 1)\ntest push_string ... bench:       1,016 ns/iter (+/- 27)\n",
        );
        assert_eq!(benches.len(), 2);
        assert_eq!(benches.get(1).map(|b| b.time.as_str()), Some("1,016 ns"));
        super::compare_libtest(&mut benches, "clone_512\t30\npush_string\t1020\n");
        assert_eq!(
            benches
                .first()
                .map(|b| (b.change.as_str(), b.verdict.as_str())),
            Some(("-20.00%", "faster"))
        );
        assert_eq!(
            benches.get(1).map(|b| b.verdict.as_str()),
            Some("within its spread")
        );
    }

    #[test]
    fn criterion_output_is_read_to_one_line_per_result() {
        let output = "Benchmarking parse::string\nparse::string           time:   [1.1700 µs 1.1775 µs 1.1850 µs]\n                        change: [-50.511% -50.208% -49.894%] (p = 0.00 < 0.05)\n                        Performance has improved.\nparse::number\n                        time:   [100.00 ns 120.00 ns 140.00 ns]\n";
        let benches = read_benches(output);
        assert_eq!(benches.len(), 2);
        let first = benches.first().unwrap();
        assert_eq!(
            (
                first.name.as_str(),
                first.time.as_str(),
                first.change.as_str(),
                first.verdict.as_str()
            ),
            (
                "parse::string",
                "1.1775 µs",
                "-50.208%",
                "Performance has improved"
            )
        );
        assert!(first.spread < 5.0);
        let second = benches.get(1).unwrap();
        assert_eq!(second.name, "parse::number");
        assert!(second.spread > 30.0, "{}", second.spread);
    }
}
