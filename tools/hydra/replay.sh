#!/usr/bin/env bash
# replay.sh — hydra's regression replay: the answers earlier trials measured, asked again of
# a build (and, with a second binary, of a baseline build), one summary line each.
#
#   tools/hydra/replay.sh <hydra-binary> [baseline-binary]
#
# Each case is a repository a trial left behind, a question, and what the trial measured. A
# repository that is gone is skipped and says so. Nothing here writes to a repository: every
# rename is a plan, every rewrite unapplied.
set -u
NEW="$1"
OLD="${2:-}"
SCRATCH=/private/tmp/claude-501/-Users-user-Desktop-rust-hyper-optimizer
XML=$SCRATCH/e5150cae-06b5-41d6-b605-22998f184ea5/scratchpad/xmlparser
SQL=$SCRATCH/a002b49c-f5e4-41b3-92b8-06deace1080c/scratchpad/sqlparser
REDIS=$SCRATCH/09d15d10-8d62-49bb-8de6-2bb7489447df/scratchpad/mini-redis
NUM=$SCRATCH/515081f5-c7e3-4217-a7b8-5c91fe2a0e83/scratchpad/trial/num-integer
MEAS=$SCRATCH/8be05576-27b6-4722-ac51-535cfd15f6b2/scratchpad/measurements
R5=$SCRATCH/763a63b9-e980-40fa-bdfb-0485455545d8/scratchpad
NUM5=$R5/r5-macros/num-integer
JSON=$R5/r5-perf/tinyjson
SESS=$R5/r6-async/tower-sessions
AVEC=$R5/r6-unsafe/arrayvec
TB=$R5/r6-proc/rust-typed-builder

# The lines of an answer that carry its counts: users, tests, places, the footer.
summary() {
    grep -E '^(used by|implemented by|doc tests|tests that reach|plan:|depth|impact|[0-9]+ items match|def |path |hydra: |refs |count |check: )|^ctx |places in|lines in' |
        sed -E 's/^(def [^ ]+).*/\1/' | cut -c1-160
}

ask() { # <expected> <repo> <args...>
    local expected="$1" repo="$2"
    shift 2
    if [ ! -d "$repo" ]; then
        echo "SKIP $* (no $repo)"
        return
    fi
    echo "== $* · measured before: $expected"
    for bin in "$NEW" $OLD; do
        local label=new
        [ "$bin" = "$OLD" ] && label=old
        "$bin" "$@" "$repo" 2>&1 | summary | sed "s/^/  $label  /"
    done
}

ask "179 tests (xmlparser test! macros)" "$XML" ctx Stream::skip_string
ask "tests reach through test! macros" "$XML" ctx Tokenizer::parse_next_impl
ask "25 places, impls at lib.rs:443 and :864" "$NUM" rename Integer::div_floor div_floor2
ask "12 generated tests call it" "$NUM" ctx Integer::div_floor
ask "users 75/77, 67 ms exact" "$SQL" ctx Parser::next_token
ask "23 users, 1,623 tests" "$SQL" ctx Dialect::is_identifier_start
ask "559 users, the enum" "$SQL" ctx Keyword
ask "5 users exact" "$REDIS" ctx server::run
ask "1 user, 13 tests" "$REDIS" ctx Db::new
ask "macro + 6 tests call it" "$MEAS" ctx Measurement::get_appropriate_units
ask "the blanket impl average.rs:56 included" "$NUM5" rename Average::average_floor avg_floor
ask "the method impl_integer_for_isize! writes" "$NUM5" ctx i8::div_floor
ask "bench -> parse -> parse_any -> parse_string" "$JSON" path bench/benches/parse.rs:6 JsonParser::parse_string
ask "format!, push, String::new on the string path" "$JSON" allocs JsonParser::parse_string
ask "9 users (concrete calls too), 3 implementations, 29 tests" "$SESS" ctx SessionStore::load
ask "10 uses exact, no AtomicBool::load" "$SESS" refs SessionStore::load
ask "3 users through the trait; 60 tests exact + by name (Drop and Clone of every ArrayVec reach it)" "$AVEC" ctx src/arrayvec.rs:819
ask "0 compile errors: declared audited, unsafe escapes reasoned (was 49 under forbid)" "$AVEC" check
ask "3750 lines in 14 files" "$AVEC" count .
ask "8 uses of the field" "$TB" refs build_method
ask "a test's own local Foo: 1 user, its test" "$TB" ctx tests/tests.rs:361
ask "4 doc tests call it" "$SESS" ctx Session::load
