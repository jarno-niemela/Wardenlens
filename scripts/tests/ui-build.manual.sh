#!/usr/bin/env bash
# Tooling test for scripts/ui-build (ADR 0010 section 2). NOT run by scripts/gate (its name does not match
# *.test.sh): it needs the wasm32 target, wasm-bindgen-cli and a warm cargo cache, and rebuilds the UI. Task #284
# wires the UI gate step; run this by hand until then:  scripts/tests/ui-build.manual.sh
# Every failure path of the script is reached once and its exit code and message are asserted (TEST-8).
set -uo pipefail
die() { echo "FAIL: $*" >&2; exit 1; }
root=$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd -P) || die "cannot resolve the repository root"
[[ -n $root && -f $root/scripts/ui-build ]] || die "cannot find scripts/ui-build under '$root'"
cd "$root" || die "cannot enter $root"
# Everything this test creates or deletes lives under target/ui-test-sandbox. Refuse to run if that is not so.
sandbox=$root/target/ui-test-sandbox
case $sandbox in "$root/target/"?*) ;; *) die "sandbox '$sandbox' is not under $root/target/" ;; esac
[[ ! -L $root/target ]] || die "$root/target is a symlink; refusing to create the sandbox through it"
rm -rf -- "$sandbox" || die "cannot clear $sandbox"
mkdir -p "$sandbox/home" "$sandbox/cargo/registry" "$sandbox/rustup" "$sandbox/tmp" || die "cannot create the sandbox"
tmp=$sandbox/tmp
for d in "$sandbox" "$tmp" "$sandbox/home" "$sandbox/cargo" "$sandbox/rustup"; do
  [[ -n $d && -d $d && $d == "$root/target/"* ]] || die "working directory '$d' is empty or outside $root/target/"
done
trap 'rm -rf -- "$sandbox"' EXIT
# The sandbox's own copy of the registry index and crate cache: the real ~/.cargo is only ever READ (cp -a), never
# linked, so a build in the sandbox cannot write into it.
real_registry=${CARGO_HOME:-$HOME/.cargo}/registry
[[ -d $real_registry/index && -d $real_registry/cache ]] || die "no cargo registry cache at $real_registry; run: cargo fetch --locked"
cp -a "$real_registry/index" "$real_registry/cache" "$sandbox/cargo/registry/" || die "cannot copy the registry cache"
fail=0
real_wb=$(command -v wasm-bindgen || true)
case $(cargo --version 2>/dev/null) in
  "cargo 1.100.0 "*) ;;
  *) echo "FAIL: cargo --version does not print 1.100.0; the host toolchain is not usable, results would be invalid"; exit 1 ;;
esac
# The pinned toolchain's own bin directory, first on PATH: no rustup proxy is involved, so the sandboxed
# RUSTUP_HOME below is never consulted and nothing here can reach a proxy.
tc=$(rustc --print sysroot)/bin
[[ -x $tc/cargo && -x $tc/rustc ]] || { echo "FAIL: no toolchain bin directory at $tc"; exit 1; }
export PATH=$tc:$PATH
# Guard (checked at the end): the real tools are byte-identical after the suite. A fake tool must never be written
# through a link into them.
guard_files=$({ for t in cargo rustc rustup wasm-bindgen; do command -v "$t" 2>/dev/null; done; echo "$tc/cargo"; echo "$tc/rustc"; } | while read -r f; do readlink -f "$f"; done | sort -u)
guard_sum() { echo "$guard_files" | xargs sha256sum; }
guard_before=$(guard_sum)
[[ -n $real_wb ]] || { echo "FAIL: this test needs the pinned wasm-bindgen on PATH"; exit 1; }

