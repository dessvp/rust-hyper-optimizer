//! `hydra mcp`: hydra as a Model Context Protocol server, so Claude Code calls it as a tool
//! instead of starting a process per question, and its index stays in memory between calls.
//!
//! The transport is MCP's stdio framing: one JSON-RPC message per line on standard input, one
//! response per line on standard output. The server is synchronous and single-threaded; it
//! answers `initialize`, `ping`, `tools/list` and `tools/call`, and ignores notifications.
//! Before every answer the in-memory index is checked against the files (a stat per file and
//! directory); anything that changed is reloaded, so an answer is never staler than a
//! one-shot command's.
//!
//! Every tool answers with plain text in `content`, the same text the command line prints:
//! short, placed, with read windows instead of file contents.

use std::io::{BufRead, Write};
use std::path::{Path, PathBuf};
use std::time::Instant;

use serde_json::{Value, json};

use crate::error::{Error, Result};
use crate::query;

/// Protocol versions this server speaks; the client's choice wins when it is one of them.
const VERSIONS: [&str; 5] = [
    "2026-07-28",
    "2025-11-25",
    "2025-06-18",
    "2025-03-26",
    "2024-11-05",
];

/// What the model reads once, at connection: when to reach for hydra.
const INSTRUCTIONS: &str = "hydra does the mechanical work on Rust code at every place at once; you decide what it should mean. \
Pick the tool by what you want, never cat/grep/sed/cargo by hand on Rust code:\n\
- see one item before changing it: hydra_ctx target= (span, read window, uses, users, the tests that reach it); read only that window\n\
- what a change reaches: hydra_impact target= (one item), hydra_brief (the change in progress)\n\
- where it is: hydra_find (definitions), hydra_refs (every use), hydra_grep (text), hydra_outline / hydra_map / hydra_graph (a file, the surface, the crates)\n\
- change one item: hydra_edit (replace; insert=after|before|end to add; delete=true to remove)\n\
- the same change at many places: hydra_check lint= shapes=true, then one hydra_rewrite with several rules and expect='places=N tests' (accept=<code> takes the compiler's fix, repeat for nested places)\n\
- rename: hydra_exact once, then hydra_rename\n\
- is it right: hydra_check (compile and lint, placed), hydra_test target= (failures placed), hydra_features (every Cargo feature combination builds), hydra_mutants, then hydra_gate until GATE PASS\n\
- is it fast: hydra_path from=<bench> to=<hot fn>, hydra_allocs target= (what allocates on the way), hydra_bench save=/against= (results, change, noise)\n\
- hydra cannot do it: hydra_wish wanted= instead=\n\
Every tool takes repo= for another repository. Answers say exact (rust-analyzer) or by name.";

pub(crate) fn serve() -> std::process::ExitCode {
    // The project Claude Code opened, when it says; else where the server was started.
    let root = std::env::var_os("CLAUDE_PROJECT_DIR")
        .map(PathBuf::from)
        .or_else(|| std::env::current_dir().ok())
        .unwrap_or_else(|| PathBuf::from("."));
    let stdin = std::io::stdin().lock();
    let mut stdout = std::io::stdout().lock();
    for line in stdin.lines() {
        let Ok(line) = line else { break };
        if line.trim().is_empty() {
            continue;
        }
        let responses = handle_line(&line, &root);
        for response in responses {
            if writeln!(stdout, "{response}")
                .and_then(|()| stdout.flush())
                .is_err()
            {
                return std::process::ExitCode::from(1);
            }
        }
    }
    std::process::ExitCode::SUCCESS
}

/// The responses to one line: one per request it holds (a batch is an array), none for
/// notifications.
fn handle_line(line: &str, root: &Path) -> Vec<Value> {
    let Ok(message) = serde_json::from_str::<Value>(line) else {
        return vec![failure(&Value::Null, -32700, "parse error")];
    };
    match message {
        Value::Array(batch) => batch.iter().filter_map(|one| handle(one, root)).collect(),
        one @ (Value::Null
        | Value::Bool(_)
        | Value::Number(_)
        | Value::String(_)
        | Value::Object(_)) => handle(&one, root).into_iter().collect(),
    }
}

fn handle(message: &Value, root: &Path) -> Option<Value> {
    // A message without an id is a notification: nothing is sent back.
    let id = message.get("id")?.clone();
    let method = message.get("method").and_then(Value::as_str).unwrap_or("");
    let params = message.get("params").cloned().unwrap_or(Value::Null);
    let result = match method {
        "initialize" => initialize(&params),
        "ping" => json!({}),
        "tools/list" => json!({ "tools": tools() }),
        "tools/call" => call(&params, root),
        _ => return Some(failure(&id, -32601, &format!("method not found: {method}"))),
    };
    Some(json!({ "jsonrpc": "2.0", "id": id, "result": result }))
}

