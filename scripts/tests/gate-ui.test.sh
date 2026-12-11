#!/usr/bin/env bash
# Tests for the UI step of scripts/gate (scripts/gate-ui, task #284): it fails on a missing wasm32 target (naming the
# install command), a wasm32 clippy warning, a UI contract test failure and a UI build failure; it runs offline.
# Every tool is a fake written as a NEW regular file in a throwaway sandbox (never a link, never the real tree), and
# HOME, CARGO_HOME and RUSTUP_HOME are throwaway too. The real rustup proxy must be byte-identical afterwards.
set -uo pipefail
root=$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd -P) || { echo "FAIL: cannot find the repository root"; exit 1; }
# Every fake below is written under $tmp: refuse to go on unless it is a private, non-empty directory under the temp
# root (an empty $tmp would send "$tmp/bin/cargo" to /bin/cargo; as root that replaces a system tool).
tmp=$(mktemp -d) || { echo "FAIL: mktemp -d failed"; exit 1; }
case $tmp in "${TMPDIR:-/tmp}"/?*) ;; *) echo "FAIL: '$tmp' is not under the temp root '${TMPDIR:-/tmp}'"; exit 1 ;; esac
[[ -d $tmp && ! -L $tmp ]] || { echo "FAIL: '$tmp' is not a plain directory"; exit 1; }
trap 'rm -rf -- "$tmp"' EXIT
fail=0
ok()  { echo "ok   $1"; }
bad() { echo "FAIL $1"; fail=1; }
check()  { local name=$1; shift; if "$@" >/dev/null 2>&1; then ok "$name"; else bad "$name"; fi; }

rustup_real=$(command -v rustup 2>/dev/null || true)
before=$([[ -n $rustup_real ]] && sha256sum "$rustup_real" || echo none)

