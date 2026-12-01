#!/usr/bin/env bash
# gate.sh — the single definition of done for this repository.
#
#   ./gate.sh            full gate: every check whose tool is installed
#   ./gate.sh arch       policy and design rules only, no build: answers in well under a second
#   ./gate.sh fast       inner loop: policy + lint + tests (SQL checked against a live database)
#   ./gate.sh mutants    policy, design rules, then only the mutation step (are the tests strong?)
#   ./gate.sh ci         full gate, read-only; a missing tool is a failure
#   ./gate.sh verified   exit 0 only if the tree is exactly what last passed the full gate
#   ./gate.sh fingerprint  print the checksum `verified` compares (sources, manifests, policy)
#   ./gate.sh coverage   line coverage of the tests, as a report: never a gate, never a stamp
#   ./gate.sh doctor     list the tools the gate uses and how to install them
#   ./gate.sh setup      install the missing tools, pinned, into ~/.cargo/gate-tools
#   ./gate.sh relock     owner only: accept a deliberate policy change
#   ./gate.sh baseline   owner only: start a lint ratchet for a codebase being adopted
#
#   GATE_LINT=<text>     show only lint problems containing <text> (all are still counted)
#   GATE_NO_FIX=1        report mechanical lint fixes instead of applying them
#   GATE_BASE=<branch>   the branch the mutation step diffs against (default: main, else master)
#   GATE_MUTANTS=all     mutate the whole of the pure crates, not only the changed code
#
# Output is compact on purpose: one line per problem, then one summary line.
# Works with bash 3.2 (macOS) and newer.
# Step functions run through bg() and cleanup through a trap, which shellcheck cannot follow.
# shellcheck disable=SC2329
set -u
cd "$(dirname "$0")" || exit 2
# No step may ever wait for keyboard input (an agent or CI would hang forever).
exec </dev/null

MODE="${1:-full}"
[ "${CI:-}" = "true" ] && [ "$MODE" = "full" ] && MODE=ci

# ── Pinned tool versions (part of the locked policy) ─────────────────────────
DENY_VERSION=0.20.2
SQLX_CLI_VERSION=0.9.1
FUZZ_VERSION=0.13.2
KANI_VERSION=0.68.0
MUTANTS_VERSION=27.1.0
MACHETE_VERSION=0.10.1
NEXTEST_VERSION=0.9.152
HACK_VERSION=0.6.46
SEMVER_CHECKS_VERSION=0.51.0
LLVM_COV_VERSION=0.9.2
# The feature powerset is checked up to this many features at once (all of them, for up to
# three features); every crate with features is checked this way.
FEATURE_DEPTH="${GATE_FEATURE_DEPTH:-3}"
# Kani proofs live in `mod proofs` under cfg(kani): ordinary tests never compile them, so a
# mutant there says nothing about the tests.
MUTANTS_EXCLUDE='\bproofs::'
MUTANTS_JOBS="${GATE_MUTANTS_JOBS:-4}"
# Fuzzing and Miri need nightly. A dated nightly keeps them reproducible and leaves your
# default toolchain alone. It is the same nightly Kani $KANI_VERSION installs.
NIGHTLY="${GATE_NIGHTLY:-nightly-2026-08-21}"
PG_IMAGE="${GATE_PG_IMAGE:-postgres:17-alpine}"
# The throwaway Postgres is capped: it lives in Docker's VM, outside any limit on this process.
PG_MEMORY="${GATE_PG_MEMORY:-1g}"
PG_CPUS="${GATE_PG_CPUS:-2}"
# The gate keeps its pinned tools in a directory of its own, ahead of everything else on
# PATH: it never replaces a tool you installed globally (another project may need a
# different sqlx-cli), and it does not depend on what happens to be installed.
TOOLS="${GATE_TOOLS:-$HOME/.cargo/gate-tools}"
PATH="$TOOLS/bin:$PATH"
export PATH
FUZZ_SECONDS="${GATE_FUZZ_SECONDS:-10}"

# Lints relaxed for tests, benches and examples only. Library and binary code is always
# checked against the workspace lints exactly as written in Cargo.toml.
RELAXED_IN_TESTS="clippy::unwrap_used clippy::expect_used clippy::panic clippy::unreachable
clippy::indexing_slicing clippy::string_slice clippy::arithmetic_side_effects
clippy::as_conversions clippy::cast_possible_truncation clippy::cast_sign_loss
clippy::cast_precision_loss clippy::cast_lossless clippy::panic_in_result_fn
clippy::unwrap_in_result clippy::let_underscore_must_use clippy::float_cmp
clippy::missing_panics_doc clippy::too_many_lines missing_docs"

# The pure crate may not depend on any of these (I/O, runtimes, logging, randomness).
DOMAIN_DENY='^(tokio|async-std|smol|axum|tonic|hyper|reqwest|tower|tower-http|sqlx|diesel|rustls|tracing|log|metrics|rand|getrandom|anyhow|eyre)$'
# Library crates return typed errors; only binaries may use these.
LIB_DENY='^(anyhow|eyre|color-eyre)$'
# Crates allowed to carry their own [lints] table (generated code, a quarantined unsafe
# crate). Space separated package names. Empty by default.
LINT_EXEMPT=""

POLICY_FILES="clippy.toml deny.toml rust-toolchain.toml rustfmt.toml .cargo/config.toml gate.sh
.claude/settings.json .claude/hooks/rust-guard.sh .githooks/pre-push"

TMP="$(mktemp -d "${TMPDIR:-/tmp}/gate.XXXXXX")" || exit 2
PG_CID=""
SUMMARY=""
FAILED=""
RATCHET=""
BLOCKED=""
STOP=0
# Holds the process id of the gate run in progress in this checkout, if any.
RUN_LOCK=".gate-run"

cleanup() {
    [ -n "$PG_CID" ] && docker stop -t 1 "$PG_CID" >/dev/null 2>&1
    [ "$(cat "$RUN_LOCK" 2>/dev/null)" = "$$" ] && rm -f "$RUN_LOCK"
    rm -rf "${TMP:?}"
}
trap cleanup EXIT
# Run the cleanup when interrupted or timed out as well, so no database is left behind.
trap 'exit 130' INT TERM HUP

have() { command -v "$1" >/dev/null 2>&1; }
# sqlx-cli must match the sqlx crate's minor version or its query data is unusable.
have_sqlx() { sqlx --version 2>/dev/null | grep -q "sqlx-cli ${SQLX_CLI_VERSION%.*}\."; }
ok() { SUMMARY="$SUMMARY · $1"; }
fail() { SUMMARY="$SUMMARY · $1 FAIL"; FAILED="$FAILED $1"; }
# A missing tool is reported, never silently passed; in CI it fails the gate.
skip() {
    if [ "$MODE" = "ci" ]; then
        echo "── $1: required tool missing in CI: $2"
        fail "$1"
    else
        SUMMARY="$SUMMARY · $1 SKIPPED($2)"
    fi
}
section() { echo "── $1 ──"; }

# Steps that do not depend on each other run side by side and are merged afterwards in a
# fixed order, so the output and the summary line read exactly as if they had run in turn.
# A background step works in a subshell of its own, so its results are written to files.
BG_NAMES=""
bg() { # bg <name> <step function>
    local name="$1" fn="$2"
    BG_NAMES="$BG_NAMES $name"
    # The step's own SUMMARY and FAILED are meant to stay in this subshell; they travel by file.
    # shellcheck disable=SC2030
    (
        began=$SECONDS
        SUMMARY=""
        FAILED=""
        "$fn" >"$TMP/bg-$name.out" 2>&1
        printf '%s' "$SUMMARY" >"$TMP/bg-$name.summary"
        printf '%s' "$FAILED" >"$TMP/bg-$name.failed"
        printf '%s %ss' "$name" "$((SECONDS - began))" >"$TMP/bg-$name.time"
    ) &
}
bg_collect() {
    local name
    wait
    for name in $BG_NAMES; do
        cat "$TMP/bg-$name.out"
        # shellcheck disable=SC2031
        SUMMARY="$SUMMARY$(cat "$TMP/bg-$name.summary")"
        # shellcheck disable=SC2031
        FAILED="$FAILED$(cat "$TMP/bg-$name.failed")"
        # A step that reported nothing had nothing to check: `none`, never a time that looks
        # like a run.
        if [ -s "$TMP/bg-$name.summary" ]; then
            PARALLEL_TIMES="$PARALLEL_TIMES $(cat "$TMP/bg-$name.time")"
        else
            PARALLEL_TIMES="$PARALLEL_TIMES $name none"
        fi
    done
    BG_NAMES=""
}
# Seconds per phase, printed before the verdict, so the slow part is never a guess.
TIMES=""
PARALLEL_TIMES=""
LAST=0
lap() {
    TIMES="$TIMES $1 $((SECONDS - LAST))s"
    LAST=$SECONDS
}