fn failure(id: &Value, code: i64, message: &str) -> Value {
    json!({ "jsonrpc": "2.0", "id": id, "error": { "code": code, "message": message } })
}

fn initialize(params: &Value) -> Value {
    let asked = params
        .get("protocolVersion")
        .and_then(Value::as_str)
        .unwrap_or("");
    let version = VERSIONS
        .iter()
        .find(|known| **known == asked)
        .copied()
        .unwrap_or("2025-06-18");
    json!({
        "protocolVersion": version,
        "capabilities": { "tools": {} },
        "serverInfo": { "name": "hydra", "version": env!("CARGO_PKG_VERSION") },
        "instructions": match stale() {
            Some(note) => format!("{note}\n\n{INSTRUCTIONS}"),
            None => INSTRUCTIONS.to_owned(),
        },
    })
}

/// One tool: name, what it is for, its arguments (name, JSON type, whether required, what it is).
struct Tool {
    name: &'static str,
    about: &'static str,
    args: &'static [(&'static str, &'static str, bool, &'static str)],
}

const TOOLS: [Tool; 26] = [
    Tool {
        name: "hydra_ctx",
        about: "Everything before changing one Rust item: exact span and read window, what it uses, who uses it, tests that reach it and the cargo test line; body=true adds the item's source, so no read is needed.",
        args: &[
            ("all", "boolean", false, "no limit on how much is listed"),
            (
                "body",
                "boolean",
                false,
                "also print the item's source (up to 150 lines; a larger one gives its read window)",
            ),
            (
                "path",
                "string",
                false,
                "only items in files under this path",
            ),
            (
                "kind",
                "string",
                false,
                "only items of this kind (fn, method, struct, enum, trait, impl, ...)",
            ),
            (
                "target",
                "string",
                true,
                "name, Owner::name, ~text, or path:line from compiler output",
            ),
        ],
    },
    Tool {
        name: "hydra_brief",
        about: "The change in progress: items the git diff touches, what outside it can break, one cargo test line for every test reaching it.",
        args: &[(
            "base",
            "string",
            false,
            "branch to compare against (default: main or master, else uncommitted work)",
        )],
    },
    Tool {
        name: "hydra_check",
        about: "Compile and lint problems with the gate's own lints, each placed in its item with the read window. Default: files you changed.",
        args: &[
            (
                "target",
                "string",
                false,
                "one item, as hydra_ctx names it: every problem inside it",
            ),
            (
                "all",
                "boolean",
                false,
                "no limit on how many problems are listed",
            ),
            (
                "base",
                "string",
                false,
                "the branch the change is against (default: main or master)",
            ),
            (
                "path",
                "string",
                false,
                "list every problem under this path instead (burn-down)",
            ),
            (
                "lint",
                "string",
                false,
                "only this lint, e.g. indexing_slicing",
            ),
            (
                "shapes",
                "boolean",
                false,
                "with lint: the lint's places grouped by the rewrite pattern of their code, most first, each with its at: — answer them all with one hydra_rewrite of several rules",
            ),
        ],
    },
    Tool {
        name: "hydra_edit",
        about: "Replace one Rust item (fn, method, struct, impl…) by name with new source, or with insert= add new items after or before it, or at the end of a file; parse-checked before writing, answers with the new span.",
        args: &[
            (
                "delete",
                "boolean",
                false,
                "remove the item, with its docs and attributes (source not needed)",
            ),
            (
                "target",
                "string",
                true,
                "name, Owner::name or path:line of exactly one item",
            ),
            (
                "source",
                "string",
                false,
                "the complete new text of the item, attributes and docs included",
            ),
            (
                "insert",
                "string",
                false,
                "after | before: add source as new items next to target, leaving it as it is; end: target is a file (src/a.rs) and source goes at its end; a file that does not exist yet is created",
            ),
        ],
    },
    Tool {
        name: "hydra_find",
        about: "Where items are defined: exact line spans and signatures.",
        args: &[
            ("all", "boolean", false, "no limit on how much is listed"),
            ("path", "string", false, "only files under this path"),
            (
                "query",
                "string",
                true,
                "name, Owner::name, or ~text (contains)",
            ),
            (
                "kind",
                "string",
                false,
                "fn, method, struct, enum, trait, impl, mod, const, static, type, macro, variant",
            ),
        ],
    },
    Tool {
        name: "hydra_refs",
        about: "Every use of a name, by line and column, with the item each use sits in.",
        args: &[
            ("all", "boolean", false, "no limit on how much is listed"),
            (
                "path",
                "string",
                false,
                "only uses in files under this path",
            ),
            ("kind", "string", false, "only items of this kind"),
            ("name", "string", true, "name or Owner::name"),
        ],
    },
    Tool {
        name: "hydra_outline",
        about: "Every item of a file or directory with its line span, nested.",
        args: &[
            ("all", "boolean", false, "no limit on how much is listed"),
            ("kind", "string", false, "only items of this kind"),
            (
                "path",
                "string",
                true,
                "file or directory, relative to the repository",
            ),
        ],
    },
    Tool {
        name: "hydra_grep",
        about: "Regex search with ripgrep's engine; every hit labelled with the item it sits in.",
        args: &[
            ("all", "boolean", false, "no limit on how much is listed"),
            (
                "pattern",
                "string",
                true,
                "regular expression (one with `()` is read as plain text)",
            ),
            ("literal", "boolean", false, "the pattern is plain text"),
            ("path", "string", false, "only under this path"),
        ],
    },
    Tool {
        name: "hydra_rename",
        about: "Type-exact rename of an item everywhere (needs hydra_exact); plans, or applies with apply=true.",
        args: &[
            ("item", "string", true, "name or Owner::name"),
            ("new_name", "string", true, "the new identifier"),
            (
                "apply",
                "boolean",
                false,
                "write the edits (default: only show the plan)",
            ),
            (
                "all",
                "boolean",
                false,
                "list every place, not the first six per file",
            ),
        ],
    },
    Tool {
        name: "hydra_rewrite",
        about: "One rule applied at every place it matches: `$v.get($i).unwrap() ==>> $v.get($i)?`. Placeholders match whole token trees and keep their text; in a rule that starts with a keyword (`fn`, `pub`, `for`, `let`, `impl`, …) they take token runs, the last one through the body (`pub fn $a() $b ==>> fn $a() $b`). `$$T` is a macro's own `$T`. Nothing is written unless every file still parses. Plans, or applies with apply=true: the compiler then checks the workspace, places it rejects are handed back grouped by its diagnosis (each kind with an at= for a follow-up rule), and the rest stay.",
        args: &[
            (
                "suggested",
                "string",
                false,
                "instead of rule: apply what clippy itself suggests for this lint (exact name), at every place it fires, compile-checked and handed back like a rule; e.g. wildcard_enum_match_arm, redundant_closure_for_method_calls",
            ),
            (
                "rule",
                "string",
                false,
                "<pattern> ==>> <replacement>, Rust tokens with $name placeholders",
            ),
            ("path", "string", false, "only under this file or directory"),
            (
                "at",
                "string",
                false,
                "only places starting on these lines, `src/a.rs:12,40 src/b.rs:7`: the at: line of a handed-back kind, as given",
            ),
            (
                "expect",
                "string",
                false,
                "what you expect, `places=N files=N left=N handed=N tests` (N, N..M, ..M, N..): checked before writing where the plan knows, else after (a miss puts every file back); all met, the answer is one line",
            ),
            (
                "repeat",
                "boolean",
                false,
                "plan again on the rewritten files while the rules find new places (nested ones like `i + 3 + j`), each pass compiled and tested like the first",
            ),
            (
                "accept",
                "string",
                false,
                "kinds whose compiler-suggested fix hydra writes instead of handing the place back: codes from a hand-back (`E0689 E0308`) or `all`; a place that still fails after its fix goes back",
            ),
            (
                "apply",
                "boolean",
                false,
                "write the rewrite, then let the compiler check every place (default: only show the plan)",
            ),
            (
                "restore",
                "boolean",
                false,
                "undo a rewrite that was interrupted before it finished",
            ),
        ],
    },
    Tool {
        name: "hydra_test",
        about: "Run exactly the tests that reach an item (target), or the change in progress (no target), and get each failure placed in its test with the assertion's own words: one line when all pass.",
        args: &[
            (
                "target",
                "string",
                false,
                "an item, as hydra_ctx names it; without it, the change in progress",
            ),
            (
                "base",
                "string",
                false,
                "the branch the change is against (default: main or master)",
            ),
        ],
    },
    Tool {
        name: "hydra_impact",
        about: "What a change to one item reaches: its users, their users, level by level, and the tests at the end of it; the blast radius of a signature change before making it.",
        args: &[
            ("target", "string", true, "the item, as hydra_ctx names it"),
            (
                "path",
                "string",
                false,
                "only items in files under this path",
            ),
            ("kind", "string", false, "only items of this kind"),
            ("all", "boolean", false, "no limit on how much is listed"),
        ],
    },
    Tool {
        name: "hydra_path",
        about: "The shortest chain of calls from one item to another, by name: from a benchmark or a test to the function it reaches, each step with its span.",
        args: &[
            (
                "from",
                "string",
                true,
                "where the chain starts (a bench fn, a test, an entry point)",
            ),
            ("to", "string", true, "the item it should reach"),
        ],
    },
    Tool {
        name: "hydra_features",
        about: "Builds every Cargo feature combination of each crate that has features — none, the default, each feature alone, all — one line each with the first errors placed. hydra_check and hydra_test build with every feature on; a path only one feature turns on is checked here.",
        args: &[(
            "test",
            "boolean",
            false,
            "run the tests of each combination too, not only build it",
        )],
    },
    Tool {
        name: "hydra_allocs",
        about: "The lines that allocate or copy (Vec::new, format!, clone, collect, to_string, Box::new, push …) in an item and in what it calls, by name, depth by depth: where to look on a hot path. A guide to read, not a profile.",
        args: &[
            ("target", "string", true, "the item, as hydra_ctx names it"),
            (
                "depth",
                "integer",
                false,
                "calls down to follow (default 2)",
            ),
        ],
    },
    Tool {
        name: "hydra_bench",
        about: "Runs the criterion benchmarks: one line per result with its time, its change against the last run (or a saved baseline) and criterion's verdict; results whose spread is over 5% are marked NOISY.",
        args: &[
            (
                "bench",
                "string",
                false,
                "one bench target (benches/<name>.rs)",
            ),
            (
                "filter",
                "string",
                false,
                "only benchmarks whose name contains this",
            ),
            ("save", "string", false, "save this run as a named baseline"),
            (
                "against",
                "string",
                false,
                "compare with this saved baseline",
            ),
        ],
    },
    Tool {
        name: "hydra_graph",
        about: "The crates of the workspace: their roles, their dependency edges and their sizes.",
        args: &[],
    },
    Tool {
        name: "hydra_map",
        about: "The public surface, one line per item: what a crate or directory offers, without reading it.",
        args: &[
            ("path", "string", false, "only files under this path"),
            (
                "grep",
                "string",
                false,
                "only items whose line contains this text",
            ),
        ],
    },
    Tool {
        name: "hydra_audit",
        about: "The gate's design rules (the Machine line, owned data in adapters and app), checked in milliseconds.",
        args: &[],
    },
    Tool {
        name: "hydra_mutants",
        about: "The gate's mutation step alone: changed code no test notices, each mutant placed in its item.",
        args: &[],
    },
    Tool {
        name: "hydra_count",
        about: "Changed lines against a branch, as the merge-request size rule counts them (no lock files, .sqlx or deleted files).",
        args: &[(
            "target",
            "string",
            true,
            "the branch the change merges into",
        )],
    },
    Tool {
        name: "hydra_split",
        about: "A proposal to cut the change into merge requests of 1,500 to 2,000 lines along its natural boundaries.",
        args: &[
            (
                "target",
                "string",
                true,
                "the branch the change merges into",
            ),
            ("files", "boolean", false, "list the files of each part"),
        ],
    },
    Tool {
        name: "hydra_wishes",
        about: "What Claude needed and hydra could not give, ranked by how often it came up: the list of tools to build next.",
        args: &[],
    },
    Tool {
        name: "hydra_wish",
        about: "Say what you needed from hydra and could not get (a question it cannot answer, an edit it cannot make, an answer that was too long or missed the point), and what you did instead. Wishes are ranked by how often they come up and become hydra's next tools; refused and empty answers are noted on their own.",
        args: &[
            (
                "wanted",
                "string",
                true,
                "what you wanted hydra to do, in one sentence",
            ),
            ("instead", "string", false, "what you did instead"),
        ],
    },
    Tool {
        name: "hydra_exact",
        about: "Resolve every reference with rust-analyzer (seconds), so later answers are type-exact.",
        args: &[],
    },
    Tool {
        name: "hydra_gate",
        about: "Run the repository's gate and report only the verdict and what failed; a verdict that still holds is answered from cache.",
        args: &[
            (
                "fix",
                "boolean",
                false,
                "let the gate apply clippy's mechanical fixes and format (default: report only)",
            ),
            (
                "fast",
                "boolean",
                false,
                "the inner-loop gate (policy, lint, tests) instead of the full one",
            ),
        ],
    },
];

