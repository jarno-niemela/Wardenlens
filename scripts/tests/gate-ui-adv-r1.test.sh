#!/usr/bin/env bash
# Adversarial tests for scripts/gate-ui and its wiring in scripts/gate (task #284, PR #456 round 1).
# Every tool is a fake written as a NEW regular file inside a fresh mktemp directory (never a link, never the real
# tree); HOME, CARGO_HOME and RUSTUP_HOME are throwaway. Nothing here runs the real cargo, rustc or rustup.
set -uo pipefail
root=$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd -P) || { echo "FAIL: cannot find the repository root"; exit 1; }
tmp=$(mktemp -d) || { echo "FAIL: mktemp"; exit 1; }
[[ -n $tmp && -d $tmp && ! -L $tmp ]] || { echo "FAIL: mktemp gave no private directory"; exit 1; }
trap 'rm -rf -- "$tmp"' EXIT
fail=0
ok()  { echo "ok   $1"; }
bad() { echo "FAIL $1"; fail=1; }
check() { local name=$1; shift; if "$@" >/dev/null 2>&1; then ok "$name"; else bad "$name"; fi; }

rustup_real=$(command -v rustup 2>/dev/null || true)
before=$([[ -n $rustup_real ]] && sha256sum "$rustup_real" || echo none)

# new_file <path>: refuses anything that already exists (a link, above all) before a fake is written there.
new_file() { [[ ! -e $1 && ! -L $1 ]] || { echo "FAIL: $1 already exists; refusing to write a fake through it"; exit 1; }; }

# ---------------------------------------------------------------------------------------------------------------
# 1. The wasm32 check must not let the rustup proxy install the target.
# Measured on this host (rustup 1.29.3): in a directory whose rust-toolchain.toml lists `targets`, running the
# `rustc` proxy for an installed toolchain that lacks a listed target makes rustup SYNC THE CHANNEL AND INSTALL the
# target ("info: syncing channel updates for 1.100.0-..."; it creates RUSTUP_HOME/tmp and update-hashes and
# downloads). It does not when RUSTUP_AUTO_INSTALL=0, when the toolchain is named explicitly (`rustc +1.100.0`) or
# when RUSTUP_TOOLCHAIN is set. So gate-ui's step 1 is not read-only and its "missing target" error is unreachable
# online. This fake rustc emulates exactly that measured behaviour.
sb=$tmp/tree; mkdir -p "$sb/scripts" "$tmp/bin" "$tmp/home" "$tmp/cargo" "$tmp/rustup"
cp "$root/scripts/gate-ui" "$sb/scripts/gate-ui"
cp "$root/rust-toolchain.toml" "$sb/rust-toolchain.toml"
for f in "$sb/scripts/ui-build" "$tmp/bin/cargo" "$tmp/bin/rustc"; do new_file "$f"; done
cat >"$sb/scripts/ui-build" <<'FAKE'
#!/usr/bin/env bash
echo "ui-build" >>"$FAKE_LOG"
FAKE
cat >"$tmp/bin/cargo" <<'FAKE'
#!/usr/bin/env bash
echo "cargo $*" >>"$FAKE_LOG"
exit 0
FAKE
cat >"$tmp/bin/rustc" <<'FAKE'
#!/usr/bin/env bash
explicit=0
if [[ ${1:-} == +* ]]; then explicit=1; shift; fi
[[ "$*" == "--print target-libdir --target wasm32-unknown-unknown" ]] || exit 99
if [[ $explicit -eq 0 && -z ${RUSTUP_TOOLCHAIN:-} && ${RUSTUP_AUTO_INSTALL:-1} != 0 && -f rust-toolchain.toml ]] \
   && grep -q '^targets.*wasm32-unknown-unknown' rust-toolchain.toml && [[ ! -e $FAKE_LIBDIR/libstd-fake.rlib ]]; then
  echo "info: syncing channel updates for 1.100.0-x86_64-unknown-linux-gnu" >&2
  echo "rustup-install wasm32-unknown-unknown" >>"$FAKE_LOG"
  mkdir -p "$FAKE_LIBDIR" && : >"$FAKE_LIBDIR/libstd-fake.rlib"
