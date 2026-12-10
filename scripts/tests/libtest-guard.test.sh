#!/usr/bin/env bash
# Tests for scripts/libtest-guard (ADR 0011 section 9; task #473) on canned libtest captures: the adversary's abort
# capture (a `b_live` binary that calls process::abort()), 0 passed, N-1, N+1, one failed, a missing or malformed count
# file, the singular `running 1 test` line, an unmatched `running` line. Pure text: no cargo, no Chrome, no network.
set -uo pipefail
root=$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd -P) || { echo "FAIL: cannot find the repository root"; exit 1; }
tmp=$(mktemp -d) || { echo "FAIL: mktemp -d failed"; exit 1; }
case $tmp in "${TMPDIR:-/tmp}"/?*) ;; *) echo "FAIL: '$tmp' is not under the temp root"; exit 1 ;; esac
trap 'rm -rf -- "$tmp"' EXIT
guard=$root/scripts/libtest-guard
fail=0
ok()  { echo "ok   $1"; }
bad() { echo "FAIL $1"; fail=1; }

# run <exit status> <count file or "-" for none> <capture file>: sets $rc and $out (stdout and stderr together).
run() { out=$("$guard" "$1" "$2" "$3" 2>&1); rc=$?; }
expect() { # expect <name> <rc> <pattern that must be in the output, or ''>
  local name=$1 want=$2 pat=$3
  if [[ $rc -ne $want ]]; then bad "$name (exit $rc, want $want: $out)"; return; fi
  if [[ -n $pat && $out != *"$pat"* ]]; then bad "$name (output lacks '$pat': $out)"; return; fi
  ok "$name"
}
# shellcheck disable=SC2329 # called through assert
has() { [[ $out == *"$1"* ]]; }
# shellcheck disable=SC2329 # called through assert
lacks() { [[ $out != *"$1"* ]]; }
assert() { local n=$1; shift; if "$@"; then ok "$n"; else bad "$n: $out"; fi; }
count() { printf '%s\n' "$1" >"$tmp/count"; }
cap() { cat >"$tmp/cap"; }

good() { printf '%s\n' \
  'running 0 tests' '' 'test result: ok. 0 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.00s' '' \
  'running 3 tests' 'test a ... ok' 'test b ... ok' 'test c ... ok' '' \
  'test result: ok. 3 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 4.10s' '' \
  'running 2 tests' 'test d ... ok' 'test e ... ok' '' \
  'test result: ok. 2 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 1.90s'; }

good | cap; count 5
run 0 "$tmp/count" "$tmp/cap"; expect "all fine (5 of 5, status 0): exit 0" 0 "5 tests passed"
# stdin works too
out=$("$guard" 0 "$tmp/count" <"$tmp/cap" 2>&1); rc=$?; expect "the capture on stdin: exit 0" 0 ""
out=$("$guard" 0 "$tmp/count" - <"$tmp/cap" 2>&1); rc=$?; expect "the capture as '-': exit 0" 0 ""

# Rule 1: the exit status.
run 101 "$tmp/count" "$tmp/cap"; expect "non-zero cargo status with a clean summary: rule 1" 1 "rule 1: cargo test exited with status 101"
run 0 "$tmp/count" "$tmp/nonexistent"; expect "unreadable capture: exit 1" 1 "cannot read the capture"

# The adversary's abort capture: rules 1 and 2.
cat >"$tmp/cap" <<'X'
running 0 tests

test result: ok. 0 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.00s

running 3 tests
test a ... ok
test b ... ok
test c ... ok

test result: ok. 3 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.01s

running 2 tests
error: test failed, to rerun pass '--test b_live'

Caused by:
  process didn't exit successfully: `/x/b_live-1234 --ignored` (signal: 6, SIGABRT: process abort signal)
X
run 101 "$tmp/count" "$tmp/cap"
expect "abort capture: exit 1" 1 ""
assert "abort capture: rule 1 named" has "rule 1"; assert "abort capture: rule 2 named" has "rule 2"
assert "abort capture: the numbers are shown" has "3 running line(s) and 2 result line(s); 1 running line(s) without a result"
# The abort capture with a (wrongly) zero status still fails by rule 2 alone: an unmatched running line.
run 0 "$tmp/count" "$tmp/cap"; expect "abort capture, status 0: rule 2 still fails it" 1 "rule 2"
assert "abort capture, status 0: rule 1 is not blamed" lacks "rule 1"