bin() { # bin <dir>: a PATH directory with cargo and rustc but no wasm-bindgen
  rm -rf "$1"; mkdir -p "$1"
  for t in cargo rustc; do # wrappers, never symlinks: a later "> $1/$t" must not write through to the real tool
    printf '#!/bin/sh\nexec "%s" "$@"\n' "$tc/$t" >"$1/$t"; chmod +x "$1/$t"
  done
}
# run_case <name> <want-exit> <want-message-fragment> [VAR=value ...] -- uses $PATHDIR when set
run_case() {
  local name=$1 want=$2 frag=$3 rc=0 out; shift 3
  # A throwaway HOME, CARGO_HOME and RUSTUP_HOME under target/: the real ones are out of reach. The sandbox holds its
  # own copy of the registry cache (see above), so nothing is shared with ~/.cargo.
  out=$(env HOME="$sandbox/home" CARGO_HOME="$sandbox/cargo" RUSTUP_HOME="$sandbox/rustup" "$@" scripts/ui-build 2>&1) || rc=$?
  if [[ $rc -eq $want && $out == *"$frag"* ]]; then echo "ok   $name"
  else echo "FAIL $name (exit $rc, want $want; want text '$frag'): $(tail -n 3 <<<"$out")"; fail=1; fi
}
dist_sum() { find target/ui/dist -type f -print0 2>/dev/null | sort -z | xargs -0 sha256sum 2>/dev/null | sha256sum; }

dist_unchanged() { if [[ $(dist_sum) == "$good" ]]; then echo "ok   $1"; else echo "FAIL dist changed: $1"; fail=1; fi; }

# markers <dir>: the three files scripts/ui-build requires under its root (#289); the sandboxes below hold no git.
markers() {
  mkdir -p "$1/crates/wardenlens-ui" "$1/docs" || die "mkdir markers in $1"
  : >"$1/Cargo.toml"; : >"$1/crates/wardenlens-ui/Cargo.toml"; : >"$1/docs/openapi.json"
}

want_ver=$(awk '/^\[\[package\]\]/ {f=0} /^name = "wasm-bindgen"$/ {f=1; next} f && /^version = / {gsub(/"/, "", $3); print $3; exit}' Cargo.lock)

# A good build first: it warms the cache for the cases below and gives the reference dist.
run_case "good build" 0 "ui-build: ok" "PATH=$PATH"
good=$(dist_sum)
(cd target/ui/dist && ls) | grep -q '^index.html$' || { echo "FAIL good build left no index.html"; fail=1; }
[[ ! -e target/ui/dist/snippets ]] || { echo "FAIL snippets in dist"; fail=1; }
[[ ! -e target/ui/dist.tmp && ! -e target/ui/dist.old ]] || { echo "FAIL work directories left behind"; fail=1; }

# Manifest: every file's size and sha256 match, and hashed names equal the first 16 hex digits.
bad=0
while IFS=$'\t' read -r n size sha; do
  [[ $(stat -c %s "target/ui/dist/$n") == "$size" ]] || bad=1
  [[ $(sha256sum "target/ui/dist/$n" | cut -d' ' -f1) == "$sha" ]] || bad=1
  [[ $n == index.html || $n == *-"${sha:0:16}".* ]] || bad=1
done < <(sed -n 's/^ *{ "name": "\([^"]*\)", "size": \([0-9]*\), "sha256": "\([0-9a-f]*\)".*/\1\t\2\t\3/p' target/ui/dist/manifest.json)
if [[ $bad -eq 0 ]]; then echo "ok   manifest matches the files"; else echo "FAIL manifest does not match the files"; fail=1; fi
for gz in target/ui/dist/*.gz; do
  cmp -s <(gunzip -c "$gz") "${gz%.gz}" || { echo "FAIL $gz differs from its raw file"; fail=1; }
done
grep -q "content=\"$(sed -n 's/.*name="wl-bundle" content="\([0-9a-f]*\)".*/\1/p' target/ui/dist/index.html)\"" target/ui/dist/index.html \
  && echo "ok   index.html carries a bundle id"

# Step 0
run_case "HOME shorter than 5 without CARGO_HOME" 1 "set CARGO_HOME" HOME=/h CARGO_HOME=
run_case "HOME starting with a remap target" 1 "remap target" HOME=/wl-home-x CARGO_HOME=/opt/c
mkdir -p target/ui
(
  [[ ! -L target/ui/.lock ]] || exit 1
  exec 8>>target/ui/.lock
  flock -n 8 || exit 1
  fail=0
  run_case "a concurrent run" 1 "another build is running" "PATH=$PATH"
  exit "$fail"
) || fail=1