fn tools() -> Vec<Value> {
    TOOLS
        .iter()
        .map(|tool| {
            let mut properties = serde_json::Map::new();
            let mut required = Vec::new();
            for (name, kind, needed, about) in tool.args {
                properties.insert(
                    (*name).to_owned(),
                    json!({ "type": kind, "description": about }),
                );
                if *needed {
                    required.push(json!(name));
                }
            }
            // Every tool but the wish works on a repository: the session's, or the one named.
            if tool.name != "hydra_wish" {
                properties.insert(
                    "repo".to_owned(),
                    json!({ "type": "string", "description": "the repository to work on, when it is not the session's folder (absolute, or relative to it)" }),
                );
            }
            json!({
                "name": tool.name,
                "description": tool.about,
                "inputSchema": { "type": "object", "properties": properties, "required": required },
            })
        })
        .collect()
}

// Lookups that found nothing, and refusals; not verdicts (an expectation that missed, a
// rewrite the compiler refused, a clean check), which are answers.
const LOOKUPS: [&str; 5] = [
    "hydra_find",
    "hydra_refs",
    "hydra_ctx",
    "hydra_outline",
    "hydra_grep",
];

fn call(params: &Value, root: &Path) -> Value {
    let name = params.get("name").and_then(Value::as_str).unwrap_or("");
    let args = params
        .get("arguments")
        .cloned()
        .unwrap_or_else(|| json!({}));
    let started = Instant::now();
    let outcome = known_arguments(name, &args).and_then(|()| run(name, &args, root, started));
    let outcome = outcome.map(|text| match stale() {
        Some(note) => format!("{text}\n{note}"),
        None => text,
    });
    // What Claude asked for and did not get feeds `hydra wishes`.
    if name != "hydra_wish" {
        match &outcome {
            Err(error) if !error.to_string().starts_with("nothing ") => {
                crate::wish::note(name, &asked(&args), &error.to_string(), true);
            }
            Ok(text) if LOOKUPS.contains(&name) && crate::wish::found_nothing(text) => {
                crate::wish::note(
                    name,
                    &asked(&args),
                    text.lines().next().unwrap_or(""),
                    false,
                );
            }
            Ok(_) | Err(_) => {}
        }
    }
    match outcome {
        Ok(text) => {
            json!({ "content": [{ "type": "text", "text": crate::with_tokens(&text) }], "isError": false })
        }
        Err(error) => {
            json!({ "content": [{ "type": "text", "text": error.to_string() }], "isError": true })
        }
    }
}

