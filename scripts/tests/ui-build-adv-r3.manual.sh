#!/usr/bin/env bash
# Adversary r3 (#283): scripts/ui-build refuses a symlinked target, target/ui and lock, but CARGO_TARGET_DIR is
# target/ui-wasm, and a symlink there sends the cargo build's writes outside the worktree. Uses fake tools only
# (plain files, never links to real ones) in a throwaway repository under target/; the real cargo is never run.
set -uo pipefail
die() { echo "FAIL: $*" >&2; exit 1; }
root=$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd -P) || die "no root"
sb=$root/target/ui-build-adv-r3
case $sb in "$root/target/"?*) ;; *) die "sandbox outside target/" ;; esac
[[ ! -L $root/target ]] || die "target is a symlink"
rm -rf -- "$sb"; mkdir -p "$sb/repo/scripts" "$sb/dest" "$sb/bin" "$sb/lib" "$sb/home" "$sb/cargo" || die "mkdir"
trap 'rm -rf -- "$sb"' EXIT
cp "$root/scripts/ui-build" "$sb/repo/scripts/"; cp "$root/rust-toolchain.toml" "$root/Cargo.lock" "$sb/repo/"
git -C "$sb/repo" init -q || die "git init"
# #289: root markers (ruled edit)
mkdir -p "$sb/repo/crates/wardenlens-ui" "$sb/repo/docs"; : >"$sb/repo/Cargo.toml"; : >"$sb/repo/crates/wardenlens-ui/Cargo.toml"; cp "$root/docs/openapi.json" "$sb/repo/docs/"
touch "$sb/lib/libstd-x.rlib"
want=$(awk '/^\[\[package\]\]/ {f=0} /^name = "wasm-bindgen"$/ {f=1; next} f && /^version = / {gsub(/"/, "", $3); print $3; exit}' "$root/Cargo.lock")
printf '#!/bin/sh\necho %s\n' "$sb/lib" >"$sb/bin/rustc"
# shellcheck disable=SC2016 # the fake cargo expands these itself
printf '#!/bin/sh\n[ "$1" = metadata ] && exit 0\ntouch "$CARGO_TARGET_DIR/written-by-build"\nexit 1\n' >"$sb/bin/cargo"
printf '#!/bin/sh\necho "wasm-bindgen %s"\n' "$want" >"$sb/bin/wasm-bindgen"
chmod +x "$sb/bin/"*
mkdir -p "$sb/repo/target"; ln -s "$sb/dest" "$sb/repo/target/ui-wasm"
out=$(cd "$sb/repo" && env -i HOME="$sb/home" CARGO_HOME="$sb/cargo" PATH="$sb/bin:/usr/bin:/bin" bash scripts/ui-build 2>&1); rc=$?
if [[ -e $sb/dest/written-by-build ]]; then
  echo "FAIL symlinked target/ui-wasm: the build wrote through it (exit $rc): $(tail -n 1 <<<"$out")"; exit 1
fi
if [[ $rc -eq 1 && $out == *"target/ui-wasm is a symlink"* ]]; then echo "ok   symlinked target/ui-wasm is refused"; exit 0; fi
echo "FAIL symlinked target/ui-wasm (exit $rc): $(tail -n 1 <<<"$out")"; exit 1
