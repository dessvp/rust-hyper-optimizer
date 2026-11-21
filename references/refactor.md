# Refactoring and hardening existing code

`scripts/adopt.sh` installed the gate and started a lint ratchet at the current problem
count. From here the gate passes as long as the count never rises, so every step can be
merged, and nothing regresses between sessions.

## Order of work

0. **Commit the adoption, then the first formatting pass, as two commits of their own.**
   The first passing gate run applies clippy's mechanical fixes and formats every file;
   keeping that apart makes every later diff readable. Both are mechanical and larger
   than any review limit: when they go to review, each is one merge request, marked as
   mechanical (the allowed exception in `AGENTS.md`, "Merge requests").
1. **Pin behaviour before touching it.** If the code has few tests, add characterisation
   tests first: feed representative inputs through the public entry points and assert
   today's outputs. For anything performance-sensitive, record a criterion baseline:
   `cargo bench -- --save-baseline before`.
2. **Read the histogram** (`./gate.sh fast`). Burn it down in this order, one lint at a
   time (`GATE_LINT=<lint> ./gate.sh fast` lists just that one):
   1. compile errors and `[cargo]` findings (unused dependencies);
   2. `unsafe_code` — remove it, or quarantine it (`security.md`);
   3. panics: `unwrap_used`, `expect_used`, `panic`, `indexing_slicing`, `string_slice`.
      Each one becomes a typed error or a type that makes the failure impossible;
   4. numbers: `arithmetic_side_effects`, `as_conversions` and the `cast_*` family;
   5. bans: `disallowed_methods` / `disallowed_types` (unbounded channels, bare spawns,
      `std` locks, unchecked SQL);
   6. `missing_docs`, then the remaining pedantic lints.
3. **Introduce types as you go**, not in a big rewrite: when fixing a panic or a cast
   shows that a value has a rule (non-empty, positive, bounded), give it a newtype at the
   boundary where it enters, and let the compiler lead you to every use.
4. **Move code toward the boundaries**: pure logic into a `domain` crate with no I/O;
   handlers, SQL and clients into `adapters`; wiring into the binary. Once a crate is
   named `domain` the gate enforces its purity. Do it one module at a time, with the
   tests green after each move.
5. **Then optimise**, with the loop in `performance.md`: baseline, profile, one change,
   compare, keep or revert. Every optimisation gets a differential proptest against the
   previous implementation.

## Rules while the ratchet is active

- New and touched code is written to the full standard; the ratchet exists for what you
  have not reached yet, not as a budget.
- The count only goes down. Never run `./gate.sh baseline` again to make a failure
  disappear, and never add `#[allow]` or blanket `#[expect]` to shrink the number.
- Do not change behaviour and structure in the same step. A fix that changes observable
  behaviour gets its own test that states the new behaviour.
- Work sent to review follows the size rule in `AGENTS.md` ("Merge requests"): one lint,
  or one module's move, is the natural part. The merge requests are a chain, never
  parallel branches: each one lowers `.gate-baseline`, so two cut from the same commit
  conflict on that file.
- When the count reaches zero the ratchet file removes itself and the gate is strict.

## What to report

The count before and after, the lints eliminated, the benchmark numbers before and after
for any performance claim, and any behaviour change with the test that pins it.