# Rule 4: the counts.
printf '%s\n' 'running 0 tests' '' 'test result: ok. 0 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.00s' | cap
run 0 "$tmp/count" "$tmp/cap"; expect "0 passed (every filter matched nothing): rule 4" 1 "rule 4: 0 test(s) passed but"
good | cap
count 6; run 0 "$tmp/count" "$tmp/cap"; expect "N-1 ran (the file says 6, 5 passed): rule 4" 1 "5 test(s) passed but '$tmp/count' says 6"
count 4; run 0 "$tmp/count" "$tmp/cap"; expect "N+1 ran (the file says 4, 5 passed): rule 4" 1 "5 test(s) passed but '$tmp/count' says 4"
for r in 1 2 3; do assert "count mismatch does not blame rule $r" lacks "rule $r"; done
# A missing or malformed count file is a failure, not a default.
rm -f "$tmp/count"; run 0 "$tmp/count" "$tmp/cap"; expect "missing count file: rule 4" 1 "rule 4: the count file '$tmp/count' is missing"
for v in '' '0' '05' '-5' '5 ' ' 5' '5.0' 'five' '0x5'; do
  printf '%s\n' "$v" >"$tmp/count"; run 0 "$tmp/count" "$tmp/cap"; expect "count file '$v': rule 4 (not a positive decimal)" 1 "rule 4: the count file"
done
printf '5\n6\n' >"$tmp/count"; run 0 "$tmp/count" "$tmp/cap"; expect "count file with two lines: rule 4" 1 "one line"
: >"$tmp/count"; run 0 "$tmp/count" "$tmp/cap"; expect "empty count file: rule 4" 1 "one line"
printf '5' >"$tmp/count"; run 0 "$tmp/count" "$tmp/cap"; expect "count file without a final newline is still one line: exit 0" 0 ""

# Rule 3: a failed test, an ignored-only or otherwise odd result line.
count 5
good | sed 's/^test result: ok. 3 passed; 0 failed;/test result: FAILED. 2 passed; 1 failed;/' | cap
run 101 "$tmp/count" "$tmp/cap"; expect "one failed: rule 3" 1 "rule 3: 1 test result line(s)"
run 0 "$tmp/count" "$tmp/cap"; expect "one failed, status 0 (a lying exit): still rule 3" 1 "rule 3"
good | sed 's/^test result: ok. 3 passed; 0 failed;/test result: ok. 3 passed; 1 failed;/' | cap
run 0 "$tmp/count" "$tmp/cap"; expect "'ok.' with a failed count: rule 3" 1 "rule 3"
good | sed 's/^test result: ok. 3 passed; 0 failed;/test result: ok. 2 passed; 0 failed;/' | cap
run 0 "$tmp/count" "$tmp/cap"; expect "one test missing from a binary: rule 4" 1 "rule 4: 4 test(s) passed"

# Rule 2: the singular line, and unmatched or stray lines.
printf '%s\n' 'running 1 test' 'test a ... ok' '' 'test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.01s' | cap
count 1; run 0 "$tmp/count" "$tmp/cap"; expect "'running 1 test' (singular) paired with its result: exit 0" 0 ""
printf '%s\n' 'running 1 test' 'test a ... ok' '' 'test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.01s' \
  'running 1 test' 'test b ... ok' | cap
count 1; run 0 "$tmp/count" "$tmp/cap"; expect "a trailing 'running 1 test' with no result (the sum equals the file): rule 2" 1 "rule 2"
printf '%s\n' 'running 1 test' 'running 2 tests' 'test a ... ok' 'test b ... ok' '' 'test result: ok. 2 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.01s' | cap
count 2; run 0 "$tmp/count" "$tmp/cap"; expect "two running lines before one result: rule 2" 1 "rule 2"
printf '%s\n' 'running 1 test' 'running 1 test' 'test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.01s' \
  'test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.01s' | cap
count 2; run 0 "$tmp/count" "$tmp/cap"; expect "equal counts but out of order (running, running, result, result): rule 2" 1 "rule 2"
printf '%s\n' 'test result: ok. 2 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.01s' | cap
run 0 "$tmp/count" "$tmp/cap"; expect "a result with no running line: rule 2" 1 "rule 2"
printf '%s\n' 'running 2 tests' '' 'test result: ok. 2 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.01s' \
  'test result: ok. 3 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.01s' | cap
