#!/usr/bin/env bash
# Tests for crates/wardenlens-e2e/fixtures/generate.sh (ADR 0011 section 8; task #473) with a FAKE ffmpeg (no real
# encode, no network): it needs an output directory, refuses the committed fixtures directory, and holds exactly the two
# ADR commands, including the #309 timescale flags on the MP4 only.
set -uo pipefail
root=$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd -P) || { echo "FAIL: cannot find the repository root"; exit 1; }
tmp=$(mktemp -d) || { echo "FAIL: mktemp -d failed"; exit 1; }
case $tmp in "${TMPDIR:-/tmp}"/?*) ;; *) echo "FAIL: '$tmp' is not under the temp root"; exit 1 ;; esac
trap 'rm -rf -- "$tmp"' EXIT
fail=0
ok()  { echo "ok   $1"; }
bad() { echo "FAIL $1"; fail=1; }
check() { local n=$1; shift; if "$@" >/dev/null 2>&1; then ok "$n"; else bad "$n"; fi; }
gen=$root/crates/wardenlens-e2e/fixtures/generate.sh
mkdir -p "$tmp/bin"
cat >"$tmp/bin/ffmpeg" <<'FAKE'
#!/usr/bin/env bash
echo "$*" >>"$FAKE_LOG"
for a; do last=$a; done
printf 'fake' >"$last"
FAKE
chmod +x "$tmp/bin/ffmpeg"
export FAKE_LOG=$tmp/log
: >"$FAKE_LOG"
out=$(PATH="$tmp/bin:$PATH" "$gen" "$tmp/out" 2>&1); rc=$?
check "generate.sh with a fresh directory: exit 0" test $rc -eq 0
check "it writes both files" bash -c "[[ -f '$tmp/out/testpattern-320x180.h264' && -f '$tmp/out/testpattern-320x180.mp4' ]]"
check "two ffmpeg runs" bash -c "[[ \$(wc -l <'$FAKE_LOG') -eq 2 ]]"
common='-hide_banner -loglevel error -y -f lavfi -i testsrc2=size=320x180:rate=10:duration=2 -c:v libx264 -profile:v baseline -level 3.0 -preset veryslow -crf 28 -pix_fmt yuv420p -g 10 -keyint_min 10 -sc_threshold 0 -bf 0 -an -fflags +bitexact -flags:v +bitexact -map_metadata -1'
# The encodes go to fresh temporary names in the output directory (renamed into place afterwards).
ann=$(sed -n 1p "$FAKE_LOG" | sed -E "s# $tmp/out/\.generate\.[A-Za-z0-9]{6}\$# TMP#")
mp4=$(sed -n 2p "$FAKE_LOG" | sed -E "s# $tmp/out/\.generate\.[A-Za-z0-9]{6}\$# TMP#")
check "the Annex B command is exactly the ADR's" test "$ann" = "$common -f h264 TMP"
check "the MP4 command is exactly the ADR's (90 kHz timescales, fragmented)" \
  test "$mp4" = "$common -video_track_timescale 90000 -movie_timescale 90000 -movflags frag_keyframe+empty_moov+default_base_moof -f mp4 TMP"
