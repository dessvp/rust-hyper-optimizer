# hydra findings ledger

Every finding from a trial, where it came from, and what became of it. A trial is a fresh
Claude session that works on a real GitHub project through hydra alone and records a wish for
every gap; findings marked *self* came from this session's own trial runs. Status: **fixed**
(with a test), **open**, or **won't** (with the reason).

The aim, in one line: Claude decides what the code should mean; hydra finds, plans, applies,
checks and answers, at every place at once, in the fewest exact tokens. A finding is anything
that made Claude work out by hand what hydra could have computed, or that hydra got wrong.

## Round one: lint burn-downs on single crates (2026-11-21/22)

Projects: `mitsuhiko/similar`, `rust-lang/glob`, `tailhook/humantime` (*self*),
`rapidfuzz/strsim-rs`, `andreasots/base32` (fresh sessions).

| # | Project | Finding | Status |
|---|---|---|---|
| 1 | similar | A rewrite applied 144 places and left 16 compile errors (`saturating_add` on an ambiguous `{integer}`) | fixed: the compiler checks every applied rewrite; rejected places are handed back |
| 2 | similar | Rejected places came back one by one, the useful part of the message cut off | fixed: grouped by diagnosis with the compiler's help and an `at:` |
| 3 | similar | Naming `usize` moved the error to another line of the function: the whole rewrite was refused | fixed: errors are blamed by span, line, then enclosing function |
| 4 | similar | A workspace `[lints.cargo]` lint failed cargo before anything compiled | fixed: manifest lints after compiling count as compiled; tests run from the binaries |
| 5 | advisor | `RUSTFLAGS` replaced the project's own flags | fixed: hydra wraps rustc to cap lints |
| 6 | advisor | Two crates: a failing one could hide the other's errors | fixed: `--keep-going`, tested |
| 7 | advisor | A killed run left files rewritten with no record | fixed: journal + `--restore` |
| 8 | advisor | Printed lines went stale after a multi-line replacement | fixed: lines counted in the file as it is |
| 9 | advisor | A test failing before the rewrite was blamed on it | fixed: baseline of failing tests |
| 10 | humantime | Claude read every place to write rules | fixed: `check --shapes` |
| 11 | glob | One compile loop per rule | fixed: several rules per call, `--repeat` for nested places |
| 12 | glob | `1..` in `v[i + 1..]` read as `1` plus field accesses | fixed |
| 13 | glob | `idx == b.len() - 1` left alone although `==` binds more loosely | fixed: Rust's binding powers on both sides |
| 14 | advisor | The replacement's own precedence unchecked (`x - y * 2` → `x - y + y`) | fixed: parenthesised |
| 15 | similar | `?;` read as one unknown operator | fixed: longest known operator |
| 16 | similar | `--accept` reported a try that never happened; one fix cost another place | fixed: per-round lessons, fixes suspected before places |
| 17 | strsim | MCP served only the session's folder | fixed: `repo` on every tool, guarded |
| 18 | base32 | `shapes` without a path: "no problem in scope" for 79 places | fixed |
| 19 | base32 | Indexing shapes dropped the index | fixed |
| 20 | base32 | `ctx` found no caller of `self.method()` before `exact` | fixed |
| 21 | base32 | Doubled parentheses `usize::from(((x)))` | fixed |
| 22 | base32 | Wish count "asked 0 times" | fixed |
| 23 | base32 | MCP server did not connect in 30 s during a rebuild | fixed, then refined in round two (#29) |
| 24 | base32 | Check and gate lint lists did not add up | fixed |
| 25 | base32 | Gate showed `kani 0s` for steps that did not run | fixed: `none` |
| 26 | strsim | `$a + $b` matched a trait bound | fixed: never inside types, bounds, `where` |
| 27 | strsim | A bench broken before blocked every rewrite | fixed: baseline of compile errors, "no new compile errors" |
| 28 | strsim | `--lint` header and summary read as a contradiction | fixed |
| — | *self* | The after-edit hook repeated ~330 tokens of old problems | fixed: `check --new` |
| — | *self* | The launcher dated a build by its copy: a source edited mid-build ran stale | fixed |
| — | *self* | `mutants` passed silently with nothing to mutate | fixed: `mutants none(no domain crate)` |

## Round two: a workspace and error handling (2026-11-22)

Projects: `Peternator7/strum` (4-crate workspace), `chyh1990/yaml-rust` (unwraps into errors).

| # | Project | Finding | Status |
|---|---|---|---|
| 29 | both | A build served during a rebuild ignored `insert=` and replaced the item | fixed: unknown arguments refused; a stale build says so in every answer |
| 30 | *self* | `hydra_check` read `target`, `all`, `base` without declaring them | fixed: a test keeps reads and schema in step |
| 31 | strum | "tests pass" on a tree whose gate test build failed (lints capped) | fixed: count and build named |
| 32 | yaml-rust | `lint=panic` matched five other lints | fixed: exact names |
| 33 | strum | A `pub` after an attribute was "inside a larger expression" | fixed |
| 34 | strum | Rules matched inside `quote!` templates | fixed |
| 35 | yaml-rust | `$x.unwrap() ==>> $x?` left alone before `.len()` | fixed |
| 36 | strum | "left for you (5)" showed 3 | fixed |
| 37 | strum | No way to delete an item | fixed: `delete=true` |
| 38 | yaml-rust | Compiler hints `let _ =`, `unwrap().` relayed | fixed: dropped |
| 39 | yaml-rust | First after-edit check listed 195 old problems | fixed: baseline from touched items |
| 40 | yaml-rust | Hook fired after a plan-only rewrite, cut mid-line | fixed |
| 41 | strum | `hydra_test` on a test function: "nothing reaches it" | fixed: runs it |
| 42 | yaml-rust | Trait-dispatched methods had no callers or tests | fixed by name (no inherent method of that name) |
| 43 | strum | Item-level shapes were `$a` | fixed: keywords kept, whole items by their head |
| 44 | yaml-rust | MCP answers hinted `--budget 0` | fixed: `all=true` |
| 45 | strum | The gate's test step hid build errors behind warnings | fixed |
| 46 | strum | Tests that reach proc-macro code through a `#[derive]` in another crate | fixed: `#[derive(X)]` is a use of `X`, a `#[proc_macro_derive(X)]` function is used where `X` is; `snakify` went from no test to 47 in two crates |
| 47 | yaml-rust | By-name callers in a child module file attributed to the wrong file (iso8601) | won't: not reproducible on the current build, by name or exact (all 8 callers in `src/parsers.rs`); most likely the stale build of #29 |
| 51 | yaml-rust | "4 files outside rust-analyzer's workspace", "changed files not counted" read as noise | fixed: each says what it leaves out of the answer and what to do |
| 48 | glob | `repeat` and `at` do not combine | fixed: the `at` lines follow each pass into the file |
| 49 | yaml-rust | Gate `test ok(162)` against `hydra_test` 165 | fixed: `hydra_test` runs the gate's targets (no doc tests) and says so |
| 50 | *self* | `impact`, `graph`, `map`, `audit`, `mutants`, `count`, `split`, `wishes` were command-line only: a session on MCP could not reach them | fixed: 22 MCP tools, every one also on the command line |

## Round three: scale, async, structure (2026-11-22)

Projects chosen by the sessions: `RazrFalcon/xmlparser` (a rename, a signature change and a
193-line function split into nine, ending in `GATE PASS (ratchet: 102 lint problems left) · … ·
test ok(179)`), `apache/datafusion-sqlparser-rs` (78k lines, timing and precision at scale)
and `tokio-rs/mini-redis` (tasks, channels, timeouts and locks to the kit's async rules).

| # | Project | Finding | Status |
|---|---|---|---|
| 52 | textwrap | `adopt.sh` added a second `[lints.rust]` to a manifest that had one: `duplicate key` | fixed: the check's bracket expression could never match under POSIX grep; test added |
| 53 | xmlparser | ~170 tests written by `test!(name, …)` macros were invisible: `ctx` saw 2 of 179 | fixed: a test-writing macro call is the test it generates |
| 54 | xmlparser | The reach walk stopped at any item in test code, so a test helper (fn or macro) ended it | fixed: it stops at test entry points only |
| 55 | xmlparser | `skip_string` is seven calls from its tests; the walk went four | fixed: ten, the walk ending at entry points anyway (179 tests in 22 ms) |
| 56 | xmlparser | The test run line put `--test integration` after `--`, where cargo does not read it | fixed: test targets before `--`, module filters after |
| 57 | xmlparser | A type-exact rename missed a call inside a `macro_rules!` body (E0599) | fixed: whole-word mentions in macro bodies are renamed, counted apart |
| 58 | xmlparser | `hydra_edit` left `//` comment lines above an item twice when the new text restated them | fixed |
| 59 | xmlparser | "your changed items: 0 problems" above a compile error | fixed: the headline counts compile errors, and points at those outside the items |
| 60 | xmlparser | Files rust-analyzer did not load were counted, never named | fixed: the first three named |
| 61 | xmlparser | `hydra_exact` on a broken manifest said only "Generating SCIP start..." | fixed: rust-analyzer's error lines |
| 62 | xmlparser | `hydra_wish` refused `repo` | fixed |
| 63 | xmlparser | `hydra_impact` was not served | fixed in #50 (the session's server predated it) |
| 64 | sqlparser | Adoption left crates with their own `[lints]`: the kit's lints never applied (ratchet 11), arch failed | fixed in what can be: `adopt.sh` names each such crate and the owner's change; the change itself (it drops the project's own lints) stays the owner's. The trial's gate: `GATE FAIL · policy FAIL · arch ok · lint FAIL · test ok(1916)` |
| 65 | sqlparser | `check --shapes` took 14 to 26 s per call on 78k lines | fixed: the clippy answer is kept per tree fingerprint and arguments: 49.75 s cold, 0.30 s again |
| 66 | sqlparser | A 1,024-place shape printed ~1,000 `at:` lines (~10k tokens) | fixed: 40 lines per shape and a count; a one-word span shows its whole line |
| 67 | sqlparser | `23 places in 1 shapes` then `×12`: places on one line counted once | fixed |
| 68 | sqlparser | A trait method's users hidden by a free function of the same name in a test, and declared trait methods not followed | fixed: 1 user to 23, 7 tests to 1,623 |
| 69 | sqlparser | `cargo test -p fuzz` for a nested crate that is its own workspace | fixed: `--manifest-path fuzz/Cargo.toml` |
| 70 | sqlparser | "No indexing_slicing problem" for a lint that is off in those crates | fixed: the answer says which crates keep their own `[lints]` |
| 71 | sqlparser | `Keyword`, an enum written by the `define_keywords!` macro, is not indexed; `ctx` resolves a variant of the same name | fixed: a type a `macro_rules!` body names literally is an item ("written by macro_rules! define_keywords", 559 users), and a bare name means the type, not a same-named variant |
| 72 | sqlparser | `wildcard_enum_match_arm` (1,024 places) needs the variant list clippy itself suggests: no rule can express it | fixed: `hydra_rewrite suggested=<lint>` applies clippy's own suggestions at every place, through the same compile check, hand-back, expectations and tests as a rule. On sqlparser, `redundant_closure_for_method_calls`: `places=566 … handed=32 (534 kept), compiling, tests pass` in 123 s, the 32 being clippy's known false positive on higher-ranked closures |
| 73 | sqlparser | By name, `ParserError::ParserError(…)` listed the variant as a use where the enum is meant | fixed: a name that is a type and a variant is the type among uses |
| 74 | mini-redis | A test that never returns held `hydra_gate` for 30 minutes with no answer | fixed: the gate runs in its own process group with a deadline (20 minutes, `HYDRA_GATE_MINUTES`), and the answer names what was still running |
| 75 | *self* | hydra's own run of test binaries could not start a proc-macro crate's (no `libstd` on the library path) | fixed: the library path cargo would set |
| 76 | mini-redis | By name, a free `fn run` was "used" by every `.run()` method call and by other modules' own `run` | fixed: the index marks method-call uses; a free function counts only path calls, and a file that defines its own function of that name keeps its calls (server::run: 6 users, 2 wrong, to 5 exact; tests 1 to 14) |
| 77 | mini-redis | By name, `Db::new` was "used" by `StreamMap::new()` in an item that names `Db` elsewhere | fixed: a use qualified by a type (`Q::name`) is marked and recorded as `Q::name` too; it counts for `T::name` only where `T` qualifies it. By name `Db::new` now matches the exact answer: 1 user, 13 tests (23 doubtful uses gone) |
| 78 | mini-redis | `use` declarations were not items: `ctx path:line` on a `pub use` failed, `edit` could not take one | fixed: `use` is an item kind (listed by `outline kind=use`, never a call target; its names stay imports) |
| 79 | mini-redis | After edits, an exact answer left out every changed file: "used by (exact): nothing in the workspace, 13 changed files not counted" | fixed: changed and unloaded files answer by name, each such line marked `· by name` |
| 80 | mini-redis | The exact test walk also stopped at any test helper: `Shutdown::recv` and `Db::new` "owed" a test that 13 reach | fixed: it stops at test entry points only (13 tests each) |
| 81 | mini-redis | A rule on the last `use` before a documented item was refused: the doc comment's `#` read as an operator | fixed: `#` starts an attribute, a boundary |
| 82 | mini-redis | `JoinHandle<()> ==>> JoinSet<()>` found no place in signatures: generics read as comparisons, types excluded | fixed: a rule with no expression operator is a type or path rule, applied in types too, without precedence checks |
| 83 | mini-redis | `hydra_test` "0 passed, 0 failed" read like a result | fixed: "no test ran: the selection matched nothing" |
| 84 | mini-redis | `hydra_test` without a target left out the tests the change itself edited | fixed: an edited test function is always run |
| 85 | mini-redis | A long expression got an `item: … { … }` shape | fixed: only a span that starts like an item is shown as one |
| 86 | mini-redis | A refusal blamed the rewrite for an error in a crate that depends on code broken before | fixed in the words: the answer says such errors could not be compared, and to fix the old ones first |
| 87 | mini-redis | No view of a `select!`'s arms and their futures | fixed: `ctx` lists each `select!` arm by arm, with tokio's documented cancel safety of its future; a workspace future is judged by what its body awaits (`read_frame`: "cancel safe (its body awaits only read_buf)", the trial's own hand check) |
| 88 | mini-redis | The trial's full gate: `GATE FAIL · … · test ok(20) · deny FAIL` on RUSTSEC-2026-0258 (h2 behind the optional `otel` feature) | won't: the owner's dependency decision; the fast gate passes |

## Round four: new code, a trait change, macro-heavy code (2026-11-22)

Projects: a new kit library (a rate-limited job queue, from the scaffold), `thejpster/rust-measurements`
(a trait with 25 impls), `rust-num/num-integer` (impls and tests written by `macro_rules!`). All three
ended `GATE PASS`. One `hydra_rewrite` changed the 15 overriding impls of the split trait method in one
call, and an 8-rule rewrite changed a macro and its 6 invocations.

| # | Project | Finding | Status |
|---|---|---|---|
| 89 | measurements, num-integer | Exact answers are blind inside `macro_rules!` bodies and the tests they write: "used by (exact): nothing in the workspace" for a method the `implement_display!` macro and 6 tests call; "tests that reach it (exact): none … it owes one" for one 12 generated tests call | fixed: uses inside `macro_rules!` bodies (and in changed or unloaded files) join the exact answer by name, marked `· by name, in a macro`, and the exact test walk hands over to the by-name walk there. num-integer `IterBinomial::new`: "nothing" → 2 users, 2 tests; measurements `get_appropriate_units`: "nothing" → 5 users, 3 tests |
| 90 | measurements | `find kind=impl Measurement`: 0 items for a trait with 25 impls | fixed: `find` matches an `impl Trait for Type` by its trait (`find Measurement --kind impl`: 0 → 26) |
| 91 | measurements | `refs Measurement::get_appropriate_units`: "1 definitions" where 15 impls override it | fixed: `refs Trait::method` counts the impls that define it: `16 (1 + 15 in impls) definitions` |
| 92 | measurements | `ctx … all=true` still ended "· 16 more" | fixed: `all=true` lifts every list limit in `ctx` |
| 93 | measurements | `hydra_test` failed to build the tests on lints the project had before ("37 errors", "0 passed") right after a rewrite whose tests passed with lints capped | fixed: `hydra_test` builds with lints capped, as rewrite's test run does, and says so; the gate judges the lints. Replayed at the adoption commit: 0 passed → 6 passed |
| 94 | measurements | A rule `pub fn $a() $b` matched 0 places and said no more | fixed: a rule that starts with a statement or item keyword (`fn`, `pub`, `for`, `let`, `impl`, …) binds runs of tokens, the last hole running through the body; and a `{…}` block is an operand of its own |
| 95 | measurements | After an edit, "your changed items: 0 problems" was followed by ~2,000 tokens of problems that were there before | fixed: outside the changed items, the changed files' problems are one line of counts per lint, with the `path=` that lists them |
| 96 | measurements | A `hydra_edit` of a documented item duplicated its first doc lines: the replaced span started below them | fixed in the guard: the span was right on replay (head at the first `///`), and an edit whose text restates doc, comment or attribute lines just above the replaced span now takes them in, so they are never left twice |
| 97 | jobq | `impact` with `path:line` or `module::fn` found no item; by bare name it merged two modules' `transition` | fixed: `impact` resolves as `ctx` does (`path:line`, `file.rs:name`, `module::name` by the file's module path); several matches are named and taken together |
| 98 | jobq | `impact`/`ctx` left out the bench and fuzz targets that use an item | fixed: a bench or fuzz target counts as naming a type when it calls a same-file fixture returning it (`bench_pop` through `queue()`), and a top-level macro invocation (`fuzz_target!`, `criterion_group!`) is an item holding its uses |
| 99 | jobq | `map` listed the scaffold's example copies under `docs/` as live code | fixed: the kit's reference copy is left out by path components, relative paths included |
| 100 | jobq | `check` printed "help: try" with clippy's suggestion text missing (`or_fun_call`) | fixed: a long or multi-line suggestion is shown cut short (`→ \`or_insert_with(|| KeySlot {…\``) instead of dropped; `suggested=` with nothing to apply says at how many places the lint fires and why none qualifies |
| 101 | jobq | After an edit: "1 lint problems were already there" for a problem in a brand-new item | fixed in the words: "the last check already listed", which is what the delta means; `hydra_check` lists all |
| 102 | jobq | `insert=before/after` added blank lines around one-line `mod` items | fixed: a one-line item inserted next to a one-line item joins its block without blank lines |
| 103 | num-integer | Items a macro writes for many types (`impl Integer for $T`, `mod $test_mod`, tests) are not found by `find`, `ctx`, `outline` or `rename` | fixed for what a `macro_rules!` writes: each arm that reads as items, `$name` standing for a name, is indexed with the macro's places (`method $T::div_floor`, `mod $test_mod [test]`, its `#[test]` fns), marked written by the macro; a macro's ctx lists its invocations and the tests it writes |
| 104 | num-integer | `outline` showed `test_roots!(i8, u8)` as "fn i8 [test]"; invocations in `src/lib.rs` were missing | won't: a test-writing macro call is recorded as the test it writes, named by its first argument, which is also its `cargo test` filter (`i8::sqrt`); `src/lib.rs` invocations are items now (98) |
| 105 | num-integer | `ctx path:line` inside a macro answered the whole 404-line macro instead of the fn written there | fixed: `ctx path:line` inside a macro answers the item written there (`src/lib.rs:659` → `fn test_div_mod_floor [test]`) |
| 106 | num-integer | A rename rewrote English words in doc prose ("binomial coefficients"); a type-exact rename also renamed unrelated test fns of the same name | fixed: in doc comments only code mentions are renamed (fenced doc tests, backticks, `[links]`, calls), prose keeps its words; in macro bodies a `fn name` that defines another function is left alone |
| 107 | num-integer | A rename plan was cut with "…" and had no way to see it all | fixed: `all=true` (`--all`) lists every place; a cut list says so |
| 108 | num-integer | `check path=.`: "no deprecated problem under ." where there are 210 | fixed: `.`, `./` and an absolute path inside the repository mean what the index means |
| 109 | num-integer, sqlparser | Shapes `×210 $a`: a shape that is only a hole cannot be used as a rule | fixed: a place that is one operand whole is shaped by its names, a one-name span widened to its path and arguments: num-integer `deprecated` 80 places, `×72 $a` → 6 rules-ready shapes (`$$T::max_value()` ×48, `Self::min_value()` ×24, `core::u64::MAX` ×3 …) |
| 110 | num-integer | `i8::max_value() ==>> i8::MAX` "left for you: matched inside a larger expression": a path cannot change what an expression means | fixed: a pattern with a call (`name(…)`) is an expression, not a type, so a method, range or comparison after it no longer looks like a path going on |
| 111 | num-integer | An unbound `$U` in a replacement was written out as text; `$$` was undocumented | fixed: an unbound `$U` in a replacement is refused with the fix; `$$T` is the text `$T` in patterns and replacements |
| 112 | num-integer | Statement and item patterns (`for`, `fn`) matched nothing inside macro bodies, while expressions there do | fixed with 94 (the same rule shapes, inside macro bodies too) |
| 113 | num-integer | The gate said "lint FAIL" with 60 lint lines where the cause was E0554 (`#![feature]` on stable) | fixed: the gate's answer starts with the compile errors, placed, when there are any (`the code does not compile (n errors): the lint step stops here`) |
| 114 | num-integer | `check` kept answering a stale `--locked` error after `Cargo.lock` changed | fixed: the clippy cache key also holds `Cargo.lock`, the toolchain file and `.cargo/config.toml`, which the tree may not track |
| 115 | measurements | `gate fix=true`: clippy's own fix raised `neg_cmp_op_on_partial_ord` from 2 to 36 (the total fell 733 to 212) | won't: clippy's own `--fix` (bool_assert_comparison) wrote the new `neg_cmp_op_on_partial_ord` places; the gate's auto-fix is the owner's policy, and the count still fell 733 → 212 |

### Round four, replayed against the recorded answers

`tools/hydra/replay.sh <build> [baseline]` asks every recorded question again (the trials'
repositories, plan-only) and prints the counts beside what was measured. Its first run caught
regressions the unit tests did not.

| # | Project | Finding | Status |
|---|---|---|---|
| 116 | *self* (xmlparser, measurements) | Indexing `macro_rules!` bodies made a written `#[test] fn $name` an entry point that ended the walk: xmlparser `parse_next_impl` 179 tests → 3, measurements 8 → 3 | fixed: an item a macro writes under a placeholder name stands for its macro, whose invocations are the tests (179 and 8 again) |
| 117 | *self* (num-integer) | The rename's new skip of `fn name` in macro bodies dropped the impl methods (25 places → 23) | fixed: only a free fn written there is another item (25 again) |
| 118 | *self* | Statement rules bound across a match arm (`return Ok(x, _ => return b)`) and lost precedence (`a + b.len()`) | fixed: a loose hole ends at a top-level `,` or `=>`, and a text with its own operator next to a postfix or an operator is parenthesised; tested |
| 119 | *self* | `ctx all=true` could leave the next answer of the resident server unlimited | fixed: the limit is set back when each answer ends |
| 120 | *self* | Tests reached partly by name were labelled exact; `impact` listed fixtures and bench groups as tests | fixed: `exact + by name`; benches and fuzz targets listed apart |
| 121 | *self* (num-integer) | Replay of 113: the E0554 lines were shown, the headline still "lint: 463 problem(s)" | fixed: the headline says the code does not compile and the counts are partial |

## Round seven: a CLI feature, performance hardening, an engine written from nothing (2026-11-22)

tealdeer (`--original`, issue #367; tests pass, the gate's doc-test step failed on a binary-only
crate before any change), an order-book matching engine scaffolded with `--kind engine`
(GATE PASS with kani, fuzz and 56/56 mutants caught; about 39 of 45 items passed check first
time), unicode-segmentation (four scripts 4–8% faster, Hindi 9% slower; property tests found
three real panics, now fixed; GATE PASS).

The round ended in consolidation: the fixes of rounds five to seven had grown case by case, so
three causes were taken up at the root (213–215) and their special cases deleted.

| # | Project | Finding | Status |
|---|---|---|---|
| 193 | orderbook | `edit` replacing a struct with a multi-line attribute (`#[nutype(…)]`, `#[command(\n…\n)]`) left the old attribute above the new text and said "replaced": E0255, E0119 | fixed: an item's head comes from the parser's attribute spans (doc comments are attributes), multi-line ones whole, brackets inside strings no matter; index format 7; tested |
| 194 | tealdeer, orderbook | `ctx` gives a read window but no source, so every item was read again by hand | fixed: `body=true` (`--body`) adds the item's numbered source, docs and attributes included, up to 150 lines; a larger item keeps its window |
| 195 | tealdeer | The gate's doc-test step fails on a binary-only crate (`cargo test --doc`: no library) | fixed in the kit: doc tests run only when a library, rlib or proc-macro target exists; reaches projects by the updater |
| 196 | tealdeer | A test build stopped by 56 deny-level `unreachable_pub` errors said only "test FAIL" | fixed: the gate's summary names the lints the manifest denies that stopped the build and the call that fixes them (`hydra_rewrite suggested=unreachable_pub`) |
| 197 | tealdeer | Bare `test` ran 4 tests picked from the diff and said "4 passed" while the suite did not build | fixed: it says it ran the tests the change reaches; `target=all` runs the whole suite and the doc tests where there is a library; `target=a,b` takes several |
| 198 | tealdeer | `features` called a crate's deliberate refusal (`compile_error!` without a TLS backend) four failures | fixed: a combination whose build stops on the crate's own `compile_error!` (as the compiler reports it) is "refused by design: at least one of the features … must be enabled (src/main.rs:26)": 0 fail, 4 refused; features come from cargo metadata |
| 199 | tealdeer | `rewrite` left a 130-column line to reflow by hand | fixed: an applied rewrite formats the files it wrote (rustfmt, the crate's edition, the project's rustfmt.toml) and says the printed lines are numbered as before |
| 200 | tealdeer, orderbook | `map`, `count`, `edit`, `test`, `gate` answers carried no `~tokens` | fixed: every answer, command line and MCP, ends with its token cost |
| 201 | orderbook | `edit` would not take `impl OrderId` as a name | fixed: `impl Type` and `impl Trait for Type` name an impl block, in ctx, edit and everything that resolves |
| 202 | orderbook | An empty `--insert` was accepted ("inserted 0 lines … now lines 22-21") | fixed: refused, with what to pass |
| 203 | orderbook | `bench --save` failed: `Unrecognized option: 'save-baseline'` (the app binary's libtest harness) | fixed: bench builds bench targets only |
| 204 | orderbook | `count` failed in a repository with no commit | fixed: "no commit yet, so all of it is new: 2422 lines of Rust in 8 files" |
| 205 | orderbook | `new-project.sh --help` did not list `worker` or `engine` | fixed in the kit: the help prints every kind |
| 206 | tealdeer | `check` listed an untouched item under "your changed items" (the change is counted against the branch's base, commits included) | open: say the base in the label |
| 207 | orderbook | A stale `path:line` (after an edit moved the item) silently resolves to whatever is there now | open |
| 208 | orderbook | `ctx run` listed `transition` among its uses (by name) | open |
| 209 | orderbook | Mutants says every survivor is a missing test, also for an equivalent mutant (`|` for `^` on disjoint bits) | open |
| 210 | tealdeer | No field- or line-range edit: one struct field meant replacing the whole item | fixed: `edit path.rs:12-14 <text>` replaces those lines, written only when the file still parses, and says which item they sat in; tested |
| 211 | unicode-segmentation | The gate's auto-fix normalised a string literal's Unicode (e + combining accent → é) and broke a test on untouched code | fixed in the kit: fixes that change behaviour (`unicode_not_nfc`) are never auto-applied by the gate (still reported and counted), nor by `rewrite --suggested` |
| 212 | unicode-segmentation | `mutants ok(no change)` after three commits made on master itself | fixed in the kit: on the default branch the commits are counted against its upstream; when nothing is mutated the step says `none(no change against …)`, never ok; timed-out mutants are named |
| 213 | *self* (rounds 5–7) | An answer printed a zero, "none", "N passed" or "ok" from a source that could not see everything (`refs` on a field: "0 uses (exact)" while the file was being re-indexed) | fixed at the root for refs: each file reports which source answered (exact, by name, or none could search it), and a count with an unsearched file is "at least N", with which files and what can search them; test selection says when it ran a subset, the gate's mutants say none, not ok |
| 214 | *self* (rounds 5–7) | Structure re-derived from text in seven places (item heads by bracket counting, three copies of "the item a doc line belongs to", `Cargo.toml` parsed by hand for features, editions, criterion, libraries and the kit's metadata, `compile_error!` guards read from source) | fixed at the root: heads come from the parser's attribute spans, one lookup for lines above an item; a `meta` module reads `cargo metadata` once (cached by the manifests' contents) for every manifest fact; refusals are read from the compiler; audit reads `unsafe_code` attributes from the parser |
| 215 | *self* (rounds 5–7) | Semantics from name tables (`str::parse` → `from_str`, serde and borsh entry names, an iterator case, a generic-helper case) | fixed at the root: one structural rule — a method of an impl of a trait defined outside the workspace may be reached by whatever holds a value of its type (names it, or calls a function returning it); labelled by name, never exact; the table and the special cases are deleted; a workspace trait resolves exactly through the index's trait relations; tested |
| 216 | unicode-segmentation | Run lines mixed `--test a --test b -- module::`, which filters the integration targets and leaves the library's tests out: `test_graphemes` never ran | fixed: integration targets and library modules get lines of their own (`--test a --test b`, and `--lib -- module::`): 33 → 67 tests run |
| 217 | *self* | Uncertain clippy fixes (`Unspecified`) were kept on a successful compile alone | fixed: a suggestion clippy does not mark `MachineApplicable` is applied only with the tests that reach it run, and rolled back if they fail |
| 218 | *self* | `refs Store::x` also matched `SessionStore#x` (owner matched as a substring) | fixed: the owner is a whole symbol descriptor; tested |
| 219 | *self* | The updater copied the kit's working tree: a kit change still being written reached every project at its next session | fixed in the kit: projects take the kit as last committed; tested |

## Round six: unsafe code and features, a proc-macro feature, an async trait change (2026-11-22)

Three trials as background agents over the command line, plus this session's own lint burn-down
on the async trial's clone (75 problems to the 2 the kit's clippy.toml itself raises).
tower-sessions (async, `SessionStore::load` takes the caller's clock; GATE PASS after the
burn-down), typed-builder (`build_method(validate(…))`, GATE PASS), arrayvec (49 unsafe sites
documented, 4 made safe, a borsh-only build fixed; the kit's `unsafe_code = "forbid"` needs the
owner's exemption).

| # | Project | Finding | Status |
|---|---|---|---|
| 150 | tower-sessions (*self*) | `rewrite --suggested clippy::default_trait_access` applied none of 25: clippy marks `Id::default()` and `Arc::clone(&x)` `Unspecified`, `ok_or_else(|| …)` `HasPlaceholders` | fixed: a whole suggestion (no `/* … */`, `todo!`, `{ .. }`) is used whatever clippy marks it, since the rewrite compiles, tests and rolls back; 24 of 25 kept, the 6 that needed an import rolled back and said why; tested |
| 151 | tower-sessions (*self*) | `pub fn $f<$g>($a) -> Self { $b }` matched none of `with_name<N: Into<Cow<'static, str>>>`: a run stopped at the `,` inside the generics | fixed: a hole the rule puts between `<` and `>` takes the generics to their matching `>` (commas, nested `<…>`, `->` inside them); tested |
| 152 | tower-sessions (*self*) | `{ $b }` over a multi-line body left `{ ` at a line end and the `}` one space deeper | fixed: a hole whose text starts or ends with a line break drops the rule's spaces beside it; tested |
| 153 | tower-sessions (*self*) | `req1 ==>> first_request` deferred 27 of 30 places as "inside a larger expression" (`&req1`, `f(req1)`), so the rename never compiled | fixed: one name or literal for another stands alone in every operand place, and a word after `.` or `::` (a field, a path segment) is not matched; 60 places kept; tested |
| 154 | tower-sessions (*self*) | A name rule leaves inline format arguments (`format!("id={sid1}")`) unrenamed: a separate literal rule was needed | open |
| 155 | tower-sessions (*self*) | A postfix rule (`.expect("…") ==>> .map_err(|_| fmt::Error)?`) is refused as "inside a larger expression", though a postfix keeps its receiver | open |
| 156 | tower-sessions (*self*) | `check --path .` labelled its scope `under :`; with nothing changed, "75 elsewhere (not listed)" said no way to list them | fixed: "in the whole repository"; the footer adds `path=. lists them, lint=<name> shapes=true groups one lint into rules` |
| 157 | tower-sessions (*self*) | `return_self_not_must_use` shapes: 8 shapes of one item each, no rule (the fix is an attribute clippy does not suggest) | open |
| 158 | tower-sessions (async) | `adopt.sh` took the ratchet baseline (5) while the manifest did not parse; the real count was 75 | open |
| 159 | all three | No answer for a repository's size; the hooks block `wc` | fixed: `count .` answers the repository's size (`3750 lines of Rust in 14 files (1208 in tests, benches, examples and fuzz targets …)`), and `map` ends with it |
| 160 | tower-sessions, typed-builder | `count . <repo>`: "hydra: fatal: bad revision '....HEAD'" | fixed: `count .` is the size; a bad revision says `count takes a branch or commit to count a change against; count . gives the repository's size` |
| 161 | tower-sessions (async) | grep hits on `#[async_trait]` lines carry no enclosing item | open |
| 162 | tower-sessions (async) | `test` builds `cargo test -p <crate>` one package at a time; a crate that needs workspace feature unification fails to build (E0433) and the summary said "0 passed, 0 failed" | fixed: a `-p` run that does not build is run again across the workspace with the same filters and says so (`-p tower-sessions-memory-store alone did not build (it needs features only the workspace turns on)`: 0 → 4 tests); a failed build with no compiler message gives cargo's own words, never a silent 0 |
| 163 | tower-sessions (async) | ctx on a trait method has no "implemented by" section | fixed: an exact trait method lists `implemented by (exact, 3)`, from rust-analyzer's `impl#[Type][Trait]method()` symbols, a `mock!`-written impl named though it has no place; its users take in each impl's callers (5 → 9: `store.load(…)` on a `MemoryStore`), an impl's take in the trait's (`· through the trait (dyn or generic)`) |
| 164 | tower-sessions (async) | Exact `refs SessionStore::load` listed `self.inner.is_modified.load(atomic::Ordering::Acquire)`; its header says "refs load" | fixed: with an exact index refs answers from rust-analyzer's symbols (`refs SessionStore::load (exact): 10 uses in 9 items`), the trait method's implementations with it, no `AtomicBool::load`; a bare name takes the workspace's own symbols of that name |
| 165 | tower-sessions, typed-builder | Doc tests: ctx, refs and impact ignore them ("none within 10 steps — it owes one" for `Session::load`, which two doc tests call); test, gate and brief never count or run them apart (brief calls them "lines outside any item") | fixed: ctx lists the doc examples that call an item (by name: a method in code that names its type, a function called, not defined) with a `cargo test -p <crate> --doc -- <documented items>` line, and no longer says "it owes one" when they exist (`Session::load`: none → 4 doc tests); `hydra_test` runs `--doc` lines; brief counts an edited doc comment as its item's change, not "outside any item"; the gate's own doc-test count stays the gate's |
| 166 | tower-sessions (async) | ctx used-by for `SessionStore::load` gives 4 items, refs 11 | fixed: both exact and trait-aware, 9 items each |
| 167 | tower-sessions (async) | `SessionStore::load($s, $id)` matched 0 places; `$s.load($id)` matched `AtomicBool::load`: rewrite is not trait-aware | fixed: exact refs ends with `as rewrite places: --at '…'`, so a method rule (`$s.load($id, $n)`) takes exactly that method's calls (10 of 10, never `AtomicBool::load`); `--at` scopes a call chain by its method's line; an argument hole takes `&x`, `&mut x`, `*x`, `-x`, `!x` and a root path `::time::now()`, and a trailing `,` matches; a rule's opening hole still never starts at a prefix; tested |
| 168 | tower-sessions (async) | `test --target SessionStore::load` ran 4 tests, missing ones ctx says reach it | fixed: the trait-aware walk: 27 tests run |
| 169 | tower-sessions (async) | brief: "Session::is_modified ← load" under can-break (a name collision) and "MemoryStore::load · 0 users outside" although every dyn and generic call reaches it | fixed: brief's exact users are trait-aware, and the by-name collision is gone with them; "0 users outside" was right (the change edited every caller) |
| 170 | typed-builder (proc) | `refs build_method` (a field) said "0 uses in 0 items, 0 files; 0 definitions"; grep found 6 | fixed: exact refs finds fields by their symbols: 0 → 8 uses |
| 171 | typed-builder (proc) | ctx says "(by name, 57)" tests for every macro item while impact says "0 in tests" | fixed: the exact walk goes on by name from a holder rust-analyzer has no symbol for (the `#[proc_macro_derive]` entry): `BuildMethodSettings` none → 59 tests; impact says the same count when none are within its steps |
| 172 | typed-builder, arrayvec | map leads with the kit's example crates (docs/rust-kit/example) before the project's own | fixed: `map` leaves the kit's `docs/rust-kit` and `.claude` out unless `--path` asks for them |
| 173 | typed-builder (proc) | outline on a directory drops files | open |
| 174 | typed-builder (proc) | The exact walk does not follow `#[derive(TypedBuilder)]` to the macro's code: ctx BuildMethodSettings "none within 10 steps — it owes one" | fixed: a use on an item's attribute lines (`#[derive(TypedBuilder)]`) is that item's, and the walk continues by name past symbol-less holders: none → 59 tests |
| 175 | typed-builder (proc) | ctx BuildMethodSettings lists "uses: proc_macro2::TokenStream" | fixed: an import is no definition of what it names |
| 176 | typed-builder (proc) | ctx on a test lists `Foo tests.rs:9-12` and `Bar tests.rs:672-677`: name collisions | fixed: rust-analyzer gives every function-local `Foo` of a module one symbol; a symbol the item defines is its own, one defined at several places is not guessed, and a local item's users stay in its function (78 → 1); doc tests skip test code and local items |
| 177 | typed-builder (proc) | find misses derive-generated types and tags examples `[test]` | open |
| 178 | typed-builder (proc) | check attached "def FieldBuilderAttr::with" to an error the change made elsewhere | open |
| 179 | typed-builder (proc) | A derive attribute's errors are placed "outside any item" | fixed: an error on an attribute line is placed in its item |
| 180 | typed-builder (proc) | A `quote!` move error is placed at quote-1.0.47/src/lib.rs:723, not at the call | open |
| 181 | typed-builder (proc) | rewrite refuses an unbalanced fragment (a statement inside a body) | open |
| 182 | typed-builder (proc) | brief's counts disagree (68 and 59; "11 tests" for 2) | open |
| 183 | arrayvec (unsafe) | No cfg-feature awareness: ctx on a borsh-only fn said "rust-analyzer has no symbol for it" and "none within 10 steps" though tests/borsh.rs covers it; impact does not mark `write` as `cfg(feature="std")`; check and test cannot choose features; check said 0 compile errors while `--no-default-features --features borsh` did not build | fixed: `hydra_features` (`features [--test]`) builds every combination (none, default, each alone, all) of each crate with features, errors placed once each, and says when only benches/tests/examples fail: on arrayvec before the trial's fix it finds the broken borsh-only build (`src/array_string.rs:684 cannot find macro format`) and benches that need `std`; ctx marks `only with feature = "borsh"` and says rust-analyzer indexes the default features; a test only built with a feature gets it on its run line (`cargo test -p arrayvec --features borsh --test borsh -- …`: 6 tests run); trait entries for serde and borsh call sites, through generic helpers, find those tests (none → 3) |
| 184 | arrayvec (unsafe) | ctx on a doc-comment line: "nothing matches src/arrayvec.rs:1380 … or give path:line", though that was path:line | fixed: a line in the gap before an item (its docs, its attributes) names that item, not the impl around it (`src/arrayvec.rs:144` → `ArrayVec::is_full`); a container's own first line stays the container |
| 185 | arrayvec (unsafe) | The trait-impl `set_len`: "used by (exact): nothing in the workspace" though every `pop` and `truncate` calls it | fixed: an impl's method is used by the trait method's callers (`ArrayVecImpl::pop`, `truncate`, `push_unchecked` · through the trait): 0 → 3 users, none → 19 tests |
| 186 | arrayvec (unsafe) | bench does not cap lints as test does: "cargo bench failed: error: declaration of an unsafe method" | fixed: bench builds with lints capped as test does; libtest/bencher results (`test x ... bench: 24 ns/iter (+/- 1)`) are read too, with hydra keeping their `save=`/`against=` baselines (`+0.00% · within its spread`) |
| 187 | arrayvec (unsafe) | test with no target ran `-- char::` (2 tests) yet said "all targets, as the gate counts them" | fixed: the line says what ran: `the selected tests in every target, built with lints capped; doc tests are not run here`, never "all targets, as the gate counts them" |
| 188 | arrayvec (unsafe) | "check: 0 compile errors … 251 elsewhere" on a crate the gate cannot compile (`unsafe_code = "forbid"`) | fixed: a rustc lint the manifest sets to `deny` or `forbid` is a compile error in check, with why (`unsafe_code = "forbid" in the manifest: cargo build and the gate's test step stop on it`): arrayvec 0 → 49 compile errors, the gate's 202 in all |
| 189 | arrayvec (unsafe) | impact on `ArrayString::new` lists no benchmarks, yet every arraystring benchmark calls it | fixed: impact lists 6 benches (the trait-aware walk); a `benchmark_group!` call is not one of them |
| 190 | *self* (the map) | Fixes made one case at a time on top of two partial maps (hydra's syntax index, a thin slice of rust-analyzer's) gave answers that were wrong until each case was found; the user asked for one complete map instead | in progress, phase 1 done: the exact index keeps itself current (a stale or missing one rebuilds in the background, one at a time; the answer says so and never waits); it is built with every Cargo feature on (borsh-only symbols: 0 → 18); same-named local items are split per definition at ingest by Rust's own scoping (the function around each), replacing three query-time heuristics; trait relations are computed once per loaded index, same-named traits told apart by the trait's occurrence on the impl line; doc examples live in the code index (parsed once per file), not read per query. Phase 2: a resident rust-analyzer behind a local socket for callers, implementations, runnables and semantic replace (the spike: 0.2–4 ms per answer once warm, 3–20 s cold) |
| 191 | cpc (*self*) | A kit policy fix (BSL-1.0, a permissive licence) could never reach a project adopted before it: the updater refused policy by design, so every such project needed a hand-run edit and relock | fixed in the kit: the updater brings each policy file nobody edited (by the kit's git history, in the project's own Postgres form) to the kit's and relocks only a lock that held; edited files are kept and named; the session hook runs it, so projects follow the kit with no one running anything; 6 new update tests. cpc: GATE PASS with no hand step |
| 192 | cpc (*self*) | A new advisory with a compatible fix (`url`) failed `deny` until someone ran `cargo update -p url` | fixed: hydra's gate takes the updates cargo-deny names for its advisories (the full report, not the gate's first lines), once, then runs again and says what it updated |

## Round five: an error migration, performance work, and a re-run (2026-11-22)

Run as background agents over the command line (the app allowed no new sessions on that turn).
The re-run repeated round four's num-integer macro trial on a fresh clone: the four
hand-written items now answer right on every count (found, users, tests, runnable test line,
rename); the macro-written ones are found but not yet named by their types.

| # | Project | Finding | Status |
|---|---|---|---|
| 122 | num-integer (re-run) | `rename Average::average_floor` misses the blanket impl's method (`impl<I: Integer> Average for I`, average.rs:56): applied, it breaks the build | fixed: renaming a trait's method takes every impl's method of that trait and the calls resolved to them (`1 impls of the trait method included`); applied on a copy, 262 tests pass |
| 123 | num-integer (re-run) | A macro-written method is `$T::div_floor`; `ctx i8::div_floor` says "nothing matches" | fixed: `Type::name` finds the method a macro writes for `$T` when an invocation of that macro names the type; its users are not filtered by a `$T` owner no code spells (6 users, lib.rs:663 and the benches included) |
| 124 | num-integer (re-run) | `rename` says "0 items match" for test fns and refuses `path:line`, despite its own hint | fixed: rename finds its item as ctx does (`path:line`, `module::name`); a test is renamed when no code matches; an item a macro writes is refused with the way to do it (a rule on the macro's text) |
| 125 | num-integer (re-run) | `check` counts one place per macro expansion (210) where rewrite counts source places (39); the shape `$a()` ×42 is too vague for a rule | fixed: shapes count each source span once (41 places, rewrite's 39 plus two in a doc test), and a shape with no name (`$a()`) takes the operand's names (`<$$T>::min_value()`) |
| 126 | num-integer (re-run) | A rewrite said "compiling, tests pass" while it added 8 `incompatible_msrv` problems (`Self::MIN` on a 1.31 crate) | fixed: after an applied rewrite, clippy's problems at the rewritten places are said in one line (`1 clippy::incompatible_msrv (src/lib.rs:512)`), or that they are lint-clean |
| 127 | num-integer (re-run) | Places in bench files that never compile on stable were counted as kept | fixed: `4 of the kept places are in files that did not compile before (benches/average.rs): the compiler could not check them` |
| 128 | num-integer (re-run) | A multi-line replacement kept the rule's own indentation | fixed: a multi-line replacement is indented for its place, its lines kept relative to each other; tested |
| 129 | num-integer (re-run) | The command line has no `wish` | fixed: `hydra wish <what you wanted> [--instead <what you did>]` |
| 130 | num-integer (re-run) | The test line for `test_roots!(i8, u8)` is `-- i8`, where `--test roots -- i8:: u8::` selects exactly its tests; `ctx test_roots` counts 14 for 13 | fixed: the call of a macro that writes a test module (`mod $I { #[test] … }`) is an invocation, not a test named `i8`; tests only in integration files keep their `--test` target: `cargo test -p num-integer --test roots -- bit_size cbrt …` runs exactly the macro's 78 tests; tested |
| 131 | num-integer (re-run) | By-name users inside a test's local macro show as `macro check_binomial`, not the test that holds it | fixed: a `macro_rules!` defined in a function shows as that function (`fn test_binomial … by name, in a macro`) |
| 132 | tinyjson (perf) | By name, `ctx parse_string` listed `JsonParser::new` and `JsonValue::format` as uses, `impact` listed `parse_number` as a caller | won't: by name a method is a guess unless its type is named, and the answer says so; `hydra_exact` is the exact answer (the trial confirmed it) |
| 133 | tinyjson (perf) | Exact `ctx from_str`: "none … owes one" where tests reach it through `str::parse` | fixed: the exact walk also starts from the call-site name of a standard trait method (`str::parse` for `from_str`): none → 26 tests |
| 134 | tinyjson (perf) | `hydra edit <item> -` (standard input, as the usage says): "unknown option: -" | fixed: `-` is the standard input, not an option |
| 135 | tinyjson (perf) | `edit JsonParser` with text that had no docs dropped the struct's doc block (21 lines → 10) without a word | fixed: new text with no doc comment or attribute keeps the item's own, and the answer says so |
| 136 | tinyjson (perf) | `grep 'parse()'` read the text as a regular expression and matched `fn parse_true(` | fixed: `literal=true` (`-F`) searches plain text, and a pattern with `()` is read as plain text |
| 137 | tinyjson (perf) | `brief --base main` in a repository whose branch is `master`: "no merge base with main", nothing more | fixed: "no merge base with main: is it a branch here? the branches are: master" |
| 138 | tinyjson (perf) | `mutants none(no domain crate)` reads like a pass and tested nothing; a hand-made mutation survived all 48 tests | fixed in hydra's answer: the gate's summary adds that mutation testing checked no crate and why (the gate's own wording is the owner's) |
| 139 | tinyjson (perf) | Performance work had nothing from hydra: the call path from a bench to the hot function, allocation sites, a bench run that compares with a baseline and warns of noise | fixed: `hydra_path from= to=` (the chain of calls, by name: bench `parse` → `JsonParser::parse` → `parse_any` → `parse_string`), `hydra_allocs target= depth=` (the lines that allocate or copy, item by item, with a count by kind), `hydra_bench` (criterion's results one line each, their change and verdict, `NOISY` over a 5% spread, `save=`/`against=` baselines); a profile stays outside hydra |
| 140 | tinyjson (perf) | `check --new` totals jumped (82, 68, 67, 81) after a revert | won't: not reproduced; on the same clone an edit, its revert and a plain check all total 81, the edit's 3 new problems listed and gone after the revert; the trial's totals followed its own edits |
| 141 | cpc (errors) | `$t` in a type rule (`-> Result<$t, String>`) did not take a generic type (`Vec<Token>`) | fixed: in a type rule a hole takes a whole type, generics matched (`-> Result<$t, String>` takes `Vec<Token>`); `->` is type syntax; tested |
| 142 | cpc (errors) | `impact` answered by name even with a fresh exact index ("common names over-count") | fixed: `impact` walks exact users level by level when the start resolves; users with no symbol (impl blocks, macro calls) are kept and said not to be followed |
| 143 | cpc (errors) | `check` called errors in the `objc2` dependency "compile errors … in changed files"; an error inside std's `format!` was placed only at `alloc/src/macros.rs:116`, not at the call | fixed: a span inside std's or a dependency's macro is placed at the first call site in this repository (`format!` → `src/more.rs:3:5`) |
| 144 | cpc (errors) | `edit` cannot create a file: Write was needed for a new module's first lines | fixed: `insert=end` on a file that does not exist creates it, and says to declare its module |
| 145 | cpc (errors) | A macro invocation shows as `fn create_units!` | fixed: shown as `invocation create_units!` |
| 146 | cpc (errors) | After a `git mv`, the whole moved file counted as changed (657 problems "in changed files") | fixed: a file only moved (`R100`) is not a changed file |
| 147 | cpc (errors) | `audit: 0 problem(s)` with 646 lint problems open: audit checks the design rules, and did not say so | fixed: "audit 0 design-rule problem(s) … (the rules clippy cannot check; lints are hydra_check's)" |
| 148 | cpc (errors) | The gate's `deny FAIL` (licences, advisories) is dependency policy, not the change; nothing said whether a failing step fails on the base commit too | fixed in hydra's answer: the gate's summary says deny is about the dependencies, what can clear an advisory, and that deny.toml is the owner's; a run on the base commit is left to the owner |
| 149 | crafting-interpreters (errors) | `ctx`/`test`: "no test reaches Interpreter::interpret" where 49 do (the project has no library target; its tests are in the binary) | won't: not reproduced, the clone was removed; a binary-only project's tests sit in the binary and are walked like any others |

## Round eight: async, trait-heavy and workspace trials, then the oracle (2026-11-22)

backon (retry, async; GATE PASS), serde-xml-rs (error positions, issue #113; GATE PASS),
rust-phf (`get_index` returns `usize`, across 10 crates; GATE PASS). The trials found answers
that were labelled exact and were wrong; rather than fix them one by one, `hydra oracle` now
measures them: each sampled function's body is replaced by a panic in a copy of the
repository, the suite runs, then the commands hydra printed run on the same broken copy.

| # | Project | Finding | Status |
|---|---|---|---|
| 220 | backon | The background exact build failed for an hour (the project's toolchain has no rust-analyzer) while every answer said "being built" | fixed: a failed build records its reason with the tree it failed on; answers say "could not be built … (reason)" and it is not retried until the code changes; a toolchain without rust-analyzer builds through the kit's pinned one |
| 221 | serde-xml-rs | `RootReader::next`, called only through `Reader<R>`'s default methods: "none (exact) — it owes one" where 210 tests fail | fixed: SCIP symbols are read by their grammar in one module (`symbol.rs`); a generic trait (`` `Reader<R>` ``) links its impls; 30 tests and the crate's run line |
| 222 | serde-xml-rs | rstest fixtures (`fn text`) reached by no test | fixed: a test-code function with parameters and an attribute macro is a test its macro feeds; each parameter is a use (`SUPPLIED`) of the item of that name in the test's own module or imported into it; the oracle's wrong "none" answers went to 0 |
| 223 | tower-sessions | Tests written by `route_tests!(app)` (defined in tests/common/mod.rs) were not linked to `app`: a run line missed 12 failing tests, counts were short (24 of 36) | fixed: `macro_rules!` invocations are what their macro writes: a matcher (`macros.rs`) binds the invocation's tokens to the macro's arms over the whole index; an invocation of a macro that writes tests is those tests, run in its own target; code a macro writes lifts to its macro in both walks. Replaces the guess that a test-named macro's first argument names a test |
| 224 | backon | `trybuild_suite` compiles case files named in strings; no answer includes it | open: the rust-analyzer spike decides whether any static source can see it |
| 225 | rust-phf | `refs get_index` merges four same-named functions and says exact; `impact` misses `Map::get` (cfg variants of `get_entry`) | open: the rust-analyzer spike measures both |
| 226 | serde-xml-rs | `test --target` missed a method's own doc test and a doc test in an included `lib.md`; the gate's cache ignored `include_str!` files | open |
| 227 | all | Every command is listed three times (dispatcher, `ACT`, usage); each by-name walk had its own copy of the use filters | half: the walks read uses through one `query::uses_of`; the command lists remain |
| 228 | self | 0.2 ms slower refs after the symbol parser, from parsing every symbol twice | fixed: each method symbol read once; replay timings match the baseline |

Oracle, 8 repositories, 12 functions each, before these fixes: 2 wrong "none" (fixtures),
14 functions whose tests hydra's commands did not all run (tower-sessions, backon), 7 short
counts. After: serde-xml-rs 12/12 held; tower-sessions and backon are re-measured with the
spike.