# The sandbox: a tree with the real script under test, a fake ui-build, a toolchain file and fake cargo/rustc.
sb=$tmp/tree; mkdir -p "$sb/scripts" "$tmp/bin" "$tmp/home" "$tmp/cargo" "$tmp/rustup" "$tmp/libdir"
cp "$root/scripts/gate-ui" "$sb/scripts/gate-ui"
cp "$root/rust-toolchain.toml" "$sb/rust-toolchain.toml"
cp "$root/scripts/libtest-guard" "$sb/scripts/libtest-guard"   # the real guard: its own cases are in libtest-guard.test.sh
mkdir -p "$sb/crates/wardenlens-e2e/baselines" "$sb/crates/wardenlens-e2e/tests/fixtures"; echo 5 >"$sb/crates/wardenlens-e2e/expected-tests.txt"
: >"$tmp/libdir/libstd-0123456789abcdef.rlib"
printf 'baseline-a' >"$sb/crates/wardenlens-e2e/baselines/a.png"; printf 'chrome-a' >"$sb/crates/wardenlens-e2e/baselines/a.chrome"
printf 'fixture' >"$sb/crates/wardenlens-e2e/tests/fixtures/chrome-blocks.png"
cat >"$sb/scripts/ui-build" <<'FAKE'
#!/usr/bin/env bash
printf 'ui-build offline=%s\n' "${CARGO_NET_OFFLINE:-unset}" >>"$FAKE_LOG"
[[ ${FAKE_FAIL:-} == ui-build ]] && { echo "ui-build: wasm-bindgen is missing; run: cargo install --locked wasm-bindgen-cli --version 0.0.0" >&2; exit 2; }
exit 0
FAKE
cat >"$tmp/bin/cargo" <<'FAKE'
#!/usr/bin/env bash
printf 'cargo offline=%s dist=%s browser=%s %s\n' "${CARGO_NET_OFFLINE:-unset}" "${WARDENLENS_UI_DIST:-unset}" "${WARDENLENS_REQUIRE_BROWSER:-unset}" "$*" >>"$FAKE_LOG"
case $1 in
  clippy) [[ ${FAKE_FAIL:-} == clippy ]] && { echo "error: this is a fake clippy warning (-D warnings)" >&2; exit 101; } ;;
  test)
    if [[ $* == *"-p wardenlens-e2e"* ]]; then
      # Canned libtest output: 0 + 3 + 2 = 5 tests; the stderr line proves the capture holds stderr too.
      echo "fake cargo stderr line (compile errors and aborts go here)" >&2
      printf 'gate=%s\n' "${WARDENLENS_E2E_GATE-unset}" >>"$FAKE_LOG.gate"
      # A bless that reached the run through cargo's [env]: the baseline directory and the fixture directory change.
      case ${FAKE_FAIL:-} in
        e2e-new-baseline) printf 'new' >"$sb_e2e/baselines/b.png" ;;
        e2e-rewrite-same-size) printf 'baseline-X' >"$sb_e2e/baselines/a.png" ;;
        e2e-rewrite-fixture) printf 'FIXTURE' >"$sb_e2e/tests/fixtures/chrome-blocks.png" ;;
        e2e-delete-baseline) rm -f "$sb_e2e/baselines/a.chrome" ;;
        e2e-link) ln -s a.png "$sb_e2e/baselines/l.png" ;;
      esac
      echo "running 0 tests"; echo "test result: ok. 0 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.00s"
      case ${FAKE_FAIL:-} in
        e2e-short) echo "running 3 tests"; echo "test result: ok. 3 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.01s"; echo "running 1 test"; echo "test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.01s" ;;
        e2e-failed) echo "running 5 tests"; echo "test result: FAILED. 4 passed; 1 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.01s"; echo "error: test failed, to rerun pass '--test x'" >&2; exit 101 ;;
        e2e-abort) echo "running 5 tests"; echo "error: test failed, to rerun pass '--test b_live'" >&2; echo "process didn't exit successfully (signal: 6, SIGABRT: process abort signal)" >&2; exit 101 ;;
        e2e-status) echo "running 5 tests"; echo "test result: ok. 5 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.01s"; exit 7 ;;
        e2e-plain-env) echo "error: failed to merge config value from \`--config\`: expected string, but found table" >&2; exit 101 ;;
        e2e-nochrome) echo "wardenlens-e2e: cannot run Chrome: not found; install Google Chrome or set WARDENLENS_CHROME (ADR 0011)" >&2; exit 101 ;;
        *) echo "running 3 tests"; echo "test result: ok. 3 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.01s"
           echo "running 2 tests"; echo "test result: ok. 2 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.01s" ;;
      esac
    else
      [[ ${FAKE_FAIL:-} == contract ]] && { echo "test result: FAILED. 0 passed; 1 failed" >&2; exit 101; }
    fi ;;
esac
exit 0
FAKE
cat >"$tmp/bin/rustc" <<'FAKE'
#!/usr/bin/env bash
[[ "$*" == "--print target-libdir --target wasm32-unknown-unknown" ]] || exit 99
printf 'rustc auto-install=%s\n' "${RUSTUP_AUTO_INSTALL:-unset}" >>"$FAKE_LOG.rustc"
echo "$FAKE_LIBDIR" # like the real rustc, exit 0 even when the directory does not exist
FAKE
chmod +x "$sb/scripts/ui-build" "$tmp/bin/cargo" "$tmp/bin/rustc"
export FAKE_LOG=$tmp/log FAKE_LIBDIR=$tmp/libdir sb_e2e=$sb/crates/wardenlens-e2e

# The e2e crate directory as the fakes leave it, restored before every run.
restore_tree() {
  rm -f "$sb_e2e/baselines/b.png" "$sb_e2e/baselines/l.png"
  printf 'baseline-a' >"$sb_e2e/baselines/a.png"; printf 'chrome-a' >"$sb_e2e/baselines/a.chrome"
  printf 'fixture' >"$sb_e2e/tests/fixtures/chrome-blocks.png"
}

# run <FAKE_FAIL value> [VAR=value ...]: sets $rc and $out; the log is $FAKE_LOG.
run() {
  local f=$1; shift; : >"$FAKE_LOG"; : >"$FAKE_LOG.rustc"; : >"$FAKE_LOG.gate"
  restore_tree
  out=$(env HOME="$tmp/home" CARGO_HOME="$tmp/cargo" RUSTUP_HOME="$tmp/rustup" PATH="$tmp/bin:$PATH" FAKE_FAIL="$f" "$@" \
    "$sb/scripts/gate-ui" 2>&1); rc=$?
}