fi
echo "$FAKE_LIBDIR"
FAKE
chmod +x "$sb/scripts/ui-build" "$tmp/bin/cargo" "$tmp/bin/rustc"
export FAKE_LOG=$tmp/log

run_ui() { # run_ui <libdir> [VAR=value ...]: sets $rc and $out
  local lib=$1; shift; : >"$FAKE_LOG"
  out=$(env -u RUSTUP_TOOLCHAIN -u RUSTUP_AUTO_INSTALL HOME="$tmp/home" CARGO_HOME="$tmp/cargo" RUSTUP_HOME="$tmp/rustup" \
    PATH="$tmp/bin:$PATH" FAKE_LIBDIR="$lib" "$@" "$sb/scripts/gate-ui" 2>&1); rc=$?
}

run_ui "$tmp/missing-target"
check "missing wasm32 target: gate-ui fails" test "$rc" -ne 0
check "missing wasm32 target: the rustup proxy is never allowed to install it (no network, no RUSTUP_HOME write)" \
  bash -c "! grep -q '^rustup-install' '$FAKE_LOG'"
check "missing wasm32 target: the error names 'rustup target add' (reachable even when rustup could download)" \
  bash -c "grep -qF 'rustup target add' <<<\"\$1\"" _ "$out"

# ---------------------------------------------------------------------------------------------------------------
# 2. A missing tool or file never ends as a PASS.
mkdir -p "$tmp/okdir"; : >"$tmp/okdir/libstd-fake.rlib"
nocargo=$tmp/nocargo; mkdir -p "$nocargo"; new_file "$nocargo/rustc"; cp "$tmp/bin/rustc" "$nocargo/rustc"
: >"$FAKE_LOG"
out=$(env HOME="$tmp/home" CARGO_HOME="$tmp/cargo" RUSTUP_HOME="$tmp/rustup" PATH="$nocargo:/usr/bin:/bin" \
  FAKE_LIBDIR="$tmp/okdir" "$sb/scripts/gate-ui" 2>&1); rc=$?
check "no cargo on PATH: gate-ui fails" test "$rc" -ne 0
check "no cargo on PATH: ui-build did not run" bash -c "! grep -q '^ui-build' '$FAKE_LOG'"

: >"$FAKE_LOG"
out=$(env HOME="$tmp/home" CARGO_HOME="$tmp/cargo" RUSTUP_HOME="$tmp/rustup" PATH="$tmp/nocargo-norustc:/usr/bin:/bin" \
  "$sb/scripts/gate-ui" 2>&1); rc=$?
if command -v rustc >/dev/null 2>&1 && [[ $(command -v rustc) == /usr/bin/rustc || $(command -v rustc) == /bin/rustc ]]; then
  ok "no rustc on PATH: skipped (a system rustc is installed)"
else
  check "no rustc on PATH: gate-ui fails" test "$rc" -ne 0
  check "no rustc on PATH: nothing ran" test ! -s "$FAKE_LOG"
fi

sb2=$tmp/tree2; mkdir -p "$sb2/scripts"; cp "$root/scripts/gate-ui" "$sb2/scripts/gate-ui"; cp "$root/rust-toolchain.toml" "$sb2/rust-toolchain.toml"
run_nob() { : >"$FAKE_LOG"; out=$(env HOME="$tmp/home" CARGO_HOME="$tmp/cargo" RUSTUP_HOME="$tmp/rustup" PATH="$tmp/bin:$PATH" \
  FAKE_LIBDIR="$tmp/okdir" "$sb2/scripts/gate-ui" 2>&1); rc=$?; }
run_nob
check "scripts/ui-build missing: gate-ui fails (the build step is not skipped)" test "$rc" -ne 0
rm -f "$sb2/rust-toolchain.toml"
run_nob
check "rust-toolchain.toml missing: gate-ui fails" test "$rc" -ne 0

