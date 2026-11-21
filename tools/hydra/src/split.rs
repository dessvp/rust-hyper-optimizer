//! The merge-request split proposal: how a change that is too large for one review could be
//! cut into parts of about 1,500 to 2,000 lines, between crates where possible.

use std::collections::BTreeMap;
use std::path::Path;
use std::time::Instant;

use crate::count;
use crate::error::Result;
use crate::fingerprint::elapsed;

/// A part may hold at most this many lines: 2,000 and ten per cent over.
const RANGE_MAX: u64 = 2_200;
/// Directories whose second path component names a unit of work (`crates/<name>`).
const WORKSPACE_DIRS: [&str; 5] = ["crates", "apps", "libs", "packages", "services"];

/// The files of one group that sit in one part.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Piece {
    pub(crate) group: String,
    pub(crate) files: Vec<(String, u64)>,
    /// How many files the group has in all.
    pub(crate) of: usize,
}

impl Piece {
    fn lines(&self) -> u64 {
        self.files
            .iter()
            .fold(0_u64, |sum, (_, lines)| sum.saturating_add(*lines))
    }
}

/// One merge request of the proposal.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Part {
    pub(crate) pieces: Vec<Piece>,
}

impl Part {
    pub(crate) fn lines(&self) -> u64 {
        self.pieces
            .iter()
            .fold(0_u64, |sum, piece| sum.saturating_add(piece.lines()))
    }
}

/// `crates/<name>` for a file inside a workspace directory, else its first directory,
/// else `.` for a file at the root.
fn group_of(path: &str) -> String {
    let mut parts = path.split('/');
    let (Some(first), Some(second)) = (parts.next(), parts.next()) else {
        return String::from(".");
    };
    if WORKSPACE_DIRS.contains(&first)
        && let Some(_file) = parts.next()
    {
        return format!("{first}/{second}");
    }
    first.to_owned()
}

/// `domain`-like groups first, `app` last, the rest alphabetically.
fn rank(group: &str) -> u8 {
    match group.rsplit('/').next() {
        Some("domain") => 0,
        Some("app") => 2,
        Some(_) | None => 1,
    }
}

/// The size the cost is measured from: the middle of the 1,500 to 2,000 range.
const TARGET: u64 = 1_750;
/// What cutting inside a group costs, in the same unit as being off target: as much as a part
/// that is 500 lines too big or too small. A cut between groups is free.
const INSIDE_GROUP_CUT: u64 = 500 * 500;

/// One file in the order the parts are cut from.
struct Item {
    group: String,
    path: String,
    lines: u64,
}

/// The files in cutting order: `domain`-like groups first, `app` last, the rest
/// alphabetically, and the files of a group by path.
fn ordered(files: &[(String, u64)]) -> Vec<Item> {
    let mut items: Vec<Item> = files
        .iter()
        .map(|(path, lines)| Item {
            group: group_of(path),
            path: path.clone(),
            lines: *lines,
        })
        .collect();
    items.sort_by(|a, b| {
        (rank(&a.group), &a.group, &a.path).cmp(&(rank(&b.group), &b.group, &b.path))
    });
    items
}

/// What one part costs: the square of how far its size is from the target.
fn part_cost(size: u64) -> u64 {
    let off = size.abs_diff(TARGET);
    off.saturating_mul(off)
}

/// The best way to cut `items` into consecutive parts: the fewest parts first, and among
/// those the most even ones, with a cut inside a group costing extra. Exact, by dynamic
/// programming over the cut points, so no choice is left to a greedy rule. A part is at most
/// [`RANGE_MAX`] lines unless it is one file that is larger by itself.
///
/// Returns the index where each part starts, in order.
fn best_cuts(items: &[Item]) -> Vec<usize> {
    let count = items.len();
    // best[i] = (parts, cost, where the last part starts) for the first i items.
    let mut best: Vec<Option<(usize, u64, usize)>> = vec![None; count.saturating_add(1)];
    if let Some(first) = best.first_mut() {
        *first = Some((0, 0, 0));
    }
    for end in 1..=count {
        let mut size = 0_u64;
        let mut choice: Option<(usize, u64, usize)> = None;
        for start in (0..end).rev() {
            let Some(item) = items.get(start) else { break };
            size = size.saturating_add(item.lines);
            if size > RANGE_MAX && end.saturating_sub(start) > 1 {
                break;
            }
            let Some(Some((parts, cost, _))) = best.get(start) else {
                continue;
            };
            let inside = start > 0
                && items
                    .get(start.saturating_sub(1))
                    .is_some_and(|before| before.group == item.group);
            let cut = if inside { INSIDE_GROUP_CUT } else { 0 };
            let candidate = (
                parts.saturating_add(1),
                cost.saturating_add(part_cost(size)).saturating_add(cut),
                start,
            );
            if choice.is_none_or(|(p, c, _)| (candidate.0, candidate.1) < (p, c)) {
                choice = Some(candidate);
            }
        }
        if let Some(slot) = best.get_mut(end) {
            *slot = choice;
        }
    }
    let mut starts = Vec::new();
    let mut at = count;
    while at > 0 {
        let Some(Some((_, _, start))) = best.get(at) else {
            break;
        };
        starts.push(*start);
        at = *start;
    }
    starts.reverse();
    starts
}