# "name<TAB>directory<TAB>role" for every workspace package.
#
# A crate's role decides which design rules apply to it, whatever the crate is called:
#   domain    pure logic: no I/O, runtime, logging or randomness; names its state machine
#   adapters  the I/O edge: owns its data
#   app       a binary's composition root: owns its data
#   other     none of the layer rules (tools, bricks, generated code)
# Declared as `[package.metadata.kit] role = "<role>"`. Without it, a crate named domain,
# adapters or app has that role and every other crate is `other`.
ROLES_JQ='.packages[] | (.metadata.kit.role // (if (.name == "domain" or .name == "adapters" or .name == "app") then .name else "other" end)) as $role
    | "\(.name)\t\(.manifest_path | sub("/Cargo.toml$"; ""))\t\($role)"'
members() {
    [ -f "$TMP/members.txt" ] || jq -r "$ROLES_JQ" "$TMP/meta.json" >"$TMP/members.txt"
    cat "$TMP/members.txt"
}

# Directories of the packages with role $1, one per line.
role_dirs() {
    members | awk -F'\t' -v r="$1" '$3 == r { print $2 }'
}

# Names of the packages whose src/ matches the extended regex $1.
members_matching() {
    members | while IFS="$(printf '\t')" read -r name dir _role; do
        grep -rqE "$1" "$dir/src" 2>/dev/null && echo "$name"
    done
}

# tracked <find tests…>: the matching files of this checkout, NUL-separated and sorted
# (names may contain spaces). Never build output, VCS data, the reference docs, or
# .claude/ (agent worktrees there are whole checkouts of their own). A directory called
# `target` is build output unless it sits under a `src` directory.
tracked() {
    find . -type f \( "$@" \) -not -path './target/*' -not -path './fuzz/target/*' \
        \( -not -path '*/target/*' -o -path '*/src/*' \) \
        -not -path './.git/*' -not -path './docs/*' -not -path './.claude/*' -print0 2>/dev/null | sort -z
}
sources() { tracked -name '*.rs'; } # every Rust source file of the workspace

# ── pass stamp ───────────────────────────────────────────────────────────────
# After a pass the gate records a fingerprint of everything it judged. `./gate.sh verified`
# recomputes it, so an agent hook, a git hook or a person can tell in milliseconds whether
# the code in front of them is byte-for-byte what passed, without trusting anyone's word.
STAMP=".gate-pass"

tree_hash() {
    {
        tracked -name '*.rs' -o -name '*.toml' -o -name 'Cargo.lock' -o -name '*.sql' \
            -o -name '*.proto' -o -name 'gate.sh' | xargs -0 cksum 2>/dev/null
        # Query data and the agent hooks. Not the rest of .claude/: local settings there
        # change whenever a permission is granted.
        find .sqlx .claude/settings.json .claude/hooks .githooks -type f -print0 2>/dev/null | sort -z | xargs -0 cksum 2>/dev/null
        cat .gate-lock .gate-baseline 2>/dev/null
    } | cksum | awk '{ print $1 "-" $2 }'
}

verified() { # prints one line; exit 0 = verified by the full gate
    [ -f "$STAMP" ] || { echo "not verified: the gate has not passed on this checkout"; return 1; }
    local hash mode when summary
    read -r hash mode when <"$STAMP"
    summary="$(sed -n '2p' "$STAMP")"
    if [ "$hash" != "$(tree_hash)" ]; then
        echo "not verified: code changed since the last gate run ($when)"
        return 1
    fi
    if [ "$mode" = "blocked" ]; then
        echo "not verified: blocked: $summary"
        return 1
    fi
    if [ "$mode" = "fast" ]; then
        echo "not verified: only the fast gate has passed; the full gate (./gate.sh) decides"
        return 1
    fi
    echo "verified $when: $summary"
}