# ---------------------------------------------------------------------------------------------------------------
# 3. The real gate's wiring, run behaviourally in a sandbox repository: a failing gate-ui fails the gate in both modes
# and nothing after it runs; a passing gate-ui lets the gate continue. Fake cargo; real git on a throwaway repo only.
g=$tmp/gate-repo; mkdir -p "$g/scripts/lib" "$tmp/gbin"
cp "$root/scripts/gate" "$g/scripts/gate"; cp "$root/scripts/lib/vault.sh" "$g/scripts/lib/vault.sh"
new_file "$g/scripts/gate-ui"; new_file "$tmp/gbin/cargo"
cat >"$g/scripts/gate-ui" <<'FAKE'
#!/usr/bin/env bash
echo "gate-ui" >>"$FAKE_LOG"
exit "${FAKE_GATE_UI_RC:-0}"
FAKE
cat >"$tmp/gbin/cargo" <<'FAKE'
#!/usr/bin/env bash
echo "cargo $*" >>"$FAKE_LOG"
exit 0
FAKE
chmod +x "$g/scripts/gate-ui" "$tmp/gbin/cargo"
genv=(env -u GIT_DIR -u GIT_WORK_TREE -u GIT_INDEX_FILE -u GIT_COMMON_DIR -u GITHUB_ACTIONS -u WARDENLENS_VAULT
  HOME="$tmp/home" CARGO_HOME="$tmp/cargo" RUSTUP_HOME="$tmp/rustup" GIT_CONFIG_GLOBAL=/dev/null GIT_CONFIG_NOSYSTEM=1
  PATH="$tmp/gbin:$PATH")
"${genv[@]}" git -C "$g" init -q && "${genv[@]}" git -C "$g" config core.hooksPath .githooks
for mode in "" --quick; do
  : >"$FAKE_LOG"
  out=$(cd "$g" && "${genv[@]}" FAKE_GATE_UI_RC=3 scripts/gate $mode 2>&1); rc=$?
  check "gate ${mode:-(full)}: a failing gate-ui fails the gate" test "$rc" -ne 0
  check "gate ${mode:-(full)}: a failing gate-ui never prints PASS" bash -c "! grep -q 'gate: PASS' <<<\"\$1\"" _ "$out"
  check "gate ${mode:-(full)}: gate-ui ran after fmt, clippy and test" bash -c "[[ \$(cut -d' ' -f1,2 '$FAKE_LOG' | tr '\n' '|') == 'cargo fmt|cargo clippy|cargo test|gate-ui|' ]]"
  : >"$FAKE_LOG"
  out=$(cd "$g" && "${genv[@]}" FAKE_GATE_UI_RC=0 scripts/gate $mode 2>&1); rc=$?
  check "gate ${mode:-(full)}: a passing gate-ui lets the gate reach the vault scan" bash -c "grep -q '== vault scan' <<<\"\$1\"" _ "$out"
done

# ---------------------------------------------------------------------------------------------------------------
# 4. The new tooling test must never write its fake cargo/rustc outside a private directory. When mktemp fails,
# scripts/tests/gate-ui.test.sh continues with tmp="" and writes "/bin/cargo" and "/bin/rustc" (on a usrmerge
# system /bin -> usr/bin, so as root that replaces /usr/bin/rustc: the #2026-12-01 clobber class). Run it only
# where that write cannot succeed (not root, / and /bin not writable); else check the guard statically.
if [[ $EUID -ne 0 && ! -w / && ! -w /bin && ! -w /usr/bin ]]; then
  out=$(env TMPDIR="$tmp/no-such-dir" bash "$root/scripts/tests/gate-ui.test.sh" 2>&1); rc=$?
  check "gate-ui.test.sh with mktemp failing: it stops" test "$rc" -ne 0
  check "gate-ui.test.sh with mktemp failing: it never tries to write /bin/cargo or /bin/rustc" \
    bash -c "! grep -qE '/bin/(cargo|rustc)' <<<\"\$1\"" _ "$out"
  check "gate-ui.test.sh with mktemp failing: it never tries to write at the filesystem root (/tree, /libdir, /log)" \
    bash -c "! grep -qE \"(^|[ '])/(tree|libdir|log|emptylib)\" <<<\"\$1\"" _ "$out"
else
  check "gate-ui.test.sh guards mktemp (static: root or a writable /bin here)" \
    grep -qE '^tmp=\$\(mktemp -d\) *\|\| *\{? *(echo[^;]*; *)?exit' "$root/scripts/tests/gate-ui.test.sh"
fi

after=$([[ -n $rustup_real ]] && sha256sum "$rustup_real" || echo none)
check "the real rustup is byte-identical after the suite" test "$before" = "$after"
exit $fail
