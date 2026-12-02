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
: >"$tmp/libdir/libstd-0123456789abcdef.rlib"
cat >"$sb/scripts/ui-build" <<'FAKE'
#!/usr/bin/env bash
printf 'ui-build offline=%s\n' "${CARGO_NET_OFFLINE:-unset}" >>"$FAKE_LOG"
[[ ${FAKE_FAIL:-} == ui-build ]] && { echo "ui-build: wasm-bindgen is missing; run: cargo install --locked wasm-bindgen-cli --version 0.0.0" >&2; exit 2; }
exit 0
FAKE
cat >"$tmp/bin/cargo" <<'FAKE'
#!/usr/bin/env bash
printf 'cargo offline=%s %s\n' "${CARGO_NET_OFFLINE:-unset}" "$*" >>"$FAKE_LOG"
case $1 in
  clippy) [[ ${FAKE_FAIL:-} == clippy ]] && { echo "error: this is a fake clippy warning (-D warnings)" >&2; exit 101; } ;;
  test)   [[ ${FAKE_FAIL:-} == contract ]] && { echo "test result: FAILED. 0 passed; 1 failed" >&2; exit 101; } ;;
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
export FAKE_LOG=$tmp/log FAKE_LIBDIR=$tmp/libdir

# run <FAKE_FAIL value> [VAR=value ...]: sets $rc and $out; the log is $FAKE_LOG.
run() {
  local f=$1; shift; : >"$FAKE_LOG"; : >"$FAKE_LOG.rustc"
  out=$(env HOME="$tmp/home" CARGO_HOME="$tmp/cargo" RUSTUP_HOME="$tmp/rustup" PATH="$tmp/bin:$PATH" FAKE_FAIL="$f" "$@" \
    "$sb/scripts/gate-ui" 2>&1); rc=$?
}

run ""
check "all fine: exit 0" test $rc -eq 0
check "clippy runs for wasm32 with --all-targets, --locked and -D warnings" \
  grep -qxF 'cargo offline=true clippy -p wardenlens-ui --target wasm32-unknown-unknown --all-targets --all-features --locked -- -D warnings' "$FAKE_LOG"
check "the contract test runs natively" grep -qxF 'cargo offline=true test -p wardenlens-ui --all-features --locked --test contract' "$FAKE_LOG"
check "ui-build runs" grep -q "^ui-build " "$FAKE_LOG"
check "the steps run in the order clippy, contract test, ui-build" \
  bash -c "[[ \$(sed -E 's/^(cargo|ui-build) offline=true ?([a-z-]*).*/\1:\2/' '$FAKE_LOG' | tr '\n' ' ') == 'cargo:clippy cargo:test ui-build: ' ]]"

# The rustup proxy must not install a missing target: every rustc call sees RUSTUP_AUTO_INSTALL=0, even if the caller sets 1.
run "" RUSTUP_AUTO_INSTALL=1
check "rustc is called with RUSTUP_AUTO_INSTALL=0 (the target probe never downloads)" \
  bash -c "grep -qx 'rustc auto-install=0' '$FAKE_LOG.rustc' && ! grep -q 'auto-install=[^0]' '$FAKE_LOG.rustc'"
check "scripts/ui-build also exports RUSTUP_AUTO_INSTALL=0 before its probe" bash -c "
  a=\$(grep -n '^export .*RUSTUP_AUTO_INSTALL=0' '$root/scripts/ui-build' | head -1 | cut -d: -f1); b=\$(grep -n 'rustc --print target-libdir' '$root/scripts/ui-build' | head -1 | cut -d: -f1)
  [[ -n \$a && -n \$b && \$a -lt \$b ]]"

# Offline: the step sets it itself, even when the caller says otherwise.
run "" CARGO_NET_OFFLINE=false
check "offline even when the caller sets CARGO_NET_OFFLINE=false (every tool sees true)" bash -c "! grep -q 'offline=false\|offline=unset' '$FAKE_LOG' && [[ \$(grep -c 'offline=true' '$FAKE_LOG') -eq 3 ]]"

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