# ── policy lock ──────────────────────────────────────────────────────────────
policy_hash() {
    {
        # Lint and profile tables only; blank lines and comments are not policy.
        awk '/^\[/ { keep = ($0 ~ /^\[(workspace\.)?(lints|profile)[.\]]/) }
             keep && !/^[[:space:]]*(#.*)?$/' Cargo.toml
        for f in $POLICY_FILES; do
            if [ -f "$f" ]; then echo "== $f"; cat "$f"; fi
        done
    } | cksum | awk '{ print $1 "-" $2 }'
}

step_policy() {
    if [ "$(policy_hash)" != "$(cat .gate-lock 2>/dev/null)" ]; then
        section "policy"
        echo "Lints, profiles, toolchain, clippy.toml, deny.toml, .cargo/config.toml, gate.sh, the agent hooks or the pre-push hook changed."
        echo "Do not weaken the gate to make code pass: revert the change and fix the code."
        echo "Only the repository owner accepts a policy change: ./gate.sh relock"
        fail policy
        return
    fi
    ok "policy ok"
}

# ── architecture: dependency direction and lint inheritance ──────────────────
step_arch() {
    cargo metadata --format-version 1 --no-deps >"$TMP/meta.json" 2>"$TMP/meta.err" || {
        section "arch"
        head -20 "$TMP/meta.err"
        fail arch
        STOP=1
        return
    }
    # CI builds exactly what was committed: a stale lock file is a failure, not a silent update.
    if [ "$MODE" = "ci" ] && ! cargo metadata --locked --format-version 1 >/dev/null 2>"$TMP/lock.err"; then
        section "lock"
        grep -m 3 -E '^error|lock file' "$TMP/lock.err"
        echo "Cargo.lock is out of date: run ./gate.sh locally and commit Cargo.lock."
        fail lock
        STOP=1
        return
    fi
    local bad
    bad="$(jq -r --arg deny "$DOMAIN_DENY" --arg libdeny "$LIB_DENY" '
        .packages[]
        | . as $p
        | ($p.metadata.kit.role // (if ($p.name == "domain" or $p.name == "adapters" or $p.name == "app") then $p.name else "other" end)) as $role
        | if ($role | test("^(domain|adapters|app|other)$") | not) then
            "\($p.name) has an unknown kit role \"\($role)\" (domain, adapters, app or other)"
          else
            ([.targets[].kind[]] | index("lib") != null) as $is_lib
            | .dependencies[] | select(.kind == null)
            | select(($role == "domain" and (.name | test($deny))) or ($is_lib and (.name | test($libdeny))))
            | "\($p.name) must not depend on \(.name)"
          end' "$TMP/meta.json")"
    if grep -q '^\[workspace\.lints' Cargo.toml; then
        local name dir
        while IFS="$(printf '\t')" read -r name dir _role; do
            case " $LINT_EXEMPT " in *" $name "*) continue ;; esac
            if ! awk '/^\[lints\]/ { getline; if ($0 ~ /^workspace *= *true/) ok = 1 }
                      /^\[lints\./ { own = 1 }
                      END { exit !(ok && !own) }' "$dir/Cargo.toml"; then
                bad="$bad
$name must inherit the workspace lints unchanged: [lints] workspace = true"
            fi
        done <<EOF
$(members)
EOF
    fi
    # Unsafe code is denied. A crate that cannot do without it (a container, FFI, SIMD)
    # declares `[package.metadata.kit] unsafe = "audited"` in its Cargo.toml and lowers the
    # lint on the smallest item with `#[expect(unsafe_code, reason = "…")]`; every unsafe
    # block keeps its `// SAFETY:` comment (undocumented_unsafe_blocks) and miri runs on it.
    # Such an attribute in any other crate fails here.
    local audited unsafe_dir unsafe_name found
    audited="$(jq -r '.packages[] | select(.metadata.kit.unsafe == "audited") | .name' "$TMP/meta.json")"
    while IFS="$(printf '\t')" read -r unsafe_name unsafe_dir _role; do
        [ -n "$unsafe_dir" ] && [ -d "$unsafe_dir/src" ] || continue
        printf '%s\n' "$audited" | grep -qx "$unsafe_name" && continue
        # The attribute on one line, or opening one whose next lines name the lint.
        found="$(grep -rnE -A2 '#!?\[(allow|expect)\(' "$unsafe_dir/src" 2>/dev/null | grep -E 'unsafe_code' | head -3)"
        if [ -n "$found" ]; then
            bad="$bad
$unsafe_name lowers unsafe_code without declaring itself audited: add [package.metadata.kit] unsafe = \"audited\" to its Cargo.toml when unsafe is the only way, or remove the unsafe code
$found"
        fi
    done <<EOF
$(members)
EOF
    # Design lock: a domain crate with a state machine says which pattern and why, in its docs.
    local domain_dir
    while IFS= read -r domain_dir; do
        [ -n "$domain_dir" ] || continue
        if grep -rqE 'lifecycle!|PhantomData<|repr\(u8\)' "$domain_dir/src" 2>/dev/null &&
            ! grep -rqE '^[[:space:]]*//!.*Machine:.*because' "$domain_dir/src" 2>/dev/null; then
            bad="$bad
$(basename "$domain_dir") (role domain) has a state machine but its crate docs have no '//! Machine: <pattern> because <reason>' line (docs/rust-kit/design-locks.md: how to choose)"
        fi
        # A hand-written transition function is proven for every state and event: a Kani
        # proof in the crate (a `lifecycle!` table writes its own; a typestate is the compiler's).
        if grep -rqE 'fn[[:space:]]+transition[[:space:]]*[(<]' "$domain_dir/src" 2>/dev/null &&
            ! grep -rqE 'kani::proof' "$domain_dir/src" 2>/dev/null; then
            bad="$bad
$(basename "$domain_dir") (role domain) has a transition function but no #[kani::proof]: prove it for every state and event in a #[cfg(kani)] module (docs/rust-kit/verification.md, 'A transition function')"
        fi
    done <<EOF
$(role_dirs domain)
EOF
    # Lock-free code: a compare-and-swap (compare_exchange, fetch_update) is a hand-written
    # synchronisation protocol, which no ordinary test can show correct. The crate holding
    # one has loom model tests (step loom runs them). Counters, flags published with
    # release/acquire, and locks from a crate (parking_lot, tokio) need none.
    # The rule reads the source: a CAS in test code under src/ counts too.
    local lf_name lf_dir lf_found
    while IFS="$(printf '\t')" read -r lf_name lf_dir _role; do
        [ -n "$lf_dir" ] && [ -d "$lf_dir/src" ] || continue
        lf_found="$(grep -rnE '\.(compare_exchange(_weak)?|fetch_update)[[:space:]]*\(' "$lf_dir/src" 2>/dev/null |
            grep -vE '^[^:]+:[0-9]+:[[:space:]]*//' | head -3)"
        [ -n "$lf_found" ] || continue
        grep -rqE 'loom::model' "$lf_dir/src" "$lf_dir/tests" 2>/dev/null && continue
        bad="$bad
$lf_name has a hand-written compare-and-swap but no loom model test: add a #[cfg(loom)] test that runs it under loom::model (docs/rust-kit/verification.md, 'Lock-free code'), or use a crate that does it (crossbeam, parking_lot)
$lf_found"
    done <<EOF
$(members)
EOF
    # Ownership: adapters and app own their data. A public type there has no lifetime
    # parameter unless a `kit:borrow <reason>` comment sits directly above it.
    local layer_dir
    for layer_dir in $(role_dirs adapters | tr ' ' '\001') $(role_dirs app | tr ' ' '\001'); do
        layer_dir="$(printf '%s' "$layer_dir" | tr '\001' ' ')"
        [ -n "$layer_dir" ] && [ -d "$layer_dir/src" ] || continue
        owned="$(find "$layer_dir/src" -name '*.rs' -print0 | xargs -0 awk '
            /^[[:space:]]*(\/\/|#\[)/ { if ($0 ~ /kit:borrow/) excused = 1; next }
            /^[[:space:]]*pub[[:space:]]+(struct|enum|trait|type)[[:space:]]+[A-Za-z0-9_]+<[[:space:]]*'\''/ {
                if (!excused && $0 !~ /kit:borrow/) {
                    printf "%s:%d: public type with a lifetime parameter in a layer that owns its data (own it, or put `// kit:borrow <reason>` above it)\n", FILENAME, FNR
                }
            }
            { excused = 0 }' 2>/dev/null)"
        [ -n "$owned" ] && bad="$bad
$owned"
    done
    if [ -n "$bad" ]; then
        section "arch"
        echo "$bad" | sed '/^$/d'
        echo "domain stays pure (no I/O, runtime, logging, randomness); libraries return typed errors."
        fail arch
        return
    fi
    ok "arch ok"
}

# ── dependencies: nothing declared and unused ────────────────────────────────
# Cargo's own lints for this (unused_dependencies, unused_workspace_dependencies in
# [workspace.lints.cargo]) exist only from Cargo 1.100: the pinned Cargo does not read that
# table, so the same two rules are held here. Drop this step when the pin reaches 1.100.
# A dependency used in a way a source scan cannot see is named in the crate's manifest,
# under [package.metadata.cargo-machete] ignored = ["name"]; each one is listed with the
# escapes at the end of a run.
have_machete() { cargo-machete --version 2>/dev/null | grep -qx "$MACHETE_VERSION"; }

step_deps() {
    [ -f "$TMP/meta.json" ] || return 0
    local bad="" key used out code
    # A [workspace.dependencies] entry that no crate inherits.
    used="$(jq -r '.packages[].dependencies[] | (.rename // .name)' "$TMP/meta.json" | sort -u)"
    while read -r key; do
        [ -n "$key" ] || continue
        printf '%s\n' "$used" | grep -qxF -- "$key" || bad="$bad
unused workspace dependency \`$key\`: no crate inherits it; remove it from [workspace.dependencies]"
    done <<EOF_KEYS
$(awk '/^\[/ { on = ($0 ~ /^\[workspace\.dependencies\][[:space:]]*$/); next }
       on && /^[A-Za-z0-9_-]+[[:space:]]*[.=]/ { sub(/[[:space:]]*[.=].*/, ""); print }' Cargo.toml | sort -u)
EOF_KEYS
    if have_machete; then
        # Agent worktrees under .claude/ are checkouts of their own, and docs/ holds the
        # reference pages: neither is this workspace. The tool refuses a path that is absent.
        set -- --with-metadata --skip-target-dir
        for key in .claude docs; do
            [ -d "$key" ] && set -- "$@" --skip "$key"
        done
        out="$(cargo-machete "$@" . 2>&1)" && code=0 || code=$?
        case "$code" in
            0) ;;
            1) bad="$bad
$(printf '%s\n' "$out" | awk '/ -- .*Cargo\.toml:$/ { crate = $1; next }
                               crate != "" && /^[[:space:]]+[A-Za-z0-9_-]+$/ { gsub(/[[:space:]]/, ""); print "unused dependency `" $0 "` in " crate ": remove it from the Cargo.toml of that crate" }
                               /^$/ { crate = "" }')" ;;
            *) bad="$bad
the unused-dependency check could not run:
$(printf '%s\n' "$out" | tail -5)" ;;
        esac
    fi
    if [ -n "$bad" ]; then
        section "deps"
        echo "$bad" | sed '/^$/d'
        echo "Every declared dependency is used: an unused one is build time, audit surface and a supply-chain risk for nothing."
        fail deps
        return
    fi
    have_machete || { skip deps "cargo-machete $MACHETE_VERSION"; return; }
    ok "deps ok"
}

# ── database (only when ./migrations exists) ─────────────────────────────────
DB_STATE="none" # none | up | unavailable
DB_REASON="unavailable"

db_start() {
    [ -d migrations ] || return 0
    DB_STATE="unavailable"
    have_sqlx || { DB_REASON="sqlx-cli ${SQLX_CLI_VERSION%.*}.x"; return 0; }
    # The gate never touches $DATABASE_URL from your shell: that could be a real database.
    # It starts a throwaway Postgres, or uses GATE_DATABASE_URL if you point it at a
    # disposable one.
    if [ -n "${GATE_DATABASE_URL:-}" ]; then
        DATABASE_URL="$GATE_DATABASE_URL"
    else
        { have docker && docker info >/dev/null 2>&1; } || { DB_REASON="docker"; return 0; }
        # A run that was killed outright cannot clean up; remove what it left for this checkout.
        local label stale
        label="rust-gate=$(pwd | cksum | awk '{ print $1 }')"
        stale="$(docker ps -q --filter "label=$label" 2>/dev/null)"
        # shellcheck disable=SC2086
        [ -n "$stale" ] && docker stop -t 1 $stale >/dev/null 2>&1
        PG_CID="$(docker run -d --rm -P --memory "$PG_MEMORY" --cpus "$PG_CPUS" --label "$label" -e POSTGRES_PASSWORD=gate -e POSTGRES_DB=gate \
            "$PG_IMAGE" -c fsync=off -c full_page_writes=off 2>"$TMP/docker.err")" || {
            PG_CID=""
            DB_REASON="docker run failed"
            return 0
        }
        local port="" tries=0
        while [ $tries -lt 60 ]; do
            port="$(docker port "$PG_CID" 5432/tcp 2>/dev/null | head -1 | sed 's/.*://')"
            # TCP readiness: the image's init-time server listens on the unix socket only.
            if [ -n "$port" ] && docker exec "$PG_CID" pg_isready -q -h 127.0.0.1 -U postgres >/dev/null 2>&1; then
                break
            fi
            tries=$((tries + 1))
            sleep 0.5
        done
        [ $tries -lt 60 ] || { DB_REASON="postgres did not start"; return 0; }
        DATABASE_URL="postgres://postgres:gate@127.0.0.1:$port/gate"
    fi
    export DATABASE_URL
    if ! sqlx migrate run --source migrations >"$TMP/migrate.out" 2>&1; then
        section "db: migrations"
        tail -20 "$TMP/migrate.out"
        fail db
        STOP=1
        return 0
    fi
    # With a live database the sqlx macros check every query against the real schema,
    # so SQL mistakes are reported precisely instead of as "no cached data".
    export SQLX_OFFLINE=false
    DB_STATE="up"
}

sqlx_data_sum() { find .sqlx -type f 2>/dev/null | sort | xargs cksum 2>/dev/null | cksum; }

# Keeps the committed offline query data (.sqlx/) in sync with the code. Returns 1 on failure.
db_sync() {
    if [ "$MODE" = "ci" ]; then
        if ! cargo sqlx prepare --workspace --check -- --all-targets --all-features >"$TMP/prepare.out" 2>&1; then
            section "db: .sqlx is stale"
            echo "Run ./gate.sh locally and commit the refreshed .sqlx/ directory."
            tail -5 "$TMP/prepare.out"
            fail db
            return 1
        fi
    else
        local before
        before="$(sqlx_data_sum)"
        if ! cargo sqlx prepare --workspace -- --all-targets --all-features >"$TMP/prepare.out" 2>&1; then
            section "db: cargo sqlx prepare"
            tail -20 "$TMP/prepare.out"
            fail db
            return 1
        fi
        [ "$before" = "$(sqlx_data_sum)" ] || echo "note: .sqlx/ query data refreshed — commit it with the code"
    fi
    return 0
}

step_db() {
    [ -d migrations ] || return 0
    if [ "$DB_STATE" != "up" ]; then
        skip db "$DB_REASON"
        return
    fi
    db_sync || return
    if [ "$MODE" = "fast" ]; then
        ok "db synced"
        return
    fi
    # Tests that need the server are #[ignore]d so plain `cargo test` works anywhere.
    if cargo test --workspace --all-features --no-fail-fast -q -- --ignored >"$TMP/dbtest.out" 2>&1; then
        ok "db ok($(count_passed "$TMP/dbtest.out"))"
    else
        section "db tests"
        show_test_failures "$TMP/dbtest.out"
        fail db
    fi
}

# ── lint: strict for lib/bin code, relaxed panic/cast family for tests ───────
JQ_PROBLEM='
def suggestion: [.children[]?.spans[]? | select(.suggested_replacement != null) | .suggested_replacement] | first;
select(.reason == "compiler-message") | .message
| select(.level == "warning" or .level == "error")
| (.spans | map(select(.is_primary)) | first) as $s
| select($s != null)
| suggestion as $fix
| "\($s.file_name):\($s.line_start):\($s.column_start) [\(.code.code // .level)] \(.message | split("\n")[0])"
  + (if $fix == null or ($fix | test("\n")) or ($fix | length) > 80 then ""
     elif $fix == "" then "  → remove"
     else "  → `\($fix)`" end)'

FIX=""
# Fixes that change what the program does, never applied for you (still reported and counted):
# unicode_not_nfc rewrites a string literal's bytes (e + combining accent becomes é).
NEVER_FIX="clippy::unicode_not_nfc"

clippy_pass() { # $1 = output file, $2 = strict | tests
    local out="$1" relax="" lint
    if [ "$2" = "tests" ]; then
        for lint in $RELAXED_IN_TESTS; do relax="$relax -A $lint"; done
        set -- --tests --benches --examples
    else
        set -- --lib --bins
    fi
    if [ -n "$FIX" ]; then
        for lint in $NEVER_FIX; do relax="$relax -A $lint"; done
    fi
    # --cap-lints warn: collect every violation in the workspace in one run instead of
    # stopping at the first crate. Any reported problem still fails the gate below.
    # shellcheck disable=SC2086
    cargo clippy --workspace "$@" --all-features $FIX --message-format=json -- --cap-lints warn $relax \
        >>"$out" 2>>"$TMP/clippy.err"
}

lint_run() { # sets LINT_STATUS, writes $TMP/problems.txt
    : >"$TMP/clippy.json"
    : >"$TMP/clippy.err"
    LINT_STATUS=0
    clippy_pass "$TMP/clippy.json" strict || LINT_STATUS=1
    clippy_pass "$TMP/clippy.json" tests || LINT_STATUS=1
    jq -rR "fromjson? | $JQ_PROBLEM" "$TMP/clippy.json" | sort -u >"$TMP/problems.txt"
    # Cargo's own findings (unused dependencies, bad manifests) only appear on stderr.
    awk '
        /^error(\[[A-Z0-9]+\])?: / && !/could not compile|aborting due to|could not finalize/ {
            if (pending != "") print "[cargo] " pending
            pending = $0; next
        }
        /^ *--> / && pending != "" { loc = $0; sub(/^ *--> */, "", loc); print loc " [cargo] " pending; pending = ""; next }
        { if (pending != "") { print "[cargo] " pending; pending = "" } }
        END { if (pending != "") print "[cargo] " pending }
    ' "$TMP/clippy.err" | sort -u >>"$TMP/problems.txt"
}

lint_histogram() { # problems per lint, most frequent first; a list cut short says what it leaves out
    sed -E 's/^[^[]*\[([^]]+)\].*/\1/' "$TMP/problems.txt" | sort | uniq -c | sort -rn |
        awk 'NR <= 15 { printf "%6d  %s\n", $1, $2; next } { rest += $1; kinds++ }
             END { if (kinds) printf "%6d  in %d more lints\n", rest, kinds }'
}

lint_list() { # one line per problem, optionally filtered, never a wall of text
    grep -vE '\[(error|E[0-9]+)\]' "$TMP/problems.txt" |
        if [ -n "${GATE_LINT:-}" ]; then grep -F -- "$GATE_LINT"; else cat; fi | head -"$1"
}

step_lint() {
    FIX=""
    lint_run
    # Mechanical fixes cost no thought: let clippy apply them, then look again.
    if [ "$MODE" != "ci" ] && [ "${GATE_NO_FIX:-}" != "1" ] && [ -s "$TMP/problems.txt" ] &&
        jq -rR 'fromjson? | select(.reason == "compiler-message") | .message.children[]?.spans[]?.suggestion_applicability' \
            "$TMP/clippy.json" | grep -q '^MachineApplicable$'; then
        sources | xargs -0 cksum 2>/dev/null >"$TMP/before.sum"
        FIX="--fix --allow-dirty --allow-staged --allow-no-vcs"
        clippy_pass /dev/null strict
        clippy_pass /dev/null tests
        FIX=""
        sources | xargs -0 cksum 2>/dev/null >"$TMP/after.sum"
        local changed
        changed="$(diff "$TMP/before.sum" "$TMP/after.sum" | sed -n 's/^> [0-9]* [0-9]* //p' | tr '\n' ' ')"
        [ -n "$changed" ] && echo "auto-fixed (re-read before editing): $changed"
        lint_run
    fi

    local hard=0 count base
    if jq -rR 'fromjson? | select(.reason == "compiler-message") | .message.level' "$TMP/clippy.json" | grep -q '^error$'; then
        hard=1
    fi
    count="$(wc -l <"$TMP/problems.txt" | tr -d ' ')"

    if [ "$count" -eq 0 ] && [ "$LINT_STATUS" -eq 0 ]; then
        [ "$MODE" != "ci" ] && rm -f .gate-baseline
        ok "lint ok"
        return
    fi

    # Ratchet for a codebase being brought under the gate: the count may only go down.
    if [ -f .gate-baseline ] && [ "$hard" -eq 0 ] && [ "$count" -gt 0 ]; then
        base="$(cat .gate-baseline)"
        if [ "$count" -le "$base" ]; then
            [ "$MODE" != "ci" ] && echo "$count" >.gate-baseline
            section "lint ratchet: $count problem(s) left (was $base)"
            lint_histogram
            [ -n "${GATE_LINT:-}" ] && lint_list 120
            RATCHET="$count"
            ok "lint RATCHET($count left)"
            return
        fi
        section "lint: $count problem(s), up from the baseline of $base — new code must be clean"
    else
        section "lint: $count problem(s)"
    fi

    if [ "$hard" -eq 1 ]; then
        # Compile errors need their full text (expected/found types, notes).
        jq -rR 'fromjson? | select(.reason == "compiler-message") | .message | select(.level == "error") | .rendered' \
            "$TMP/clippy.json" | awk '!seen[$0]++' | head -120
        STOP=1
        # A changed query cannot be checked without a database: that is a missing tool,
        # not a mistake in the code, and no edit can fix it.
        if [ -d migrations ] && [ "$DB_STATE" != "up" ] && grep -q 'no cached data for this query' "$TMP/clippy.json"; then
            BLOCKED="SQL changed and no database is available to check it (missing: $DB_REASON)"
        fi
    fi
    if [ "$count" -gt 40 ]; then
        lint_histogram
        echo "(showing the first 60; GATE_LINT=<lint> ./gate.sh fast lists one lint)"
        lint_list 60
    else
        lint_list 200
    fi
    if [ "$count" -eq 0 ] && [ "$hard" -eq 0 ]; then
        tail -15 "$TMP/clippy.err"
        STOP=1
    fi
    fail lint
}

# ── tests ────────────────────────────────────────────────────────────────────
count_passed() {
    awk '/^test result: ok\./ { n += $4 } END { print n + 0 }' "$1"
}

show_test_failures() {
    # Drop the noise of passing tests; keep failures, panics and compile errors. When the tests
    # did not even build, the errors come first and the warnings go: a screen of warnings must
    # never hide the error that stopped the build.
    if grep -qE '^error(\[|:)' "$1"; then
        awk '/^warning(\[|:)/ { skip = 1; next } /^error(\[|:)/ { skip = 0 } /^[[:space:]]*$/ { skip = 0 } !skip' "$1" |
            grep -v '^[[:space:]]*$' | head -150
        return
    fi
    grep -vE '^(running [0-9]+ tests?|test result: ok\..*|[.iF]+( [0-9]+/[0-9]+)?|Testing .*|Success)$|^ *(Starting [0-9]+ tests?|Cancelling) ' "$1" |
        grep -v '^[[:space:]]*$' | head -150
}

# The test runner is cargo-nextest: every test in a process of its own (no test leans on
# another's global state), failures listed once at the end. Doc tests are not something
# nextest runs, so `cargo test --doc` still runs them. Without nextest, `cargo test` runs
# the same tests, and in CI a missing nextest fails.
nextest_passed() {
    awk '/^ *Summary \[/ { for (i = 2; i <= NF; i++) if ($i ~ /^passed/) n = $(i - 1) } END { print n + 0 }' "$1"
}

step_test() {
    local passed
    if have cargo-nextest; then
        cargo nextest run --workspace --all-targets --all-features --no-fail-fast --no-tests=pass \
            --cargo-quiet --hide-progress-bar --status-level fail --final-status-level fail \
            >"$TMP/test.out" 2>&1
        TEST_STATUS=$?
        passed="$(nextest_passed "$TMP/test.out")"
    elif [ "$MODE" = "ci" ]; then
        skip test "cargo-nextest"
        return
    else
        cargo test --workspace --all-targets --all-features --no-fail-fast -q >"$TMP/test.out" 2>&1
        TEST_STATUS=$?
        passed="$(count_passed "$TMP/test.out")"
    fi
    if [ "$TEST_STATUS" -eq 0 ]; then
        # Doc tests exist only in library targets: a binary-only workspace has none to run.
        if [ "$MODE" != "fast" ] && jq -e '[.packages[].targets[].kind[] | select(. == "lib" or . == "rlib" or . == "proc-macro")] | length > 0' "$TMP/meta.json" >/dev/null 2>&1 &&
            ! cargo test --workspace --doc --all-features -q >"$TMP/doctest.out" 2>&1; then
            section "doc tests"
            show_test_failures "$TMP/doctest.out"
            fail test
            return
        fi
        ok "test ok($passed)"
    else
        section "tests"
        show_test_failures "$TMP/test.out"
        fail test
    fi
}

# ── supply chain ─────────────────────────────────────────────────────────────
step_deny() {
    [ -f deny.toml ] || return 0
    have cargo-deny || { skip deny "cargo-deny"; return; }
    if cargo deny --all-features check >"$TMP/deny.out" 2>&1; then
        ok "deny ok"
    elif [ "$MODE" != "ci" ] && grep -qiE 'failed to fetch|unable to fetch|could not resolve host' "$TMP/deny.out"; then
        SUMMARY="$SUMMARY · deny SKIPPED(offline)"
    else
        section "deny"
        grep -E '^(error|warning)\[' -A 12 "$TMP/deny.out" | head -80
        tail -3 "$TMP/deny.out"
        if grep -q 'is unlicensed' "$TMP/deny.out"; then
            echo "A crate of this workspace has no license and may be published. deny.toml is locked: the owner adds"
            echo "license = \"<SPDX id>\" or publish = false to that crate's Cargo.toml, and the gate passes."
        fi
        fail deny
    fi
}

# ── formal verification ──────────────────────────────────────────────────────
step_kani() {
    local pkgs pkg total=0 n
    # A crate that writes proofs by hand, or through the lifecycle! macro, has them to check.
    pkgs="$(members_matching 'kani::proof|lifecycle!')"
    [ -n "$pkgs" ] || return 0
    cargo kani --version >/dev/null 2>&1 || { skip kani "cargo-kani"; return; }
    for pkg in $pkgs; do
        if cargo kani -p "$pkg" >"$TMP/kani.out" 2>&1; then
            n="$(awk '/successfully verified harnesses/ { n = $3 } END { print n + 0 }' "$TMP/kani.out")"
            total=$((total + n))
        else
            section "kani: $pkg"
            grep -E 'Failed Checks|FAILURE|VERIFICATION:|^error' "$TMP/kani.out" | head -30
            tail -8 "$TMP/kani.out"
            fail kani
            return
        fi
    done
    ok "kani ok($total)"
}

# ── fuzz smoke run ───────────────────────────────────────────────────────────
step_fuzz() {
    [ -f fuzz/Cargo.toml ] || return 0
    have cargo-fuzz || { skip fuzz "cargo-fuzz"; return; }
    rustup toolchain list 2>/dev/null | grep -q "^$NIGHTLY" || { skip fuzz "$NIGHTLY"; return; }
    local targets target n=0
    targets="$(cargo "+$NIGHTLY" fuzz list 2>/dev/null)"
    for target in $targets; do
        if ! cargo "+$NIGHTLY" fuzz run "$target" -- -max_total_time="$FUZZ_SECONDS" >"$TMP/fuzz.out" 2>&1; then
            section "fuzz: $target"
            grep -vE '^(#[0-9]+|INFO:|[[:space:]]*(Compiling|Finished|Running))' "$TMP/fuzz.out" | tail -30
            fail fuzz
            return
        fi
        n=$((n + 1))
    done
    ok "fuzz ok(${n}×${FUZZ_SECONDS}s)"
}

# ── undefined behaviour (only if the workspace contains unsafe code) ─────────
step_miri() {
    local pkgs pkg
    pkgs="$(members_matching '(^|[^a-zA-Z_"])unsafe[[:space:]]+(\{|fn|impl|trait|extern)')"
    [ -n "$pkgs" ] || return 0
    miri_ready || { skip miri "$NIGHTLY miri + rust-src"; return; }
    for pkg in $pkgs; do
        if ! cargo "+$NIGHTLY" miri test -p "$pkg" >"$TMP/miri.out" 2>&1; then
            section "miri: $pkg"
            grep -E 'error|Undefined Behavior' -A 8 "$TMP/miri.out" | head -60
            fail miri
            return
        fi
    done
    ok "miri ok"
}

miri_ready() {
    cargo "+$NIGHTLY" miri --version >/dev/null 2>&1 &&
        rustup component list --toolchain "$NIGHTLY" --installed 2>/dev/null | grep -q '^rust-src'
}

# ── test strength: mutation testing ──────────────────────────────────────────
# A test suite that passes proves nothing about the code it does not check. cargo-mutants
# changes the code (a `<` becomes `<=`, a body returns a constant) and reruns the tests: every
# change no test notices is a missing or hollow test. It runs on the pure crates (role
# domain, or `[package.metadata.kit] mutants = true`), and on the code changed against the
# base (mutants_base below), uncommitted and untracked files included, and only inside this
# project's folder. `./gate.sh mutants-scope` prints what that is, without building.
# GATE_MUTANTS=all checks the whole of those crates. The project's own cargo-mutants config is
# not read: what is checked is the gate's policy.
mutant_packages() {
    jq -r '.packages[]
        | select((.metadata.kit.role // (if .name == "domain" then "domain" else "" end)) == "domain"
                 or .metadata.kit.mutants == true)
        | .name' "$TMP/meta.json"
}

# The base the change is counted against: GATE_BASE, else the repository's default branch
# (the remote's HEAD, origin/main, origin/master, then local main, master), else the branch
# this one tracks. The change is everything since this checkout parted from it (merge-base),
# so the default branch itself counts only what it has not pushed. With no usable base (no
# such branch, unrelated or shallow history) it is the uncommitted work since the last commit.
mutants_base() { # prints "<label> <commit>", or nothing
    local b c
    for b in ${GATE_BASE:-} "$(git symbolic-ref -q --short refs/remotes/origin/HEAD 2>/dev/null)" \
        origin/main origin/master main master '@{upstream}'; do
        { [ -n "$b" ] && git rev-parse -q --verify "$b^{commit}" >/dev/null 2>&1; } || continue
        c="$(git merge-base HEAD "$b" 2>/dev/null)" || continue
        [ -n "$c" ] || continue
        [ "$b" = '@{upstream}' ] && b="$(git rev-parse --abbrev-ref '@{upstream}')"
        echo "$b $c"
        return
    done
}

# A project may be one folder of a larger repository (a monorepo). Only Rust in this folder
# is the project's: the diff is limited to it, with paths relative to it (--relative), as
# cargo-mutants reads them from the workspace root.
mutants_scope() { # prints all | diff | none; a diff is written to $TMP/mutants.diff
    [ "${GATE_MUTANTS:-}" = "all" ] && { echo all; return; }
    git rev-parse -q --verify HEAD >/dev/null 2>&1 || { echo all; return; }
    local found label="the last commit" from=HEAD
    found="$(mutants_base)"
    if [ -n "$found" ]; then
        label="${found% *}"
        from="${found##* }"
    fi
    echo "$label" >"$TMP/mutants.base"
    {
        git diff --no-color --no-ext-diff --relative "$from" -- '*.rs'
        git ls-files --others --exclude-standard -- '*.rs' | while IFS= read -r f; do
            git diff --no-color --no-ext-diff --no-index /dev/null "$f"
        done
    } >"$TMP/mutants.diff" 2>/dev/null
    if [ -s "$TMP/mutants.diff" ]; then echo diff; else echo none; fi
}

step_mutants() {
    local pkgs pkg scope out n_missed n_caught n_timeout status
    pkgs="$(mutant_packages)"
    # Nothing to mutate is said, never shown as a pass: an adopted crate is role `other` until
    # its owner marks it `mutants = true`.
    [ -n "$pkgs" ] || { ok "mutants none(no domain crate)"; return; }
    have cargo-mutants || { skip mutants "cargo-mutants"; return; }
    scope="$(mutants_scope)"
    if [ "$scope" = "none" ]; then
        # Nothing was mutated: said as none, with what it compared against, never as a pass.
        ok "mutants none(no change against $(cat "$TMP/mutants.base" 2>/dev/null || echo HEAD))"
        return
    fi
    set --
    for pkg in $pkgs; do set -- "$@" -p "$pkg"; done
    [ "$scope" = "diff" ] && set -- "$@" --in-diff "$TMP/mutants.diff"
    # Each parallel build gets a target directory of its own: a shared CARGO_TARGET_DIR lets one
    # mutant's binary be tested in another's place, and the results stop meaning anything.
    env -u CARGO_TARGET_DIR cargo mutants "$@" --no-config --no-shuffle --colors never \
        -j "$MUTANTS_JOBS" -E "$MUTANTS_EXCLUDE" -o "$TMP/mutants" >"$TMP/mutants.log" 2>&1
    status=$?
    out="$TMP/mutants/mutants.out"
    # A change with nothing in it to mutate (doc comments, comments, blank lines, a constant's
    # docs): cargo-mutants says so, exits 0 and writes no results. That, and only that, is none.
    if [ ! -f "$out/outcomes.json" ] && [ "$status" -eq 0 ] && [ "$scope" = diff ] &&
        grep -qE '^[[:space:]]*INFO No mutants (to filter|found)' "$TMP/mutants.log" &&
        ! grep -qE '^[[:space:]]*(ERROR|error)' "$TMP/mutants.log"; then
        ok "mutants none(no mutable change against $(cat "$TMP/mutants.base" 2>/dev/null || echo HEAD))"
        return
    fi
    if [ ! -f "$out/outcomes.json" ]; then
        section "mutants"
        tail -20 "$TMP/mutants.log"
        fail mutants
        return
    fi
    n_missed="$(grep -c . "$out/missed.txt" 2>/dev/null)"
    n_caught="$(grep -c . "$out/caught.txt" 2>/dev/null)"
    n_timeout="$(grep -c . "$out/timeout.txt" 2>/dev/null)"
    if grep -qE '^FAILED +Unmutated baseline' "$TMP/mutants.log"; then
        section "mutants: the tests fail without any mutation"
        tail -20 "$TMP/mutants.log"
        fail mutants
        return
    fi
    if [ "${n_missed:-0}" -gt 0 ]; then
        section "mutants: $n_missed change(s) to the code that no test noticed"
        head -40 "$out/missed.txt"
        echo "Each line is a bug a test should catch. Add or strengthen a test that fails on it; a test"
        echo "that uses the function as its own oracle catches nothing. GATE_MUTANTS=all checks everything."
        fail mutants
        return
    fi
    if [ "${n_caught:-0}" -eq 0 ]; then
        # Mutants were made and none was caught (all unviable or timed out): nothing shows the
        # tests can tell a wrong program from a right one.
        section "mutants: no mutant was caught"
        grep -hE . "$out/unviable.txt" "$out/timeout.txt" 2>/dev/null | head -10
        echo "None of the mutants made it to a test that failed. Write a test that checks this code's results."
        fail mutants
        return
    fi
    local slow=""
    if [ "${n_timeout:-0}" -gt 0 ]; then
        slow=", $n_timeout timed out"
        # A mutant that timed out was not judged: named, so a slow test is not mistaken for a pass.
        section "mutants that timed out (not judged)"
        head -10 "$out/timeout.txt"
    fi
    ok "mutants ok(${n_caught:-0} caught$slow, $scope)"
}

step_bench() {
    # No bench target: nothing to build, said so. With one, every target is built, so a
    # dev-dependency only the integration tests use is not taken for an unused one.
    if ! jq -e '[.packages[].targets[].kind[] | select(. == "bench")] | length > 0' "$TMP/meta.json" >/dev/null 2>&1; then
        ok "bench none(no benchmarks)"
        return
    fi
    if cargo bench --workspace --no-run --all-targets >"$TMP/bench.out" 2>&1; then
        ok "bench ok"
    else
        section "bench build"
        grep -E '^error' -A 12 "$TMP/bench.out" | head -60
        fail bench
    fi
}

# The release build of the benchmarks has a build directory of its own, so it can run while
# the tests use the main one (cargo locks a build directory for the whole of a build).
# The API docs build without a warning: a broken or private intra-doc link, a malformed code
# block, bare URLs and invalid HTML in docs fail here (clippy and the tests never see them).
step_doc() {
    if RUSTDOCFLAGS="${RUSTDOCFLAGS:-} -D warnings" cargo doc --workspace --no-deps --all-features -q >"$TMP/doc.out" 2>&1; then
        ok "doc ok"
    else
        section "doc"
        grep -E '^(error|warning)|^ *--> ' "$TMP/doc.out" | head -30
        echo "Fix the doc comment it names: link to an item that exists and is visible from there, or write the name in backticks."
        fail doc
    fi
}

# ── feature combinations ─────────────────────────────────────────────────────
# A crate with features must build with every combination of them, not only the default and
# --all-features the other steps use: a feature that compiles only next to another is a bug
# its users find. cargo-hack checks the powerset, in a build directory of its own.
features_crates() {
    jq -r '.packages[] | select([.features | keys[] | select(. != "default")] | length > 0) | .name' "$TMP/meta.json"
}

step_features() {
    local pkgs pkg args=""
    pkgs="$(features_crates)"
    if [ -z "$pkgs" ]; then
        ok "features none(no crate has features)"
        return
    fi
    have cargo-hack || { skip features "cargo-hack"; return; }
    for pkg in $pkgs; do args="$args -p $pkg"; done
    # shellcheck disable=SC2086 # one package option per word
    if CARGO_TARGET_DIR="${CARGO_TARGET_DIR:-$PWD/target}/features" cargo hack check $args \
        --feature-powerset --depth "$FEATURE_DEPTH" --all-targets >"$TMP/features.out" 2>&1; then
        ok "features ok($(printf '%s\n' "$pkgs" | wc -l | tr -d ' ') crates, powerset)"
    else
        section "features"
        grep -E '^(info: running|error)' -A 8 "$TMP/features.out" | grep -vE '^[[:space:]]*$' | tail -40
        echo "The combination after the last 'info: running' does not build: gate the code on the feature it needs."
        fail features
    fi
}

# ── published crates: API compatibility and lowest dependency versions ──────
# Only for crates that may be published (no `publish = false`): an application has no API
# to keep and no users who resolve its dependencies differently.
published_crates() {
    jq -r '.packages[] | select(.publish == null or (.publish | length > 0)) | "\(.name)\t\(.manifest_path | sub("/Cargo.toml$"; ""))"' "$TMP/meta.json"
}

# cargo-semver-checks compares each published crate's public API with the same crate at the
# merge-base with the default branch (the base the mutation step uses): a breaking change
# without a major version bump fails. A crate that did not exist there has nothing to break.
step_semver() {
    local list base pkg dir rel checked=0 new=""
    list="$(published_crates)"
    if [ -z "$list" ]; then
        ok "semver none(skipped: nothing published)"
        return
    fi
    have cargo-semver-checks || { skip semver "cargo-semver-checks"; return; }
    base="$(mutants_base)"
    if [ -z "$base" ]; then
        ok "semver none(no base branch to compare with; GATE_BASE=<branch>)"
        return
    fi
    while IFS="$(printf '\t')" read -r pkg dir; do
        [ -n "$pkg" ] || continue
        rel="$(git ls-files --full-name "$dir/Cargo.toml" 2>/dev/null)"
        if [ -z "$rel" ] || ! git cat-file -e "${base#* }:$rel" 2>/dev/null; then
            new="$new $pkg"
            continue
        fi
        if ! CARGO_TARGET_DIR="${CARGO_TARGET_DIR:-$PWD/target}/semver" cargo semver-checks check-release \
            -p "$pkg" --baseline-rev "${base#* }" --all-features >"$TMP/semver.out" 2>&1; then
            section "semver: $pkg (against ${base% *})"
            grep -vE '^[[:space:]]*(Cloning|Building|Built|Parsing|Parsed|Checking|Checked|Finished|Summary|Compiling)' "$TMP/semver.out" | grep -v '^[[:space:]]*$' | head -40
            echo "A breaking change to a published API needs a major version bump (or a compatible shape)."
            fail semver
            return
        fi
        checked=$((checked + 1))
    done <<EOF
$list
EOF
    ok "semver ok($checked against ${base% *}${new:+, new:$new})"
}

# The lowest versions the manifests allow must build: a published crate's users resolve them,
# and a `serde = "1"` that needs 1.0.200 breaks there and nowhere here. The workspace is
# copied and resolved with every direct dependency at its lowest allowed version (the dated
# nightly's -Z direct-minimal-versions), then checked with the pinned toolchain.
# The copy keeps only what a user of the published crates resolves: those crates and the
# workspace crates they reach through normal and build path dependencies are the members,
# and their dev-dependencies go (an unpublished member's or a test's loose bound is not
# this step's business).
minver_narrow() { # minver_narrow <copy> <published names, one per line>
    local copy="$1" root keep dir m
    root="$(jq -r '.workspace_root' "$TMP/meta.json")"
    keep="$(jq -r --arg names "$2" '
        (.packages | map({ key: .name, value: . }) | from_entries) as $p
        | def close(s): (s + [s[] as $n | $p[$n].dependencies[] | select(.path != null and .kind != "dev" and $p[.name] != null) | .name] | unique) as $t
            | if $t == s then s else close($t) end;
        close($names | split("\n") | map(select(. != "")))[] | $p[.].manifest_path | sub("/Cargo.toml$"; "")' "$TMP/meta.json")" || return 1
    m=""
    while IFS= read -r dir; do
        [ -n "$dir" ] || continue
        if [ "$dir" = "$root" ]; then dir="."; else dir="${dir#"$root"/}"; fi
        m="$m\"$dir\", "
        awk '/^\[/ { drop = ($0 ~ /^\[(target\..*\.)?dev-dependencies\]/) } !drop' "$copy/$dir/Cargo.toml" >"$copy/$dir/Cargo.toml.minver" &&
            mv "$copy/$dir/Cargo.toml.minver" "$copy/$dir/Cargo.toml"
    done <<EOF
$keep
EOF
    awk -v m="members = [${m%, }]" '
        /^\[/ { ws = ($0 ~ /^\[workspace\][[:space:]]*$/) }
        ws && /^(default-)?members[[:space:]]*=/ { if ($0 ~ /^members/) print m; skip = ($0 !~ /\]/); next }
        skip { if ($0 ~ /\]/) skip = 0; next }
        { print }' "$copy/Cargo.toml" >"$copy/Cargo.toml.minver" && mv "$copy/Cargo.toml.minver" "$copy/Cargo.toml"
}

step_minver() {
    local list pkg args="" copy target
    list="$(published_crates)"
    if [ -z "$list" ]; then
        ok "minver none(skipped: nothing published)"
        return
    fi
    rustup toolchain list 2>/dev/null | grep -q "^$NIGHTLY" || { skip minver "$NIGHTLY"; return; }
    copy="$TMP/minver"
    target="${CARGO_TARGET_DIR:-$PWD/target}/minver"
    mkdir -p "$copy"
    tracked -name '*' | tar --null -T - -cf - 2>/dev/null | tar -C "$copy" -xf - 2>/dev/null
    for pkg in $(printf '%s\n' "$list" | cut -f1); do args="$args -p $pkg"; done
    minver_narrow "$copy" "$(printf '%s\n' "$list" | cut -f1)" || { section "minver"; echo "could not narrow the workspace copy to the published crates"; fail minver; return; }
    if ! (cd "$copy" && rm -f Cargo.lock && cargo "+$NIGHTLY" -Z direct-minimal-versions generate-lockfile) >"$TMP/minver.out" 2>&1; then
        if [ "$MODE" != "ci" ] && grep -qiE 'failed to (fetch|download|query)|could not resolve host|offline' "$TMP/minver.out"; then
            SUMMARY="$SUMMARY · minver SKIPPED(offline)"
            return
        fi
        section "minver: resolve"
        grep -E '^error' -A 10 "$TMP/minver.out" | head -30
        echo "The lowest versions the manifests allow cannot be resolved together: raise the lower bound that conflicts."
        fail minver
        return
    fi
    # shellcheck disable=SC2086 # one package option per word
    if (cd "$copy" && CARGO_TARGET_DIR="$target" cargo check $args --all-features -q) >"$TMP/minver.out" 2>&1; then
        ok "minver ok"
    else
        section "minver"
        grep -E '^error' -A 12 "$TMP/minver.out" | head -50
        echo "A published crate does not build with the lowest dependency versions it declares: raise that lower bound in Cargo.toml."
        fail minver
    fi
}

# ── lock-free code: loom ─────────────────────────────────────────────────────
# Loom model tests (`#[cfg(loom)]`, `loom::model`) explore every interleaving of hand-written
# atomic code. Ordinary test runs never compile them, so the gate runs them with --cfg loom,
# in a build directory of its own. Under that cfg the crate's atomics are loom's, which work
# only inside loom::model: so only tests whose path names loom run (a `loom_tests` module, a
# `tests/loom*.rs` file's `loom_*` tests), and a crate where none matches fails.
step_loom() {
    local pkgs pkg n total=0
    pkgs="$(members_with_loom_tests)"
    [ -n "$pkgs" ] || return 0
    for pkg in $pkgs; do
        if ! RUSTFLAGS="--cfg loom" CARGO_TARGET_DIR="${CARGO_TARGET_DIR:-$PWD/target}/loom" \
            cargo test -p "$pkg" --release --lib --tests -q -- loom >"$TMP/loom.out" 2>&1; then
            section "loom: $pkg"
            show_test_failures "$TMP/loom.out"
            fail loom
            return
        fi
        n="$(count_passed "$TMP/loom.out")"
        if [ "$n" -eq 0 ]; then
            section "loom: $pkg"
            echo "$pkg has loom::model code but no test whose name contains 'loom' ran under --cfg loom."
            echo "Put the model tests in a module named loom_tests (or name each test loom_…), gated #[cfg(loom)]."
            fail loom
            return
        fi
        total=$((total + n))
    done
    ok "loom ok($total)"
}

# Packages whose source (src/ or tests/) holds a loom model.
members_with_loom_tests() {
    members | while IFS="$(printf '\t')" read -r name dir _role; do
        grep -rqE 'loom::model' "$dir/src" "$dir/tests" 2>/dev/null && echo "$name"
    done
}

step_bench_apart() {
    CARGO_TARGET_DIR="${CARGO_TARGET_DIR:-$PWD/target}/bench-profile" step_bench
}

step_fmt() {
    if [ "$MODE" = "ci" ]; then
        if cargo fmt --all -- --check -l >"$TMP/fmt.out" 2>&1; then
            ok "fmt ok"
        else
            section "fmt"
            head -40 "$TMP/fmt.out"
            echo "Run ./gate.sh locally: it formats on success."
            fail fmt
        fi
    elif [ -z "$FAILED" ]; then
        # Format only once everything else is green, so files are never rewritten while
        # there are still problems to edit.
        cargo fmt --all >/dev/null 2>&1 && ok "fmt ok"
    fi
}

report_escapes() {
    local n
    n="$(sources | xargs -0 grep -En '#!?\[expect\(' 2>/dev/null | wc -l | tr -d ' ')"
    echo "escapes: $n"
    [ "$n" -gt 0 ] && sources | xargs -0 grep -En '#!?\[expect\(' 2>/dev/null | head -20
    # A mutation skip is an escape too: the code under it is not held to its tests.
    n="$(sources | xargs -0 grep -En 'mutants::skip' 2>/dev/null | wc -l | tr -d ' ')"
    [ "$n" -gt 0 ] && echo "mutation skips: $n" && sources | xargs -0 grep -En 'mutants::skip' 2>/dev/null | head -20
    # A dependency excused from the unused-dependency check is an escape too.
    n="$(tracked -name 'Cargo.toml' | xargs -0 grep -l 'package\.metadata\.cargo-machete' 2>/dev/null | wc -l | tr -d ' ')"
    [ "$n" -gt 0 ] && echo "unused-dependency exceptions: in $n manifest(s)" && tracked -name 'Cargo.toml' | xargs -0 grep -n -A3 'package\.metadata\.cargo-machete' 2>/dev/null | head -20
    n="$(tracked -name '*.rs' -o -name '*.sql' -o -name 'Cargo.toml' | xargs -0 grep -l 'kit:example' 2>/dev/null | wc -l | tr -d ' ')"
    [ "$n" -gt 0 ] && echo "note: the template's example slice is still present in $n file(s) (marked kit:example)"
    return 0
}

doctor() {
    row() { if eval "$2" >/dev/null 2>&1; then echo "ok       $1"; else echo "MISSING  $1  →  $3"; fi; }
    row "pinned toolchain" "cargo --version" "rustup toolchain install"
    row "jq" "have jq" "brew install jq | apt-get install jq"
    row "cargo-deny $DENY_VERSION" "have cargo-deny" "./gate.sh setup"
    row "sqlx-cli $SQLX_CLI_VERSION" "have_sqlx" "./gate.sh setup"
    row "docker (throwaway Postgres)" "docker info" "start Docker, or export GATE_DATABASE_URL=<disposable database>"
    row "cargo-kani $KANI_VERSION" "cargo kani --version" "./gate.sh setup"
    row "cargo-fuzz $FUZZ_VERSION" "have cargo-fuzz" "./gate.sh setup"
    row "cargo-mutants $MUTANTS_VERSION" "have cargo-mutants" "./gate.sh setup"
    row "cargo-machete $MACHETE_VERSION" "have_machete" "./gate.sh setup"
    row "cargo-nextest $NEXTEST_VERSION (test runner)" "have cargo-nextest" "./gate.sh setup"
    row "cargo-hack $HACK_VERSION (feature combinations)" "have cargo-hack" "./gate.sh setup"
    row "cargo-semver-checks $SEMVER_CHECKS_VERSION (published crates)" "have cargo-semver-checks" "./gate.sh setup"
    row "cargo-llvm-cov $LLVM_COV_VERSION (./gate.sh coverage)" "have cargo-llvm-cov" "./gate.sh setup"
    row "llvm-tools (./gate.sh coverage)" "rustup component list --installed | grep -q '^llvm-tools'" "./gate.sh setup"
    row "$NIGHTLY (fuzz)" "rustup toolchain list | grep -q '^$NIGHTLY'" "./gate.sh setup"
    row "miri on $NIGHTLY (only for unsafe code)" "miri_ready" "./gate.sh setup"
    echo "tools directory: $TOOLS/bin"
}

setup() {
    # Everything goes into $TOOLS; nothing in ~/.cargo/bin is touched.
    have cargo-deny || cargo install --locked --root "$TOOLS" "cargo-deny@$DENY_VERSION" || return 1
    have_sqlx || cargo install --locked --root "$TOOLS" "sqlx-cli@$SQLX_CLI_VERSION" --no-default-features --features rustls,postgres || return 1
    have cargo-fuzz || cargo install --locked --root "$TOOLS" "cargo-fuzz@$FUZZ_VERSION" || return 1
    have cargo-mutants || cargo install --locked --root "$TOOLS" "cargo-mutants@$MUTANTS_VERSION" || return 1
    have_machete || cargo install --locked --root "$TOOLS" "cargo-machete@$MACHETE_VERSION" || return 1
    have cargo-nextest || cargo install --locked --root "$TOOLS" "cargo-nextest@$NEXTEST_VERSION" || return 1
    have cargo-hack || cargo install --locked --root "$TOOLS" "cargo-hack@$HACK_VERSION" || return 1
    have cargo-semver-checks || cargo install --locked --root "$TOOLS" "cargo-semver-checks@$SEMVER_CHECKS_VERSION" || return 1
    have cargo-llvm-cov || cargo install --locked --root "$TOOLS" "cargo-llvm-cov@$LLVM_COV_VERSION" || return 1
    # For the pinned toolchain of this checkout (rust-toolchain.toml), which coverage builds with.
    rustup component add llvm-tools || return 1
    cargo kani --version >/dev/null 2>&1 || { cargo install --locked --root "$TOOLS" "kani-verifier@$KANI_VERSION" && cargo kani setup; } || return 1
    rustup toolchain install "$NIGHTLY" --profile minimal --component miri --component rust-src || return 1
    doctor
}

case "$MODE" in
    doctor) doctor; exit 0 ;;
    setup) setup; exit $? ;;
    verified) verified; exit $? ;;
    fingerprint) tree_hash; exit 0 ;;
    mutants-scope)
        # What the mutation step would check, without building: the base and the changed files.
        scope="$(mutants_scope)"
        echo "mutants scope: $scope (against $(cat "$TMP/mutants.base" 2>/dev/null || echo "nothing: GATE_MUTANTS=all"))"
        [ "$scope" = diff ] && sed -n 's|^+++ b/||p' "$TMP/mutants.diff" | sort -u
        exit 0
        ;;
    relock) policy_hash >.gate-lock; echo "policy locked: $(cat .gate-lock)"; exit 0 ;;
    baseline)
        cargo metadata --format-version 1 --no-deps >"$TMP/meta.json" 2>/dev/null
        lint_run
        wc -l <"$TMP/problems.txt" | tr -d ' ' >.gate-baseline
        echo "lint ratchet started at $(cat .gate-baseline) problem(s); it only moves down"
        lint_histogram
        exit 0
        ;;
    full | fast | ci | arch | mutants | coverage) ;;
    *) echo "usage: ./gate.sh [arch|fast|mutants|mutants-scope|coverage|ci|verified|fingerprint|doctor|setup|relock|baseline]"; exit 2 ;;