# Step 0: a symlinked target, target/ui or lock is refused, and the link's destination is not written
mkdir -p "$tmp/sym" || exit 1
for what in target target/ui target/ui-wasm target/ui/.lock; do
  r=$tmp/sym/$(tr / _ <<<"$what")
  rm -rf -- "$r"; mkdir -p "$r/scripts" "$r/dest" || exit 1
  cp scripts/ui-build "$r/scripts/ui-build"; cp rust-toolchain.toml "$r/"
  markers "$r"
  case $what in
    target) ln -s "$r/dest" "$r/target" ;;
    target/ui) mkdir "$r/target" && ln -s "$r/dest" "$r/target/ui" ;;
    target/ui-wasm) mkdir "$r/target" && ln -s "$r/dest" "$r/target/ui-wasm" ;;
    *) mkdir -p "$r/target/ui" && printf 'precious\n' >"$r/dest/f" && ln -s "$r/dest/f" "$r/target/ui/.lock" ;;
  esac
  rc=0
  out=$(cd "$r" && env HOME="$sandbox/home" CARGO_HOME="$sandbox/cargo" RUSTUP_HOME="$sandbox/rustup" "PATH=$PATH" bash scripts/ui-build 2>&1) || rc=$?
  extra=$(find "$r/dest" -mindepth 1 ! -name f | wc -l)
  if [[ $rc -eq 1 && $out == *"$what is a symlink"* && $extra -eq 0 ]] \
    && { [[ $what != target/ui/.lock ]] || [[ $(<"$r/dest/f") == precious ]]; }; then echo "ok   symlinked $what is refused"
  else echo "FAIL symlinked $what (exit $rc): $(tail -n 2 <<<"$out")"; fail=1; fi
done

# Step 0: a FIFO at the lock path is refused before it can block the open
r=$tmp/sym/fifo
rm -rf -- "$r"; mkdir -p "$r/scripts" "$r/target/ui" || exit 1
cp scripts/ui-build "$r/scripts/ui-build"; cp rust-toolchain.toml "$r/"
markers "$r"
mkfifo "$r/target/ui/.lock" || die "mkfifo"
rc=0
out=$(cd "$r" && timeout 20 env HOME="$sandbox/home" CARGO_HOME="$sandbox/cargo" RUSTUP_HOME="$sandbox/rustup" "PATH=$PATH" bash scripts/ui-build 2>&1) || rc=$?
if [[ $rc -eq 1 && $out == *"not a regular file"* ]]; then echo "ok   a FIFO lock is refused without blocking"
else echo "FAIL a FIFO lock (exit $rc; 124 means it blocked): $(tail -n 2 <<<"$out")"; fail=1; fi

# Step 0 (#289): the root comes from the script's own location, not from git. A sandbox with NO .git, NO git on PATH and
# only fake tools builds, and writes target/ui/dist inside the sandbox and nowhere else. Every fake is a new regular
# file; HOME, CARGO_HOME and RUSTUP_HOME are throwaway directories.
real_dist_before=$(dist_sum)
rustup_bin=$(command -v rustup || true)
rustup_before=$([[ -n $rustup_bin ]] && sha256sum "$(readlink -f "$rustup_bin")")
ng=$tmp/nogit
rm -rf -- "$ng"; mkdir -p "$ng/tree/scripts" "$ng/tree/crates/wardenlens-ui/style" "$ng/tree/docs" "$ng/tree/libdir" "$ng/bin" "$ng/home" "$ng/cargo" "$ng/rustup" || die "mkdir $ng"
t=$ng/tree
cp scripts/ui-build "$t/scripts/ui-build"; cp rust-toolchain.toml "$t/"
cp crates/wardenlens-ui/index.template.html "$t/crates/wardenlens-ui/"; cp crates/wardenlens-ui/style/app.css "$t/crates/wardenlens-ui/style/"
cp crates/wardenlens-ui/Cargo.toml "$t/crates/wardenlens-ui/"; cp docs/openapi.json "$t/docs/"; cp Cargo.toml "$t/"
printf '[[package]]\nname = "wasm-bindgen"\nversion = "0.2.130"\n' >"$t/Cargo.lock"
: >"$t/libdir/libstd-0.rlib"
# The PATH holds wrapper files for the plain tools the script uses (never git, never a link) and the fakes.
for tool in awk cmp cp dirname find flock grep gunzip gzip mkdir mv rm sha256sum sort stat tr cat head ls; do
  src=$(command -v "$tool") || die "no $tool on this host"
  printf '#!/bin/sh\nexec "%s" "$@"\n' "$src" >"$ng/bin/$tool"; chmod +x "$ng/bin/$tool"
