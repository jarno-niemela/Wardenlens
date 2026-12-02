#!/usr/bin/env bash
# Adversarial tests for scripts/gate-ui (task #284, PR #456 round 2).
# 1. The REAL rustup proxy (when installed) runs gate-ui's target probe against an EMPTY throwaway RUSTUP_HOME, with
#    the dist server and proxies pointed at a closed local port: the probe must write nothing into RUSTUP_HOME (no
#    toolchain or target install attempt, no tmp/ or update-hashes/) and must reach the "rustup target add" error.
#    cargo and scripts/ui-build are fakes written as NEW regular files in a fresh mktemp directory; the real cargo
#    never runs. HOME and CARGO_HOME are throwaway. The real rustup must be byte-identical afterwards.
set -uo pipefail
root=$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd -P) || { echo "FAIL: cannot find the repository root"; exit 1; }
tmp=$(mktemp -d) || { echo "FAIL: mktemp"; exit 1; }
[[ -n $tmp && -d $tmp && ! -L $tmp ]] || { echo "FAIL: mktemp gave no private directory"; exit 1; }
trap 'rm -rf -- "$tmp"' EXIT
fail=0
ok()  { echo "ok   $1"; }
bad() { echo "FAIL $1"; fail=1; }
check() { local name=$1; shift; if "$@" >/dev/null 2>&1; then ok "$name"; else bad "$name"; fi; }
new_file() { [[ ! -e $1 && ! -L $1 ]] || { echo "FAIL: $1 already exists; refusing to write a fake through it"; exit 1; }; }

rustup_real=$(command -v rustup 2>/dev/null || true)
before=$([[ -n $rustup_real ]] && sha256sum "$rustup_real" || echo none)

# ---------------------------------------------------------------------------------------------------------------
# 1. The real proxy, an empty RUSTUP_HOME, no network.
rustc_real=$(command -v rustc 2>/dev/null || true)
if [[ -n $rustup_real && -n $rustc_real && $(readlink -f "$rustc_real") == "$(readlink -f "$rustup_real")" ]]; then
  sb=$tmp/tree; mkdir -p "$sb/scripts" "$tmp/fbin" "$tmp/home" "$tmp/cargo" "$tmp/rustup"
  cp "$root/scripts/gate-ui" "$sb/scripts/gate-ui"
  cp "$root/rust-toolchain.toml" "$sb/rust-toolchain.toml"
  for f in "$sb/scripts/ui-build" "$tmp/fbin/cargo"; do new_file "$f"; done
  cat >"$sb/scripts/ui-build" <<'FAKE'
#!/usr/bin/env bash
echo "ui-build" >>"$FAKE_LOG"
FAKE
  cat >"$tmp/fbin/cargo" <<'FAKE'
#!/usr/bin/env bash
echo "cargo $*" >>"$FAKE_LOG"
FAKE
  chmod +x "$sb/scripts/ui-build" "$tmp/fbin/cargo"
  export FAKE_LOG=$tmp/log
  for ai in unset 1; do
    : >"$FAKE_LOG"
    envs=(env -u RUSTUP_TOOLCHAIN -u RUSTUP_AUTO_INSTALL -u RUSTUP_UPDATE_ROOT HOME="$tmp/home" CARGO_HOME="$tmp/cargo"
      RUSTUP_HOME="$tmp/rustup" RUSTUP_DIST_SERVER=http://127.0.0.1:9 RUSTUP_UPDATE_ROOT=http://127.0.0.1:9
      https_proxy=http://127.0.0.1:9 http_proxy=http://127.0.0.1:9 HTTPS_PROXY=http://127.0.0.1:9 all_proxy=http://127.0.0.1:9
      PATH="$tmp/fbin:$(dirname "$rustc_real"):/usr/bin:/bin")
    [[ $ai == unset ]] || envs+=(RUSTUP_AUTO_INSTALL="$ai")
    out=$("${envs[@]}" "$sb/scripts/gate-ui" 2>&1); rc=$?
    check "real proxy, empty RUSTUP_HOME (caller AUTO_INSTALL=$ai): gate-ui fails" test "$rc" -ne 0
    check "real proxy, empty RUSTUP_HOME (caller AUTO_INSTALL=$ai): nothing is written into RUSTUP_HOME" \
      bash -c "[[ -z \$(find '$tmp/rustup' -mindepth 1 -print -quit) ]]"
    check "real proxy, empty RUSTUP_HOME (caller AUTO_INSTALL=$ai): no sync or download was attempted" \
      bash -c "! grep -qiE 'syncing channel|download' <<<\"\$1\"" _ "$out"
    check "real proxy, empty RUSTUP_HOME (caller AUTO_INSTALL=$ai): the error names 'rustup target add'" \
      bash -c "grep -qF 'rustup target add' <<<\"\$1\"" _ "$out"
    check "real proxy, empty RUSTUP_HOME (caller AUTO_INSTALL=$ai): no cargo and no build ran" test ! -s "$FAKE_LOG"
  done
else
  ok "real proxy probe: skipped (rustc is not the rustup proxy here)"
fi

after=$([[ -n $rustup_real ]] && sha256sum "$rustup_real" || echo none)
check "the real rustup is byte-identical after the suite" test "$before" = "$after"
exit $fail