esac

have jq || { echo "gate.sh needs jq:  brew install jq  |  apt-get install jq"; exit 2; }
# The kit's template is the source every project is copied from: building in it would
# leave build output and query data inside the kit.
if [ -f ../SKILL.md ] && [ -d ../references ] && [ "${GATE_IN_KIT:-}" != "1" ]; then
    echo "This is the kit's template, not a project. Scaffold one with scripts/new-project.sh"
    echo "and run the gate there. To check the kit itself: scripts/selftest.sh"
    exit 2
fi

if [ "$MODE" = "coverage" ]; then
    # A report, never a verdict: it has no threshold, writes no stamp and changes no file
    # outside its own build directory. Mutation testing is what holds the tests to account.
    have cargo-llvm-cov || { echo "coverage needs cargo-llvm-cov and llvm-tools: ./gate.sh setup"; exit 2; }
    if have cargo-nextest; then
        cargo llvm-cov nextest --workspace --all-features --no-tests=pass --hide-progress-bar --summary-only >"$TMP/cov.out" 2>&1
    else
        cargo llvm-cov --workspace --all-features --summary-only >"$TMP/cov.out" 2>&1
    fi
    status=$?
    if [ "$status" -ne 0 ]; then
        grep -E '^error|FAIL|panicked' -A 6 "$TMP/cov.out" | head -40
        echo "coverage: no report (the tests did not run to the end). This is not a gate result."
        exit 1
    fi
    awk '/^Filename/ { on = 1 } on' "$TMP/cov.out"
    echo "coverage report only: no threshold, no stamp. The gate's mutation step is what judges the tests."
    exit 0