/// Set by the launcher when it serves an older build while the current one is being built.
const STALE: &str = "HYDRA_STALE";

/// The note an older build adds to every answer, so no one mistakes it for the current one.
fn stale() -> Option<&'static str> {
    std::env::var_os(STALE).map(|_| {
        "note: this hydra server is an older build than the kit's sources (a newer one is being built): restart the session for the current tools"
    })
}

/// Refuses an argument the tool does not take: an unknown one is a misunderstanding (or a
/// newer client than this build), and acting without it can do the opposite of what was meant.
fn known_arguments(name: &str, args: &Value) -> Result<()> {
    let Some(tool) = TOOLS.iter().find(|tool| tool.name == name) else {
        return Ok(()); // an unknown tool is refused by name later
    };
    let Some(given) = args.as_object() else {
        return Ok(());
    };
    let takes = |key: &str| key == "repo" || tool.args.iter().any(|(arg, ..)| *arg == key);
    let unknown: Vec<&str> = given
        .keys()
        .map(String::as_str)
        .filter(|key| !takes(key))
        .collect();
    if unknown.is_empty() {
        return Ok(());
    }
    let mut known: Vec<&str> = tool.args.iter().map(|(arg, ..)| *arg).collect();
    known.push("repo");
    Err(Error::usage(&format!(
        "nothing done: {name} takes no {} (it takes {}){}",
        unknown.join(", "),
        known.join(", "),
        if stale().is_some() {
            "; this server is an older build: restart the session for the current tools"
        } else {
            ""
        }
    )))
}