/// Cuts `files` (path, changed lines) into parts. Deterministic, never makes an empty part,
/// and the cut is optimal (see [`best_cuts`]). Work that fits one merge request comes back as
/// a single part.
pub(crate) fn plan(files: &[(String, u64)]) -> Vec<Part> {
    if files.is_empty() {
        return Vec::new();
    }
    let total = files
        .iter()
        .fold(0_u64, |sum, (_, lines)| sum.saturating_add(*lines));
    if total <= RANGE_MAX {
        let mut all = files.to_vec();
        all.sort();
        let of = all.len();
        return vec![Part {
            pieces: vec![Piece {
                group: String::from("*"),
                files: all,
                of,
            }],
        }];
    }

    let items = ordered(files);
    let mut group_sizes: BTreeMap<&str, usize> = BTreeMap::new();
    for item in &items {
        let entry = group_sizes.entry(item.group.as_str()).or_insert(0);
        *entry = entry.saturating_add(1);
    }
    let starts = best_cuts(&items);
    let mut parts: Vec<Part> = Vec::new();
    for (index, start) in starts.iter().enumerate() {
        let stop = starts
            .get(index.saturating_add(1))
            .copied()
            .unwrap_or(items.len());
        let mut pieces: Vec<Piece> = Vec::new();
        for item in items.get(*start..stop).unwrap_or(&[]) {
            let same = pieces.last().is_some_and(|piece| piece.group == item.group);
            if !same {
                pieces.push(Piece {
                    group: item.group.clone(),
                    files: Vec::new(),
                    of: group_sizes.get(item.group.as_str()).copied().unwrap_or(0),
                });
            }
            if let Some(piece) = pieces.last_mut() {
                piece.files.push((item.path.clone(), item.lines));
            }
        }
        if !pieces.is_empty() {
            parts.push(Part { pieces });
        }
    }
    parts
}

/// The proposal as text; `with_files` also lists each file.
pub(crate) fn render(total: u64, file_count: usize, parts: &[Part], with_files: bool) -> String {
    if parts.len() <= 1 {
        return format!("split: {total} lines in {file_count} files: fits one merge request");
    }
    let mut lines = vec![format!(
        "split: {total} lines in {file_count} files: {} parts",
        parts.len()
    )];
    for (index, part) in parts.iter().enumerate() {
        let names: Vec<String> = part
            .pieces
            .iter()
            .map(|piece| {
                let count = piece.files.len();
                let noun = if count == 1 { "file" } else { "files" };
                if count == piece.of {
                    format!("{} ({count} {noun})", piece.group)
                } else {
                    format!("{} ({count} of {} files)", piece.group, piece.of)
                }
            })
            .collect();
        lines.push(format!(
            "part {} of {}: {} lines: {}",
            index.saturating_add(1),
            parts.len(),
            part.lines(),
            names.join(", ")
        ));
        if with_files {
            for piece in &part.pieces {
                for (path, size) in &piece.files {
                    lines.push(format!("  {path} {size}"));
                }
            }
        }
    }
    lines.join("\n")
}