fi

# One run at a time per checkout: a second one would replace the first one's database and
# both would rewrite the same files.
gate_process() { # process $1 is a gate run (read from /proc where there is no ps, as in slim containers)
    local cmd
    if [ -r "/proc/$1/cmdline" ]; then
        cmd="$(tr '\0' ' ' <"/proc/$1/cmdline" 2>/dev/null)"
    else
        cmd="$(ps -p "$1" -o command= 2>/dev/null)"
    fi
    case "$cmd" in *gate.sh*) return 0 ;; esac
    return 1
}
other="$(cat "$RUN_LOCK" 2>/dev/null)"
case "$other" in '' | *[!0-9]*) other="" ;; esac
if [ -n "$other" ] && kill -0 "$other" 2>/dev/null && gate_process "$other"; then
    echo "A gate run is already in progress in this checkout (pid $other)."
    echo "Wait for it to finish; do not start another. ./gate.sh verified shows the outcome."
    exit 3
fi
echo "$$" >"$RUN_LOCK"

step_policy
step_arch
[ "$STOP" -eq 0 ] && step_deps
if [ "$MODE" = "arch" ]; then
    # No build, no stamp: this answers "does the design hold" and nothing else.
    if [ -z "$FAILED" ]; then
        echo "ARCH PASS${SUMMARY}"
        exit 0
    fi
    echo "ARCH FAIL${SUMMARY}"
    exit 1