run ""
check "all fine: exit 0" test $rc -eq 0
check "clippy runs for wasm32 with --all-targets, --locked and -D warnings" \
  grep -qxF 'cargo offline=true dist=unset browser=unset clippy -p wardenlens-ui --target wasm32-unknown-unknown --all-targets --all-features --locked -- -D warnings' "$FAKE_LOG"
check "the contract test runs natively" grep -qxF 'cargo offline=true dist=unset browser=unset test -p wardenlens-ui --all-features --locked --test contract' "$FAKE_LOG"
check "ui-build runs" grep -q "^ui-build " "$FAKE_LOG"
check "the steps run in the order clippy, contract test, ui-build" \
  bash -c "[[ \$(sed -E 's/^(cargo|ui-build) offline=true ?(dist=[^ ]* browser=[^ ]* )?([a-z-]*).*/\1:\3/' '$FAKE_LOG' | tr '\n' ' ') == 'cargo:clippy cargo:test ui-build: cargo:test ' ]]"

# The rustup proxy must not install a missing target: every rustc call sees RUSTUP_AUTO_INSTALL=0, even if the caller sets 1.
run "" RUSTUP_AUTO_INSTALL=1
check "rustc is called with RUSTUP_AUTO_INSTALL=0 (the target probe never downloads)" \
  bash -c "grep -qx 'rustc auto-install=0' '$FAKE_LOG.rustc' && ! grep -q 'auto-install=[^0]' '$FAKE_LOG.rustc'"
check "scripts/ui-build also exports RUSTUP_AUTO_INSTALL=0 before its probe" bash -c "
  a=\$(grep -n '^export .*RUSTUP_AUTO_INSTALL=0' '$root/scripts/ui-build' | head -1 | cut -d: -f1); b=\$(grep -n 'rustc --print target-libdir' '$root/scripts/ui-build' | head -1 | cut -d: -f1)
  [[ -n \$a && -n \$b && \$a -lt \$b ]]"

# Offline: the step sets it itself, even when the caller says otherwise.
run "" CARGO_NET_OFFLINE=false
check "offline even when the caller sets CARGO_NET_OFFLINE=false (every tool sees true)" bash -c "! grep -q 'offline=false\|offline=unset' '$FAKE_LOG' && [[ \$(grep -c 'offline=true' '$FAKE_LOG') -eq 4 ]]"

# wasm32 target missing: names the command, nothing else runs.
run "" FAKE_LIBDIR="$tmp/nonexistent"
check "missing wasm32 target (no directory): fails" test $rc -ne 0
check "missing wasm32 target: names 'rustup target add' and the target" bash -c "grep -qF 'rustup target add --toolchain 1.100.0 wasm32-unknown-unknown' <<<\"\$1\"" _ "$out"
check "missing wasm32 target: no cargo and no build ran" test ! -s "$FAKE_LOG"
mkdir "$tmp/emptylib"
run "" FAKE_LIBDIR="$tmp/emptylib"
check "wasm32 libdir without libstd (target half-installed): fails with the command" bash -c "[[ $rc -ne 0 ]] && grep -qF 'rustup target add' <<<\"\$1\"" _ "$out"

# Each failing stage fails the step, surfaces its own message, and stops everything after it.
run clippy
check "wasm32 clippy warning: fails" test $rc -ne 0
check "wasm32 clippy warning: its message is shown" bash -c "grep -qF 'fake clippy warning' <<<\"\$1\"" _ "$out"
check "wasm32 clippy warning: the contract test and the build did not run" bash -c "! grep -q '^cargo [^ ]* test\|^ui-build' '$FAKE_LOG'"
run contract
check "contract test failure: fails" test $rc -ne 0
check "contract test failure: its message is shown" bash -c "grep -qF 'FAILED' <<<\"\$1\"" _ "$out"
check "contract test failure: the build did not run" bash -c "! grep -q 'ui-build' '$FAKE_LOG'"
run ui-build
check "UI build failure: fails with the build's own exit code (2)" test $rc -eq 2
check "UI build failure: the wasm-bindgen install command is surfaced" bash -c "grep -qF 'cargo install --locked wasm-bindgen-cli --version' <<<\"\$1\"" _ "$out"