done
printf '#!/bin/sh\necho "%s"\n' "$t/libdir" >"$ng/bin/rustc"
cat >"$ng/bin/cargo" <<'EOS'
#!/bin/sh
[ "$1" = metadata ] && exit 0
mkdir -p target/ui-wasm/wasm32-unknown-unknown/release
printf 'wasm-bytes end' >target/ui-wasm/wasm32-unknown-unknown/release/wardenlens-ui.wasm
EOS
cat >"$ng/bin/wasm-bindgen" <<'EOS'
#!/bin/sh
if [ "$1" = --version ]; then echo "wasm-bindgen 0.2.130"; exit 0; fi
out=$5
for a; do last=$a; done
cp "$last" "$out/wardenlens_ui_bg.wasm"
echo 'export default function init() {}' >"$out/wardenlens_ui.js"
EOS
chmod +x "$ng/bin/rustc" "$ng/bin/cargo" "$ng/bin/wasm-bindgen"
[[ ! -e $t/.git ]] || die "the no-git sandbox has a .git"
if env "PATH=$ng/bin" sh -c 'command -v git' >/dev/null 2>&1; then die "git is on the no-git PATH"; fi
outside_before=$(find "$ng" ! -path "$t" ! -path "$t/*" -print0 | sort -z | xargs -0 sha256sum -- 2>/dev/null | sha256sum)
rc=0
out=$(cd "$t" && env -i "PATH=$ng/bin" HOME="$ng/home" CARGO_HOME="$ng/cargo" RUSTUP_HOME="$ng/rustup" GIT_DIR=/nonexistent-289 \
  "$(command -v bash)" scripts/ui-build 2>&1) || rc=$?
if [[ $rc -eq 0 && $out == *"ui-build: ok"* && -f $t/target/ui/dist/manifest.json && -f $t/target/ui/dist/index.html ]]; then
  echo "ok   a tree with no .git and no git on PATH builds (GIT_DIR ignored)"
else echo "FAIL no-git build (exit $rc): $(tail -n 3 <<<"$out")"; fail=1; fi
if [[ $(dist_sum) == "$real_dist_before" ]]; then echo "ok   the no-git build wrote nothing into the real target/ui/dist"
else echo "FAIL the no-git build changed the real dist"; fail=1; fi
outside_after=$(find "$ng" ! -path "$t" ! -path "$t/*" -print0 | sort -z | xargs -0 sha256sum -- 2>/dev/null | sha256sum)
if [[ $outside_before == "$outside_after" ]]; then echo "ok   the no-git build wrote only inside the sandbox tree"
else echo "FAIL the no-git build wrote outside its tree"; fail=1; fi
# Missing markers: each one alone is refused with exit 1 and a clear message, before anything is written.
for m in Cargo.toml crates/wardenlens-ui/Cargo.toml docs/openapi.json; do
  r=$ng/missing; rm -rf -- "$r"; mkdir -p "$r/scripts" || die "mkdir $r"
  cp scripts/ui-build "$r/scripts/ui-build"; cp rust-toolchain.toml "$r/"; markers "$r"; rm -f "$r/$m"
  rc=0
  out=$(cd "$r" && env -i "PATH=$ng/bin" HOME="$ng/home" CARGO_HOME="$ng/cargo" "$(command -v bash)" scripts/ui-build 2>&1) || rc=$?
  if [[ $rc -eq 1 && $out == *"not a Wardenlens source tree: $m is missing"* && ! -e $r/target ]]; then echo "ok   missing marker $m is refused"
  else echo "FAIL missing marker $m (exit $rc): $(tail -n 2 <<<"$out")"; fail=1; fi
done
rustup_after=$([[ -n $rustup_bin ]] && sha256sum "$(readlink -f "$rustup_bin")")
if [[ $rustup_before == "$rustup_after" ]]; then echo "ok   rustup is unchanged by the no-git cases"; else echo "FAIL rustup changed"; fail=1; fi