fi
if [ "$MODE" = "mutants" ]; then
    # No stamp: this answers "are the tests strong enough for what changed" and nothing else.
    [ -z "$FAILED" ] && step_mutants
    if [ -z "$FAILED" ]; then
        echo "MUTANTS PASS${SUMMARY}  [${SECONDS}s]"
        exit 0
    fi
    echo "MUTANTS FAIL${SUMMARY}  [${SECONDS}s]"
    exit 1
fi
[ "$STOP" -eq 0 ] && db_start
[ "$STOP" -eq 0 ] && [ "$MODE" = "ci" ] && step_fmt
lap setup
[ "$STOP" -eq 0 ] && step_lint
lap lint
[ "$STOP" -eq 0 ] && step_test
lap test
[ -z "$FAILED" ] && step_db
lap db
if [ -z "$FAILED" ] && [ "$MODE" != "fast" ]; then
    bg deny step_deny
    bg doc step_doc
    bg features step_features
    bg semver step_semver
    bg minver step_minver
    bg loom step_loom
    bg kani step_kani
    bg fuzz step_fuzz
    bg miri step_miri
    bg bench step_bench_apart
    bg mutants step_mutants
    bg_collect
    lap parallel
fi
[ "$MODE" != "ci" ] && step_fmt
lap fmt

