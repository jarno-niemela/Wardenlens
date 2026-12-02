#!/usr/bin/env bash
# Adversary round 1 (#283): scripts/ui-build run against FAKE tools inside a throwaway git repository, so no real
# toolchain, cache or worktree dist is touched. Every fake is a fresh file (never a link) inside the throwaway repo;
# HOME, CARGO_HOME and RUSTUP_HOME are throwaway directories; PATH holds only the fakes and /usr/bin:/bin.
set -uo pipefail
here=$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd -P)
[[ -n $here && -f $here/scripts/ui-build ]] || { echo "FAIL: cannot find scripts/ui-build"; exit 1; }
mkdir -p "$here/target"
base=$(mktemp -d "$here/target/adv283-uibuild-XXXXXX") || { echo "FAIL: mktemp"; exit 1; }
[[ -n $base && -d $base && $base == "$here/target/"* ]] || { echo "FAIL: bad work dir"; exit 1; }
trap 'rm -rf -- "$base"' EXIT
fail=0

# make_repo <dir>: a minimal repository holding just what ui-build reads.
make_repo() {
  local r=$1
  mkdir -p "$r/scripts" "$r/crates/wardenlens-ui/style" "$r/docs" "$r/fakebin"
  cp "$here/scripts/ui-build" "$r/scripts/ui-build"
  cp "$here/crates/wardenlens-ui/index.template.html" "$r/crates/wardenlens-ui/"
  cp "$here/crates/wardenlens-ui/style/app.css" "$r/crates/wardenlens-ui/style/"
  cp "$here/docs/openapi.json" "$r/docs/"
  cp "$here/rust-toolchain.toml" "$r/"
  # #289: root markers (ruled edit)
  mkdir -p "$r/crates/wardenlens-ui"; : >"$r/Cargo.toml"; : >"$r/crates/wardenlens-ui/Cargo.toml"
  printf '[[package]]\nname = "wasm-bindgen"\nversion = "0.2.130"\n' >"$r/Cargo.lock"
  git -C "$r" init -q
  mkdir -p "$r/libdir"
  : >"$r/libdir/libstd-0.rlib"
  # rustc: only --print target-libdir is asked.
  printf '#!/bin/sh\necho "%s"\n' "$r/libdir" >"$r/fakebin/rustc"
  # cargo: metadata succeeds; build writes a wasm whose bytes contain $LEAK (if set) and logs the flags.
  cat >"$r/fakebin/cargo" <<'EOS'
#!/bin/sh
[ "$1" = metadata ] && exit 0
printf '%s' "$CARGO_ENCODED_RUSTFLAGS" >"$PWD/flags.log"
mkdir -p target/ui-wasm/wasm32-unknown-unknown/release
printf 'wasm-bytes %s end' "${LEAK:-}" >target/ui-wasm/wasm32-unknown-unknown/release/wardenlens-ui.wasm
if [ -n "${BIG:-}" ]; then head -c 9000000 /dev/zero >>target/ui-wasm/wasm32-unknown-unknown/release/wardenlens-ui.wasm; fi
EOS
  # wasm-bindgen: --version, else copy the input to the two whitelisted outputs.
  cat >"$r/fakebin/wasm-bindgen" <<'EOS'
#!/bin/sh
if [ "$1" = --version ]; then echo "wasm-bindgen 0.2.130"; exit 0; fi
out=$5
for a; do last=$a; done
cp "$last" "$out/wardenlens_ui_bg.wasm"
echo 'export default function init() {}' >"$out/wardenlens_ui.js"
EOS
  chmod +x "$r/fakebin/rustc" "$r/fakebin/cargo" "$r/fakebin/wasm-bindgen"
}

# run <repo> <home> <cargo_home> [VAR=value ...]: runs ui-build in <repo>; prints its output, returns its code.
run() {
  local r=$1 h=$2 c=$3
  shift 3
  (cd "$r" && env -i PATH="$r/fakebin:/usr/bin:/bin" HOME="$h" CARGO_HOME="$c" RUSTUP_HOME="$base/rustup" \
    TMPDIR="$base/tmp" "$@" bash scripts/ui-build 2>&1)
}
mkdir -p "$base/tmp" "$base/rustup" "$base/home/.cargo"

# 0. Baseline: the fakes produce a good build, so later failures are the script's.
r=$base/r0
make_repo "$r"
if out=$(run "$r" "$base/home" "$base/home/.cargo") && [[ -f $r/target/ui/dist/manifest.json ]]; then
  echo "ok   baseline build with fake tools"
else
  echo "FAIL baseline: $out"
  fail=1
fi

# 1. A leaked HOME path is caught (TEST-8 control for case 2).
r=$base/r1
make_repo "$r"
if out=$(run "$r" "$base/home" "$base/home/.cargo" LEAK="$base/home/src/x.rs"); then
  echo "FAIL a HOME path in the wasm was not caught: $out"
  fail=1
else
  echo "ok   a HOME path in the wasm is caught"
fi

# 2. The same leak with HOME spelled with a trailing slash (a valid spelling of the same directory) must be caught
#    too: step 7b searches for "$HOME/", which then becomes "<home>//" and can never match.
r=$base/r2
make_repo "$r"
if out=$(run "$r" "$base/home/" "$base/home/.cargo" LEAK="$base/home/src/x.rs"); then
  echo "FAIL HOME with a trailing slash disables the HOME leak check: $(tail -n 1 <<<"$out")"
  fail=1
else
  echo "ok   HOME with a trailing slash still catches the leak"
fi

# 3. Same for CARGO_HOME with a trailing slash.
r=$base/r3
make_repo "$r"
if out=$(run "$r" "$base/home" "$base/home/.cargo/" LEAK="$base/home/.cargo/registry/src/x.rs"); then
  echo "FAIL CARGO_HOME with a trailing slash disables its leak check: $(tail -n 1 <<<"$out")"
  fail=1
else
  echo "ok   CARGO_HOME with a trailing slash still catches the leak"
fi

# 4. The cap knobs are documented as test-only ways to LOWER the ADR caps; a stray value must never raise them.
#    A 9 MB wasm is over the 8 MiB per-file cap of ADR 0010 section 4.
r=$base/r4
make_repo "$r"
if out=$(run "$r" "$base/home" "$base/home/.cargo" BIG=1); then
  echo "FAIL a 9 MB file passed the default cap: $out"
  fail=1
else
  echo "ok   a 9 MB file is over the default cap"
fi
r=$base/r4b
make_repo "$r"
if out=$(run "$r" "$base/home" "$base/home/.cargo" BIG=1 WL_UI_BUILD_TEST_MAX_FILE=99999999); then
  echo "FAIL WL_UI_BUILD_TEST_MAX_FILE raised the 8 MiB cap: $(tail -n 1 <<<"$out")"
  fail=1
else
  echo "ok   the knob cannot raise the per-file cap"
fi

# 5. A lock file that is a symlink must not be written through (truncated) by step 0.
r=$base/r5
make_repo "$r"
mkdir -p "$r/target/ui"
printf 'precious\n' >"$base/outside.txt"
ln -s "$base/outside.txt" "$r/target/ui/.lock"
run "$r" "$base/home" "$base/home/.cargo" >/dev/null
if [[ $(<"$base/outside.txt") == precious ]]; then
  echo "ok   a symlinked lock file is not written through"
else
  echo "FAIL step 0 truncated the target of a symlinked target/ui/.lock"
  fail=1
fi

exit "$fail"