# Step 1: a missing target (the libdir does not exist)
bin "$tmp/b1"
printf '#!/bin/sh\necho /nonexistent-libdir\n' >"$tmp/b1/rustc"; chmod +x "$tmp/b1/rustc"
run_case "missing wasm32 target" 3 "rustup target add --toolchain" "PATH=$tmp/b1:/usr/bin:/bin"

# Step 2: a missing wasm-bindgen, and one of another version
bin "$tmp/b2"
run_case "missing wasm-bindgen" 2 "cargo install --locked wasm-bindgen-cli --version $want_ver" "PATH=$tmp/b2:/usr/bin:/bin"
bin "$tmp/b3"
printf '#!/bin/sh\necho "wasm-bindgen 0.2.1"\n' >"$tmp/b3/wasm-bindgen"; chmod +x "$tmp/b3/wasm-bindgen"
run_case "wasm-bindgen of another version" 2 "needs $want_ver" "PATH=$tmp/b3:/usr/bin:/bin"

# After the build: a symlink created in the build trees is refused (a cargo wrapper plants one)
bin "$tmp/b6"
# shellcheck disable=SC2016 # the wrapper expands these itself
printf '#!/bin/sh\n"%s" "$@" || exit $?\n[ "$1" = build ] && ln -s /nonexistent-283 target/ui-wasm/planted-link\nexit 0\n' "$tc/cargo" >"$tmp/b6/cargo"; chmod +x "$tmp/b6/cargo"
printf '#!/bin/sh\nexec "%s" "$@"\n' "$real_wb" >"$tmp/b6/wasm-bindgen"; chmod +x "$tmp/b6/wasm-bindgen"
run_case "a symlink planted in target/ui-wasm" 1 "unexpected symlink in the build trees" "PATH=$tmp/b6:$PATH"
rm -f target/ui-wasm/planted-link

# Step 4: a wasm-bindgen that also writes a snippets directory is refused
bin "$tmp/b4"
cat >"$tmp/b4/wasm-bindgen" <<EOS
#!/bin/sh
if [ "\$1" = "--version" ]; then exec "$real_wb" "\$@"; fi
"$real_wb" "\$@" || exit \$?
mkdir -p "\$5/snippets"
EOS
chmod +x "$tmp/b4/wasm-bindgen"
run_case "wasm-bindgen output with snippets/" 1 "unexpected wasm-bindgen output: snippets" "PATH=$tmp/b4:/usr/bin:/bin"

# Step 7a: a .gz that does not decompress to its raw file
bin "$tmp/b5"
printf '#!/bin/sh\nexec "%s" "$@"\n' "$real_wb" >"$tmp/b5/wasm-bindgen"; chmod +x "$tmp/b5/wasm-bindgen"
printf '#!/bin/sh\nprintf x | /usr/bin/gzip -9 -n\n' >"$tmp/b5/gzip"; chmod +x "$tmp/b5/gzip"
run_case "a .gz that differs from its raw file" 1 "does not decompress to its raw file" "PATH=$tmp/b5:$PATH"

# Step 7c: each cap, lowered through the test knobs
run_case "a file over the per-file cap" 4 "bytes (cap 1000)" "PATH=$PATH" WL_UI_BUILD_TEST_MAX_FILE=1000
run_case "a bundle over the sum cap" 4 "the bundle is" "PATH=$PATH" WL_UI_BUILD_TEST_MAX_SUM=100000
run_case "too many files" 4 "too many files" "PATH=$PATH" WL_UI_BUILD_TEST_MAX_FILES=3
dist_unchanged "failed builds left the previous dist untouched"

# Step 7b: a build WITHOUT the path remap must be caught by the leak check
run_case "a build without the remap leaks paths" 1 "contains the build-host path" "PATH=$PATH" WL_UI_BUILD_NO_REMAP=1
dist_unchanged "the leaking build did not replace dist"

# Leave a good dist behind for whoever runs this next.
run_case "final good build" 0 "ui-build: ok" "PATH=$PATH"
if [[ $(guard_sum) == "$guard_before" ]]; then echo "ok   the real cargo, rustc and rustup are unchanged"
else echo "FAIL the suite changed a real toolchain binary"; fail=1; fi
exit "$fail"