report_escapes
echo "times:$TIMES${PARALLEL_TIMES:+ (in parallel:$PARALLEL_TIMES)}"
if [ -z "$FAILED" ]; then
    if [ -n "$RATCHET" ]; then
        VERDICT="GATE PASS (ratchet: $RATCHET lint problems left)${SUMMARY}"
    else
        VERDICT="GATE PASS${SUMMARY}"
    fi
    # Written last, after formatting: the fingerprint is of exactly what passed.
    printf '%s %s %s\n%s\n' "$(tree_hash)" "$MODE" "$(date -u +%Y-%m-%dT%H:%M:%SZ)" "$VERDICT" >"$STAMP"
    echo "$VERDICT  [${SECONDS}s]"
    exit 0
fi
rm -f "$STAMP"
if [ -n "$BLOCKED" ]; then
    # Recorded so that `verified` (and the agent hooks) can tell "blocked on a tool" from
    # "has not been run": the first needs the owner, the second needs the gate.
    printf '%s blocked %s\n%s\n' "$(tree_hash)" "$(date -u +%Y-%m-%dT%H:%M:%SZ)" "$BLOCKED" >"$STAMP"
    echo "GATE BLOCKED${SUMMARY}  [${SECONDS}s]"
    echo "$BLOCKED."
    echo "This is not a code problem: do not rewrite the query to avoid it, and never edit .sqlx/ by hand."
    echo "The repository owner runs ./gate.sh setup once and starts Docker (or sets GATE_DATABASE_URL to a"
    echo "disposable database). Fix anything else listed above, tell them exactly this, and stop."
    exit 1
fi
echo "GATE FAIL${SUMMARY}  [${SECONDS}s]"
echo "Fix what is listed above, then run ./gate.sh again."
exit 1