pub(crate) fn run(target: &str, repo: &Path, with_files: bool, started: Instant) -> Result<String> {
    let counted = count::per_file(target, repo)?;
    let files: Vec<(String, u64)> = counted
        .iter()
        .map(|file| (file.path.clone(), file.lines()))
        .collect();
    let total = files
        .iter()
        .fold(0_u64, |sum, (_, lines)| sum.saturating_add(*lines));
    let parts = plan(&files);
    let text = render(total, files.len(), &parts, with_files);
    Ok(format!("{text}\n{}", elapsed(started)))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A small deterministic generator, so the property tests are repeatable.
    struct Lcg(u64);

    impl Lcg {
        fn next(&mut self, below: u64) -> u64 {
            self.0 = self
                .0
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1_442_695_040_888_963_407);
            self.0
                .checked_shr(33)
                .unwrap_or(0)
                .checked_rem(below)
                .unwrap_or(0)
        }
    }

    fn random_files(seed: u64) -> Vec<(String, u64)> {
        let mut rng = Lcg(seed);
        let count = rng.next(60).saturating_add(1);
        let mut files = Vec::new();
        for i in 0..count {
            let dir = match rng.next(6) {
                0 => "crates/domain".to_owned(),
                1 => "crates/app".to_owned(),
                2 => "crates/store".to_owned(),
                3 => "crates/http".to_owned(),
                4 => "docs".to_owned(),
                _ => format!("crates/extra{}", rng.next(3)),
            };
            let size = if rng.next(10) == 0 {
                rng.next(3_000)
            } else {
                rng.next(500)
            };
            files.push((format!("{dir}/src/f{i}.rs"), size));
        }
        files
    }

    #[test]
    fn parts_sum_to_the_total_and_respect_the_range() {
        for seed in 0..300 {
            let files = random_files(seed);
            let total: u64 = files.iter().map(|f| f.1).sum();
            let parts = plan(&files);
            assert_ne!(parts.len(), 0);
            assert_eq!(parts.iter().map(Part::lines).sum::<u64>(), total, "{seed}");
            let in_parts: usize = parts
                .iter()
                .flat_map(|p| &p.pieces)
                .map(|piece| piece.files.len())
                .sum();
            assert_eq!(in_parts, files.len(), "every file lands in a part");
            for part in &parts {
                assert!(!part.pieces.is_empty(), "no empty part");
                assert!(part.pieces.iter().all(|piece| !piece.files.is_empty()));
                let biggest = part
                    .pieces
                    .iter()
                    .flat_map(|piece| &piece.files)
                    .map(|f| f.1)
                    .max()
                    .unwrap();
                assert!(
                    part.lines() <= RANGE_MAX || part.pieces.len() == 1 && part.lines() == biggest,
                    "seed {seed}: a part of {} lines",
                    part.lines()
                );
            }
        }
    }

    #[test]
    fn the_order_is_stable_whatever_the_input_order() {
        for seed in 0..50 {
            let files = random_files(seed);
            let mut reversed = files.clone();
            reversed.reverse();
            assert_eq!(plan(&files), plan(&files));
            assert_eq!(plan(&files), plan(&reversed), "seed {seed}");
        }
    }

    #[test]
    fn small_work_stays_one_merge_request() {
        let files = vec![("crates/a/src/x.rs".to_owned(), 2_200)];
        assert_eq!(plan(&files).len(), 1);
        assert!(render(2_200, 1, &plan(&files), false).contains("fits one merge request"));
        assert_eq!(plan(&[]).len(), 0);
    }

    #[test]
    fn domain_first_app_last_groups_are_not_cut_when_they_fit() {
        let files = vec![
            ("crates/app/src/main.rs".to_owned(), 1_500),
            ("crates/zeta/src/lib.rs".to_owned(), 1_500),
            ("crates/domain/src/lib.rs".to_owned(), 1_500),
            ("crates/alpha/src/lib.rs".to_owned(), 1_500),
        ];
        let parts = plan(&files);
        let names: Vec<&str> = parts
            .iter()
            .flat_map(|p| &p.pieces)
            .map(|piece| piece.group.as_str())
            .collect();
        assert_eq!(
            names,
            ["crates/domain", "crates/alpha", "crates/zeta", "crates/app"]
        );
        assert_eq!(parts.len(), 4, "1,500 + 1,500 would overshoot 2,200");
        assert!(
            render(6_000, 4, &parts, false)
                .contains("part 1 of 4: 1500 lines: crates/domain (1 file)")
        );
    }

    #[test]
    fn a_large_group_is_cut_between_files_and_small_groups_are_joined() {
        let mut files: Vec<(String, u64)> = (0..10)
            .map(|i| (format!("crates/big/src/m{i}.rs"), 700))
            .collect();
        files.push(("crates/domain/src/lib.rs".to_owned(), 300));
        files.push(("crates/app/src/main.rs".to_owned(), 100));
        let parts = plan(&files);
        assert_eq!(parts.iter().map(Part::lines).sum::<u64>(), 7_400);
        assert!(parts.iter().all(|p| p.lines() <= RANGE_MAX));
        let text = render(7_400, 12, &parts, true);
        assert!(text.contains("crates/big (2 of 10 files)") || text.contains("of 10 files"));
        assert!(text.contains("\n  crates/domain/src/lib.rs 300"));
    }

    /// The cost of cutting `items` at `starts`: the parts' costs and the inside-group cuts, or
    /// `None` when a part is over the size limit.
    fn cost_of(items: &[Item], starts: &[usize]) -> Option<u64> {
        let mut cost = 0_u64;
        for (k, start) in starts.iter().enumerate() {
            let stop = starts
                .get(k.saturating_add(1))
                .copied()
                .unwrap_or(items.len());
            let slice = items.get(*start..stop)?;
            let size = slice
                .iter()
                .fold(0_u64, |sum, item| sum.saturating_add(item.lines));
            if size > RANGE_MAX && slice.len() > 1 {
                return None;
            }
            cost = cost.saturating_add(part_cost(size));
            let before = start.checked_sub(1).and_then(|at| items.get(at));
            let here = items.get(*start);
            if let (Some(before), Some(here)) = (before, here)
                && before.group == here.group
            {
                cost = cost.saturating_add(INSIDE_GROUP_CUT);
            }
        }
        Some(cost)
    }

    /// Every way to cut the sequence into consecutive parts, by brute force: the best
    /// (parts, cost) among those that respect the size limit.
    fn brute_force(files: &[(String, u64)]) -> Option<(usize, u64)> {
        let items = ordered(files);
        let gaps = items.len().saturating_sub(1);
        let mut best: Option<(usize, u64)> = None;
        for mask in 0_u32..(1_u32 << gaps) {
            let mut starts = vec![0_usize];
            for bit in 0..gaps {
                if (mask >> bit) & 1 == 1 {
                    starts.push(bit.saturating_add(1));
                }
            }
            if let Some(cost) = cost_of(&items, &starts) {
                let candidate = (starts.len(), cost);
                if best.is_none_or(|b| candidate < b) {
                    best = Some(candidate);
                }
            }
        }
        best
    }

    #[test]
    fn the_cut_is_optimal_checked_against_every_possible_cut() {
        let dirs = ["crates/domain", "crates/http", "crates/store", "crates/app"];
        for seed in 0..400 {
            let mut rng = Lcg(seed);
            let count = rng.next(9).saturating_add(2);
            let files: Vec<(String, u64)> = (0..count)
                .map(|i| {
                    let dir = dirs
                        .get(usize::try_from(rng.next(4)).unwrap())
                        .copied()
                        .unwrap();
                    let size = if rng.next(8) == 0 {
                        rng.next(3_000)
                    } else {
                        rng.next(900).saturating_add(100)
                    };
                    (format!("{dir}/src/f{i}.rs"), size)
                })
                .collect();
            let total: u64 = files.iter().map(|f| f.1).sum();
            if total <= RANGE_MAX {
                continue;
            }
            let parts = plan(&files);
            let items = ordered(&files);
            let cost = cost_of(&items, &best_cuts(&items));
            assert_eq!(
                cost.map(|cost| (parts.len(), cost)),
                brute_force(&files),
                "seed {seed}: {files:?}"
            );
        }
    }

    #[test]
    fn a_small_leftover_part_is_balanced_away() {
        // The greedy rule gave 570 then 2,137 lines. The cut is now even, inside a group
        // because that is cheaper than a weak part.
        let files = vec![
            ("crates/domain/src/a.rs".to_owned(), 570),
            ("crates/http/src/a.rs".to_owned(), 700),
            ("crates/http/src/b.rs".to_owned(), 700),
            ("crates/http/src/c.rs".to_owned(), 737),
        ];
        let sizes: Vec<u64> = plan(&files).iter().map(Part::lines).collect();
        assert_eq!(sizes.len(), 2);
        assert!(sizes.iter().all(|size| *size >= 1_200), "{sizes:?}");
    }

    #[test]
    fn a_group_boundary_is_preferred_to_a_slightly_more_even_cut_inside_a_group() {
        // Cutting inside the second group gives 2,100 and 1,700 (more even, but it splits a
        // group); the boundary gives 1,600 and 2,200 and splits nothing. The boundary wins.
        let files = vec![
            ("crates/domain/src/a.rs".to_owned(), 1_000),
            ("crates/domain/src/b.rs".to_owned(), 600),
            ("crates/http/src/a.rs".to_owned(), 500),
            ("crates/http/src/b.rs".to_owned(), 1_700),
        ];
        let parts = plan(&files);
        assert_eq!(
            parts.iter().map(Part::lines).collect::<Vec<_>>(),
            [1_600, 2_200]
        );
        assert!(parts.iter().all(|part| part.pieces.len() == 1));
    }
}