check "no temporary file is left in the output directory" bash -c "[[ -z \$(ls -A '$tmp/out' | grep '^\.generate\.') ]]"
check "the report compares with the committed mp4" bash -c "grep -q 'testpattern-320x180.mp4  \(identical to\|DIFFERS from\) the committed file' <<<\"\$1\"" _ "$out"
# The refusal and link cases run on a COPY of the script beside dummy fixtures under $tmp, never against the real
# fixtures directory, so a regression cannot reach a committed file even with a real ffmpeg on PATH.
mkdir -p "$tmp/tree/fixtures"
cp "$gen" "$tmp/tree/fixtures/generate.sh"
printf 'DUMMY-MP4' >"$tmp/tree/fixtures/testpattern-320x180.mp4"
printf 'DUMMY-H264' >"$tmp/tree/fixtures/testpattern-320x180.h264"
cgen=$tmp/tree/fixtures/generate.sh
out=$(PATH="$tmp/bin:$PATH" "$cgen" "$tmp/tree/fixtures" 2>&1); rc=$?
check "the committed fixtures directory is refused (exit 2)" test $rc -eq 2
out=$(PATH="$tmp/bin:$PATH" "$cgen" "$tmp/tree/fixtures/../fixtures/" 2>&1); rc=$?
check "the same directory by another spelling is refused" test $rc -eq 2
check "the committed fixtures are untouched by the refusals" bash -c "[[ \$(<'$tmp/tree/fixtures/testpattern-320x180.mp4') == DUMMY-MP4 && \$(<'$tmp/tree/fixtures/testpattern-320x180.h264') == DUMMY-H264 ]]"
# Run through a symlink to the script (a maintainer's ~/bin link) the fixtures directory is still the one beside the REAL
# script, so it is refused, also by a symlinked spelling of the directory; a different directory is still accepted.
mkdir -p "$tmp/links"; ln -s "$cgen" "$tmp/links/gen"; ln -s "$tmp/tree/fixtures" "$tmp/links/fixtures-alias"
out=$(PATH="$tmp/bin:$PATH" "$tmp/links/gen" "$tmp/tree/fixtures" 2>&1); rc=$?
check "through a symlinked script: the committed fixtures directory is refused (exit 2)" test $rc -eq 2
out=$(PATH="$tmp/bin:$PATH" "$tmp/links/gen" "$tmp/links/fixtures-alias" 2>&1); rc=$?
check "through a symlinked script and a symlinked directory: refused (exit 2)" test $rc -eq 2
out=$(cd "$tmp/links" && PATH="$tmp/bin:$PATH" ./gen . 2>&1); rc=$?
check "through a relative symlinked script: a different directory (the links directory) is accepted" test $rc -eq 0
check "through a symlinked script: the committed fixtures are untouched" bash -c "[[ \$(<'$tmp/tree/fixtures/testpattern-320x180.mp4') == DUMMY-MP4 && \$(<'$tmp/tree/fixtures/testpattern-320x180.h264') == DUMMY-H264 ]]"
rm -f "$tmp/links/testpattern-320x180.mp4" "$tmp/links/testpattern-320x180.h264"
# A symlink or a hard link already under an output name is replaced by the new file, never written through.
mkdir "$tmp/linkout"
ln -s "$tmp/tree/fixtures/testpattern-320x180.mp4" "$tmp/linkout/testpattern-320x180.mp4"
ln "$tmp/tree/fixtures/testpattern-320x180.h264" "$tmp/linkout/testpattern-320x180.h264"
out=$(PATH="$tmp/bin:$PATH" "$cgen" "$tmp/linkout" 2>&1); rc=$?
check "an output directory holding a symlink and a hard link to the fixtures: exit 0" test $rc -eq 0
check "neither link was written through (the fixtures are untouched)" bash -c "[[ \$(<'$tmp/tree/fixtures/testpattern-320x180.mp4') == DUMMY-MP4 && \$(<'$tmp/tree/fixtures/testpattern-320x180.h264') == DUMMY-H264 ]]"
check "the output names now hold the new files, as regular unlinked files" bash -c "
  for f in mp4 h264; do p='$tmp/linkout/testpattern-320x180.'\$f; [[ -f \$p && ! -L \$p && \$(<\$p) == fake && \$(stat -c %h \$p) -eq 1 ]] || exit 1; done"
out=$("$gen" 2>&1); rc=$?; check "no argument: exit 2" test $rc -eq 2
mkdir "$tmp/nobin"; ln -s "$(command -v dirname)" "$tmp/nobin/dirname"; ln -s "$(command -v mkdir)" "$tmp/nobin/mkdir"; ln -s "$(command -v readlink)" "$tmp/nobin/readlink"
out=$(PATH="$tmp/nobin" /bin/bash "$gen" "$tmp/out2" 2>&1); rc=$?; check "no ffmpeg: exit 1 and says so" bash -c "[[ $rc -eq 1 ]] && grep -q 'ffmpeg is not installed' <<<\"\$1\"" _ "$out"
exit $fail