/// A call's arguments in one short line: long values (an item's new text) only by length.
fn asked(args: &Value) -> String {
    let Some(map) = args.as_object() else {
        return String::new();
    };
    map.iter()
        .map(|(key, value)| match value {
            Value::String(text) if text.chars().count() > 80 => {
                format!("{key}=<{} chars>", text.chars().count())
            }
            Value::String(text) => format!("{key}={text}"),
            other @ (Value::Null
            | Value::Bool(_)
            | Value::Number(_)
            | Value::Array(_)
            | Value::Object(_)) => {
                format!("{key}={other}")
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

/// The tools that report on the repository as a whole: blast radius, crates, surface, design
/// rules, mutation, change size, the wish list. `None` for a name that is none of them.
fn more(name: &str, args: &Value, repo: &Path, started: Instant) -> Option<Result<String>> {
    const MORE: [&str; 12] = [
        "hydra_features",
        "hydra_impact",
        "hydra_path",
        "hydra_allocs",
        "hydra_bench",
        "hydra_graph",
        "hydra_map",
        "hydra_audit",
        "hydra_mutants",
        "hydra_count",
        "hydra_split",
        "hydra_wishes",
    ];
    MORE.contains(&name)
        .then(|| whole_repository(name, args, repo, started))
}

fn whole_repository(name: &str, args: &Value, repo: &Path, started: Instant) -> Result<String> {
    match name {
        "hydra_features" => crate::features::run(repo, flag(args, "test"), started),
        "hydra_impact" => query::impact(repo, needed(args, "target")?, &options(args)?, started),
        "hydra_path" => {
            crate::perf::path(repo, needed(args, "from")?, needed(args, "to")?, started)
        }
        "hydra_allocs" => crate::perf::allocs(
            repo,
            needed(args, "target")?,
            args.get("depth")
                .and_then(Value::as_u64)
                .and_then(|depth| usize::try_from(depth).ok())
                .unwrap_or(2),
            started,
        ),
        "hydra_bench" => crate::perf::bench(
            repo,
            &crate::perf::BenchOptions {
                bench: text(args, "bench"),
                filter: text(args, "filter"),
                save: text(args, "save"),
                against: text(args, "against"),
            },
            started,
        ),
        "hydra_graph" => query::graph(
            repo,
            &query::Options {
                path: None,
                kind: None,
                budget: 0,
                depth: query::Options::DEFAULT_DEPTH,
            },
            started,
        ),
        "hydra_map" => Ok(crate::map::run(
            repo,
            &crate::map::Options {
                path: text(args, "path").map(str::to_owned),
                grep: text(args, "grep").map(str::to_owned),
                budget: 0,
            },
            started,
        )),
        "hydra_audit" => Ok(crate::audit::run(repo, started).text),
        "hydra_mutants" => {
            crate::gate::run(repo, crate::gate::Mode::Mutants, started).map(|report| report.text)
        }
        "hydra_count" => crate::count::run(needed(args, "target")?, repo, started),
        "hydra_split" => {
            crate::split::run(needed(args, "target")?, repo, flag(args, "files"), started)
        }
        "hydra_wishes" => crate::wish::report(),
        other => Err(Error::usage(&format!("unknown tool: {other}"))),
    }
}

/// The options of `hydra_rewrite`, for a rule and for `suggested` alike.
fn rewrite_options(args: &Value) -> crate::rewrite::Options<'_> {
    crate::rewrite::Options {
        path: text(args, "path"),
        at: text(args, "at"),
        expect: text(args, "expect"),
        accept: text(args, "accept"),
        repeat: flag(args, "repeat"),
        apply: flag(args, "apply"),
    }
}

fn text<'a>(args: &'a Value, key: &str) -> Option<&'a str> {
    args.get(key)
        .and_then(Value::as_str)
        .filter(|value| !value.is_empty())
}

fn needed<'a>(args: &'a Value, key: &str) -> Result<&'a str> {
    text(args, key).ok_or_else(|| Error::usage(&format!("{key} is required")))
}