check "UI build failure: the e2e tests did not run" bash -c "! grep -q -- '-p wardenlens-e2e' '$FAKE_LOG'"

# The e2e step (ADR 0011 section 9, #473): after ui-build, the exact command, the bundle and the no-skip variable.
run ""
check "e2e: the exact command (--locked --tests -- --ignored), after ui-build" bash -c "
  [[ \$(tail -1 '$FAKE_LOG') == 'cargo offline=true dist=$sb/target/ui/dist browser=1 test -p wardenlens-e2e --locked --config env.WARDENLENS_UI_DIST.value=\"$sb/target/ui/dist\" --tests -- --ignored' ]]"
# #638: the bundle path is pinned on cargo's command line, so a forced `[env]` entry of a config file cannot win.
# A path with a quote and a backslash is escaped for TOML; one with a control character is refused before cargo runs.
sbq=$tmp/'q"b\s'; mkdir -p "$sbq"; cp -r "$sb/." "$sbq/"
: >"$FAKE_LOG"; restore_tree
(cd "$sbq" && env HOME="$tmp/home" CARGO_HOME="$tmp/cargo" RUSTUP_HOME="$tmp/rustup" PATH="$tmp/bin:$PATH" FAKE_FAIL="" "$sbq/scripts/gate-ui") >/dev/null 2>&1 || true
check "e2e pin: a path with a quote and a backslash is TOML-escaped in the --config value" \
  bash -c "grep -qF -- 'env.WARDENLENS_UI_DIST.value=\"$tmp/q\\\"b\\\\s/target/ui/dist\"' '$FAKE_LOG'"
sbn=$tmp/$'n\nl'; mkdir -p "$sbn"; cp -r "$sb/." "$sbn/"
: >"$FAKE_LOG"
out_n=$(cd "$sbn" && env HOME="$tmp/home" CARGO_HOME="$tmp/cargo" RUSTUP_HOME="$tmp/rustup" PATH="$tmp/bin:$PATH" FAKE_FAIL="" "$sbn/scripts/gate-ui" 2>&1); rc_n=$?
check "e2e pin: a control character in the path fails the step before cargo test runs" \
  bash -c "[[ $rc_n -ne 0 ]] && grep -qF 'control character' <<<\"\$1\" && ! grep -q -- '-p wardenlens-e2e' '$FAKE_LOG'" _ "$out_n"
rm -rf "$sbq" "$sbn"
# cargo reads a `--config` argument as a config FILE path when it exists relative to the working directory: refuse, with
# a `gate-ui:` line, before cargo test runs, for a file, a directory and a dangling symlink at exactly that path.
for kind in file dir link; do
  # The argument holds slashes, so the path is a directory chain: create it in the sandbox the way cargo would resolve it.
  : >"$FAKE_LOG"
  base="$sb/env.WARDENLENS_UI_DIST.value=\"$sb/target/ui/dist\""
  case $kind in
    file) mkdir -p "$(dirname "$base")" && : >"$base" ;;
    dir) mkdir -p "$base" ;;
    link) mkdir -p "$(dirname "$base")" && ln -s /nonexistent-target "$base" ;;
  esac
  out_p=$(cd "$sb" && env HOME="$tmp/home" CARGO_HOME="$tmp/cargo" RUSTUP_HOME="$tmp/rustup" PATH="$tmp/bin:$PATH" FAKE_FAIL="" "$sb/scripts/gate-ui" 2>&1); rc_p=$?
  check "e2e pin: a $kind at the --config argument's path is refused with a gate-ui line before cargo test" \
    bash -c "[[ $rc_p -eq 1 ]] && grep -qF 'gate-ui: ' <<<\"\$1\" && grep -qF 'config file' <<<\"\$1\" && ! grep -q -- '-p wardenlens-e2e' '$FAKE_LOG'" _ "$out_p"
  rm -rf "$sb/env.WARDENLENS_UI_DIST.value="*