count 5; run 0 "$tmp/count" "$tmp/cap"; expect "two results for one running line (the sum equals the file): rule 2" 1 "rule 2"
: >"$tmp/cap"; count 1; run 0 "$tmp/count" "$tmp/cap"; expect "an empty capture: rule 4" 1 "rule 4"
# The singular pattern is exact: 'running 1 tests', 'running a test' and an indented line are not running lines, so
# the real result line is then stray (rule 2).
printf '%s\n' 'running  1 test' 'test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.01s' | cap
run 0 "$tmp/count" "$tmp/cap"; expect "a malformed running line does not open a binary: rule 2" 1 "rule 2"

# Usage errors.
out=$("$guard" 2>&1); rc=$?; expect "no arguments: exit 2" 2 "usage"
out=$("$guard" abc "$tmp/count" "$tmp/cap" 2>&1); rc=$?; expect "a non-numeric status: exit 2" 2 "not a number"

# Wrap-around: bash arithmetic wraps at 2^64, so an unbounded count or status could equal a sum it does not (#473 r2).
res() { printf 'test result: ok. %s passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.01s\n' "$1"; }
{ echo 'running 300 tests'; res 300; } | cap
count 18446744073709551916; run 0 "$tmp/count" "$tmp/cap"; expect "a count of 2^64+300 against 300 passed: rule 4" 1 "rule 4"
count 18446744073709551617; run 0 "$tmp/count" "$tmp/cap"; expect "a count of 2^64+1: rule 4" 1 "rule 4"
count 99999999999999999999; run 0 "$tmp/count" "$tmp/cap"; expect "a 20-digit count: rule 4" 1 "rule 4"
count 1000000; run 0 "$tmp/count" "$tmp/cap"; expect "a 7-digit count: rule 4" 1 "rule 4"
count 999999; run 0 "$tmp/count" "$tmp/cap"; expect "a 6-digit count that is not the sum: rule 4" 1 "rule 4"
{ echo 'running 1 test'; res 18446744073709551916; } | cap
count 300; run 0 "$tmp/count" "$tmp/cap"; expect "a passed number of 2^64+300 against a count of 300: rule 3" 1 "rule 3"
{ echo 'running 1 test'; res 1000000; } | cap
count 999999; run 0 "$tmp/count" "$tmp/cap"; expect "a 7-digit passed number is not ok.: rule 3" 1 "rule 3"
{ echo 'running 1 test'; res 999999; } | cap
count 999999; run 0 "$tmp/count" "$tmp/cap"; expect "a 6-digit passed number equal to a 6-digit count: exit 0" 0 "999999 tests passed"
{ echo 'running 300 tests'; res 300; } | cap
count 300; run 18446744073709551616 "$tmp/count" "$tmp/cap"; expect "a status of 2^64 (would wrap to 0): exit 2" 2 "not a number"
run 1000 "$tmp/count" "$tmp/cap"; expect "a 4-digit status: exit 2" 2 "not a number"
run 255 "$tmp/count" "$tmp/cap"; expect "a 3-digit nonzero status: rule 1" 1 "rule 1"

# The guard never evaluates the capture: a hostile line does nothing.
printf '%s\n' 'running 1 test' "\$(touch $tmp/pwned)" "\`touch $tmp/pwned\`" 'test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.01s' | cap
count 1; run 0 "$tmp/count" "$tmp/cap"; expect "a hostile capture line: still exit 0" 0 ""
assert "a hostile capture line is never evaluated" test ! -e "$tmp/pwned"

# The committed count file.
cf=$root/crates/wardenlens-e2e/expected-tests.txt
# shellcheck disable=SC2016 # the inner shell expands these
assert "expected-tests.txt is one positive integer" bash -c '[[ -f $1 && $(grep -c "" "$1") -eq 1 && $(<"$1") =~ ^[1-9][0-9]*$ ]]' _ "$cf"
# shellcheck disable=SC2016 # the inner shell expands these
assert "libtest-guard is a regular executable" bash -c '[[ -x $1 && ! -L $1 ]]' _ "$guard"
exit $fail