fn flag(args: &Value, key: &str) -> bool {
    args.get(key).and_then(Value::as_bool).unwrap_or(false)
}

fn options(args: &Value) -> Result<query::Options> {
    let kind = text(args, "kind")
        .map(|kind| {
            crate::index::Kind::parse(kind)
                .ok_or_else(|| Error::usage(&format!("unknown kind {kind}")))
        })
        .transpose()?;
    Ok(query::Options {
        path: text(args, "path").map(str::to_owned),
        kind,
        budget: if flag(args, "all") {
            0
        } else {
            query::Options::DEFAULT_BUDGET
        },
        depth: query::Options::DEFAULT_DEPTH,
    })
}

/// The repository a call names (`repo=`), or the project's.
fn repo_of(args: &Value, root: &Path) -> Result<PathBuf> {
    match text(args, "repo") {
        Some(named) => {
            let named = root.join(named);
            if !named.is_dir() {
                return Err(Error::usage(&format!(
                    "repo: no directory at {}",
                    named.display()
                )));
            }
            Ok(named.canonicalize()?)
        }
        None => Ok(root.canonicalize()?),
    }
}

fn run(name: &str, args: &Value, root: &Path, started: Instant) -> Result<String> {
    let repo = repo_of(args, root)?;
    match name {
        "hydra_ctx" if flag(args, "body") => {
            crate::ctx::run_with_body(&repo, needed(args, "target")?, &options(args)?, started)
        }
        "hydra_ctx" => crate::ctx::run(&repo, needed(args, "target")?, &options(args)?, started),
        "hydra_brief" => crate::brief::run(&repo, text(args, "base"), started),
        "hydra_check" => {
            let focus = crate::check::Focus {
                target: text(args, "target").map(str::to_owned),
                path: text(args, "path").map(str::to_owned),
                lint: text(args, "lint").map(str::to_owned),
                budget: flag(args, "all").then_some(0),
                shapes: flag(args, "shapes"),
                new: false,
            };
            crate::check::run(&repo, text(args, "base"), &focus, started).map(|report| report.text)
        }
        "hydra_edit" if flag(args, "delete") => {
            crate::edit::delete(&repo, needed(args, "target")?, started)
        }
        "hydra_edit" => match text(args, "insert") {
            Some(at) => crate::edit::insert(
                &repo,
                needed(args, "target")?,
                crate::edit::Insert::parse(at)?,
                needed(args, "source")?,
                started,
            ),
            None => crate::edit::run(
                &repo,
                needed(args, "target")?,
                needed(args, "source")?,
                started,
            ),
        },
        "hydra_find" => query::find(&repo, needed(args, "query")?, &options(args)?, started),
        "hydra_refs" => query::refs(&repo, needed(args, "name")?, &options(args)?, started),
        "hydra_outline" => query::outline(&repo, needed(args, "path")?, &options(args)?, started),
        "hydra_grep" => {
            let options = crate::search::Options {
                path: text(args, "path").map(str::to_owned),
                ignore_case: false,
                rust_only: false,
                literal: flag(args, "literal"),
                budget: if flag(args, "all") {
                    0
                } else {
                    query::Options::DEFAULT_BUDGET
                },
            };
            crate::search::grep(&repo, needed(args, "pattern")?, &options, started)
        }
        "hydra_rename" => crate::rename::run(
            &repo,
            needed(args, "item")?,
            needed(args, "new_name")?,
            crate::rename::How {
                apply: flag(args, "apply"),
                all: flag(args, "all"),
            },
            started,
        ),
        "hydra_rewrite" if flag(args, "restore") => crate::rewrite::restore(&repo),
        "hydra_rewrite" if text(args, "suggested").is_some() => crate::rewrite::run_suggested(
            &repo,
            needed(args, "suggested")?,
            &rewrite_options(args),
            started,
        ),
        "hydra_rewrite" => crate::rewrite::run(
            &repo,
            needed(args, "rule")?,
            &rewrite_options(args),
            started,
        ),
        "hydra_exact" => crate::exact::build(&repo, started),
        "hydra_test" => crate::test::run(&repo, text(args, "target"), text(args, "base"), started),
        "hydra_wish" => crate::wish::wish(needed(args, "wanted")?, text(args, "instead")),
        "hydra_gate" => {
            let mode = if flag(args, "fast") {
                crate::gate::Mode::Fast
            } else {
                crate::gate::Mode::Full
            };
            crate::gate::run_fixing(&repo, mode, flag(args, "fix"), started)
                .map(|report| report.text)
        }
        other => more(other, args, &repo, started)
            .unwrap_or_else(|| Err(Error::usage(&format!("unknown tool: {other}")))),
    }
}