done
check "e2e: the summary guard's ok line is shown" bash -c "grep -qF 'e2e guard: ok, 3 binaries, 5 tests passed (expected 5)' <<<\"\$1\"" _ "$out"
check "e2e: the cargo output is shown as it ran" bash -c "grep -qF 'running 3 tests' <<<\"\$1\"" _ "$out"
run "" WARDENLENS_REQUIRE_BROWSER=0 WARDENLENS_UI_DIST=/elsewhere
check "e2e: the step sets its own WARDENLENS_REQUIRE_BROWSER=1 and bundle path (the caller cannot turn it off)" \
  bash -c "tail -1 '$FAKE_LOG' | grep -qF 'dist=$sb/target/ui/dist browser=1 '"
# stdout alone (stderr thrown away) must still hold cargo's stderr: it is merged (2>&1) before the capture and the display.
stdout_only=$(env HOME="$tmp/home" CARGO_HOME="$tmp/cargo" RUSTUP_HOME="$tmp/rustup" PATH="$tmp/bin:$PATH" FAKE_FAIL="" "$sb/scripts/gate-ui" 2>/dev/null)
check "e2e: cargo's stderr is merged into the shown output (2>&1)" bash -c "grep -qF 'fake cargo stderr line' <<<\"\$1\"" _ "$stdout_only"
for f in e2e-short e2e-failed e2e-abort e2e-status e2e-nochrome; do
  run "$f"
  check "e2e $f: the gate-ui step fails with exit 1" test $rc -eq 1
  check "e2e $f: it is never a pass" bash -c "! grep -qF 'e2e guard: ok' <<<\"\$1\"" _ "$out"
done
run e2e-short;  check "e2e short count: rule 4 with the numbers" bash -c "grep -qF 'rule 4: 4 test(s) passed but' <<<\"\$1\"" _ "$out"
run e2e-failed; check "e2e failed test: rule 3 is named" bash -c "grep -qF 'rule 3' <<<\"\$1\"" _ "$out"
run e2e-abort;  check "e2e abort: rules 1 and 2 are named" bash -c "grep -qF 'rule 1' <<<\"\$1\" && grep -qF 'rule 2' <<<\"\$1\"" _ "$out"
run e2e-status; check "e2e: a clean summary with a non-zero cargo status fails by rule 1 (status 7 shown)" bash -c "grep -qF 'status 7' <<<\"\$1\"" _ "$out"
run e2e-plain-env
check "a plain-string [env] entry: cargo's merge error still fails the step, with a gate-ui line saying why" \
  bash -c "[[ $rc -eq 1 ]] && grep -qF 'gate-ui: cargo could not merge the pinned [env] WARDENLENS_UI_DIST table' <<<\"\$1\"" _ "$out"
run e2e-nochrome; check "missing Chrome: the harness line naming WARDENLENS_CHROME is shown unchanged" bash -c "grep -qF 'install Google Chrome or set WARDENLENS_CHROME' <<<\"\$1\"" _ "$out"
check "gate-ui has no skip: no SKIP and no switch that turns the e2e step off" bash -c "! grep -v '^ *#' '$root/scripts/gate-ui' | grep -qiE 'skip|WARDENLENS_(NO|SKIP)|E2E_OFF|\\\$\\{?[A-Z_]*(SKIP|ONLY)'"
rm "$sb/crates/wardenlens-e2e/expected-tests.txt"; run ""
check "a missing count file fails the step (rule 4)" bash -c "[[ $rc -eq 1 ]] && grep -qF 'is missing' <<<\"\$1\"" _ "$out"
echo 5 >"$sb/crates/wardenlens-e2e/expected-tests.txt"

# The tree check (#473 r3, layer b): cargo's [env] can put a bless into the test process behind gate-ui's refusal, so the
# files under the e2e crate are compared before and after the run. A run that changes any of them fails even when the
# guard says ok; one that leaves them untouched passes. The marker (layer a) is exported to the run.
run ""
check "tree check: an untouched tree passes" test $rc -eq 0
check "marker: the e2e run sees WARDENLENS_E2E_GATE=1" bash -c "[[ \$(cat '$FAKE_LOG.gate') == 'gate=1' ]]"
run "" WARDENLENS_E2E_GATE=0
check "marker: the step sets it itself whatever the caller says" bash -c "[[ \$(cat '$FAKE_LOG.gate') == 'gate=1' ]]"
for f in e2e-new-baseline e2e-rewrite-same-size e2e-rewrite-fixture e2e-delete-baseline e2e-link; do
  run "$f"
  check "tree check $f: the guard is ok but the step fails with exit 1 and a gate-ui line" bash -c "
    [[ $rc -eq 1 ]] && grep -qF 'e2e guard: ok' <<<\"\$1\" && grep -qF 'gate-ui: the e2e run changed files under crates/wardenlens-e2e' <<<\"\$1\"" _ "$out"