#[cfg(test)]
mod tests {
    use super::{TOOLS, handle_line};
    use serde_json::Value;

    fn one(line: &str, root: &std::path::Path) -> Value {
        let mut out = handle_line(line, root);
        assert_eq!(out.len(), 1, "{out:?}");
        out.remove(0)
    }

    /// Every argument a tool's code reads is in its schema: what is not listed cannot be found
    /// by Claude, and is refused as unknown.
    #[test]
    fn every_argument_read_is_declared() {
        let source = include_str!("mcp.rs");
        let body = source.split("fn run(name: &str").nth(1).unwrap_or("");
        let options = source
            .split("fn options(args")
            .nth(1)
            .and_then(|rest| rest.split("\n}\n").next())
            .unwrap_or("");
        let rewrite_options = source
            .split("fn rewrite_options(args")
            .nth(1)
            .and_then(|rest| rest.split("\n}\n").next())
            .unwrap_or("");
        let reads = |text: &str| -> Vec<String> {
            ["text(args, \"", "flag(args, \"", "needed(args, \""]
                .iter()
                .flat_map(|call| {
                    text.split(call)
                        .skip(1)
                        .filter_map(|rest| rest.split('"').next().map(str::to_owned))
                })
                .collect()
        };
        let mut checked = 0_usize;
        for arm in body.split("\n        \"hydra_").skip(1) {
            let name = format!("hydra_{}", arm.split('"').next().unwrap_or(""));
            let Some(tool) = TOOLS.iter().find(|tool| tool.name == name) else {
                continue;
            };
            let mut read = reads(arm);
            if arm.contains("&options(args)") {
                read.extend(reads(options));
            }
            if arm.contains("rewrite_options(args)") {
                read.extend(reads(rewrite_options));
            }
            for key in read {
                checked = checked.saturating_add(1);
                assert!(
                    key == "repo" || tool.args.iter().any(|(arg, ..)| *arg == key),
                    "{name} reads `{key}` but does not declare it"
                );
            }
        }
        assert!(
            checked > 30,
            "only {checked} arguments read: the source was not split as expected"
        );
    }

    #[test]
    fn an_argument_the_tool_does_not_take_is_refused_not_ignored() {
        let root = crate::testutil::temp_dir("mcp-unknown-arg");
        let call = |args: &str| {
            let line = format!(
                r#"{{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{{"name":"hydra_edit","arguments":{args}}}}}"#
            );
            one(&line, &root)
        };
        let refused = call(r#"{"target":"f","source":"fn f() {}","inser":"after"}"#);
        assert_eq!(refused["result"]["isError"], true);
        let text = refused["result"]["content"][0]["text"]
            .as_str()
            .unwrap_or("");
        assert!(
            text.starts_with(
                "nothing done: hydra_edit takes no inser (it takes delete, target, source, insert, repo)"
            ),
            "{text}"
        );
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn the_handshake_lists_and_notifications() {
        let root = crate::testutil::temp_dir("mcp-handshake");
        let init = one(
            r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-11-25","capabilities":{}}}"#,
            &root,
        );
        assert_eq!(init["result"]["protocolVersion"], "2025-11-25");
        assert_eq!(init["result"]["serverInfo"]["name"], "hydra");
        let odd = one(
            r#"{"jsonrpc":"2.0","id":2,"method":"initialize","params":{"protocolVersion":"1999-01-01"}}"#,
            &root,
        );
        assert_eq!(odd["result"]["protocolVersion"], "2025-06-18");
        assert_eq!(
            handle_line(
                r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#,
                &root
            )
            .len(),
            0
        );
        let list = one(r#"{"jsonrpc":"2.0","id":"x","method":"tools/list"}"#, &root);
        let tools = list["result"]["tools"].as_array().unwrap();
        assert_eq!(tools.len(), TOOLS.len());
        assert_eq!(tools[0]["inputSchema"]["required"][0], "target");
        let unknown = one(r#"{"jsonrpc":"2.0","id":3,"method":"nope"}"#, &root);
        assert_eq!(unknown["error"]["code"], -32601);
        let broken = one("not json", &root);
        assert_eq!(broken["error"]["code"], -32700);
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn a_call_answers_in_text_and_errors_are_marked() {
        let root = crate::testutil::temp_dir("mcp-call");
        std::fs::create_dir_all(root.join("src")).unwrap();
        std::fs::write(
            root.join("src/lib.rs"),
            "pub fn price() -> u8 {\n    1\n}\n",
        )
        .unwrap();
        let found = one(
            r#"{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"hydra_find","arguments":{"query":"price"}}}"#,
            &root,
        );
        let text = found["result"]["content"][0]["text"].as_str().unwrap();
        assert!(text.starts_with("src/lib.rs:1-3 pub fn price"), "{text}");
        assert_eq!(found["result"]["isError"], false);
        let missing = one(
            r#"{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"hydra_find","arguments":{}}}"#,
            &root,
        );
        assert_eq!(missing["result"]["isError"], true);
        let batch = handle_line(
            r#"[{"jsonrpc":"2.0","id":1,"method":"ping"},{"jsonrpc":"2.0","method":"x"},{"jsonrpc":"2.0","id":2,"method":"ping"}]"#,
            &root,
        );
        assert_eq!(batch.len(), 2);
        std::fs::remove_dir_all(&root).ok();
    }
}