done
run e2e-failed
check "tree check: a failing run that changed nothing still fails by the guard (rule 3)" bash -c "[[ $rc -eq 1 ]] && grep -qF 'rule 3' <<<\"\$1\"" _ "$out"
restore_tree

# A caller's environment must not weaken the e2e step (#473 r2): these variables are refused, set at all (even empty),
# before any tool runs, with a line naming the variable. WARDENLENS_BLESS=1 would turn every screenshot mismatch into
# a passing rewrite; WARDENLENS_WRITE_PNG_FIXTURE=1 lets the PNG test write the fixture it then decodes.
for v in WARDENLENS_BLESS WARDENLENS_WRITE_PNG_FIXTURE; do
  for val in 1 0 ""; do
    run "" "$v=$val"
    check "$v='$val' is refused: exit 1 and a gate-ui line naming it" bash -c "[[ $rc -eq 1 ]] && grep -qF 'gate-ui: $v is set' <<<\"\$1\"" _ "$out"
    check "$v='$val' is refused: no cargo, no build and no e2e ran" test ! -s "$FAKE_LOG"
  done
done
run "" CI=true GITHUB_ACTIONS=true WARDENLENS_CHROME=/usr/bin/true
check "CI, GITHUB_ACTIONS and WARDENLENS_CHROME cannot weaken the run (audited): not refused, e2e runs" \
  bash -c "[[ $rc -eq 0 ]] && grep -q -- '-p wardenlens-e2e' '$FAKE_LOG'"

# The wiring in the real gate, and the toolchain file.
# The three lines are consecutive and exact: nothing can be slipped between the test step and the UI step.
check "gate: the test step, the ui step and the gate-ui call are three consecutive exact lines" bash -c "
  [[ \$(grep -A2 -xF 'step \"test\";   cargo test --workspace --all-features --locked' '$root/scripts/gate' | tr '\n' '|') == 'step \"test\";   cargo test --workspace --all-features --locked|step \"ui (wasm32)\"|scripts/gate-ui || exit 1|' ]]"
check "gate: the gate-ui call appears exactly once" bash -c "
  [[ \$(grep -c '^scripts/gate-ui || exit 1\$' '$root/scripts/gate') -eq 1 ]]"
check "gate-ui runs after the workspace test step and before the tooling tests" bash -c "
  g='$root/scripts/gate'; t=\$(grep -n '^step \"test\"' \"\$g\" | cut -d: -f1); u=\$(grep -n '^scripts/gate-ui' \"\$g\" | cut -d: -f1); k=\$(grep -n '^step \"tooling tests\"' \"\$g\" | cut -d: -f1)
  [[ -n \$t && -n \$u && -n \$k && \$t -lt \$u && \$u -lt \$k ]]"
check "the workspace clippy and test steps are unchanged (the UI crate stays in them)" bash -c "
  grep -qxF 'step \"clippy\"; cargo clippy --workspace --all-targets --all-features --locked -- -D warnings' '$root/scripts/gate' &&
  grep -qxF 'step \"test\";   cargo test --workspace --all-features --locked' '$root/scripts/gate'"
check "gate-ui is shellchecked by the gate" bash -c "grep -q 'scripts/gate scripts/gate-ui ' '$root/scripts/gate'"
check "rust-toolchain.toml lists the wasm32 target" grep -q '^targets *= *\[.*"wasm32-unknown-unknown"' "$root/rust-toolchain.toml"
check "gate-ui is a regular executable file" bash -c "[[ -f '$root/scripts/gate-ui' && ! -L '$root/scripts/gate-ui' && -x '$root/scripts/gate-ui' ]]"

after=$([[ -n $rustup_real ]] && sha256sum "$rustup_real" || echo none)
check "the real rustup is byte-identical after the suite" test "$before" = "$after"
exit $fail
