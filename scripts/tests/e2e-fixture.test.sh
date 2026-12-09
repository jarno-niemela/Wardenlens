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
check "the Annex B command is exactly the ADR's" test "$(sed -n 1p "$FAKE_LOG")" = "$common -f h264 $tmp/out/testpattern-320x180.h264"
check "the MP4 command is exactly the ADR's (90 kHz timescales, fragmented)" \
  test "$(sed -n 2p "$FAKE_LOG")" = "$common -video_track_timescale 90000 -movie_timescale 90000 -movflags frag_keyframe+empty_moov+default_base_moof -f mp4 $tmp/out/testpattern-320x180.mp4"
check "the report compares with the committed mp4" bash -c "grep -q 'testpattern-320x180.mp4  \(identical to\|DIFFERS from\) the committed file' <<<\"\$1\"" _ "$out"
before=$(sha256sum "$root/crates/wardenlens-e2e/fixtures/testpattern-320x180.mp4")
out=$(PATH="$tmp/bin:$PATH" "$gen" "$root/crates/wardenlens-e2e/fixtures" 2>&1); rc=$?
check "the committed fixtures directory is refused (exit 2)" test $rc -eq 2
out=$(PATH="$tmp/bin:$PATH" "$gen" "$root/crates/wardenlens-e2e/fixtures/../fixtures/" 2>&1); rc=$?
check "the same directory by another spelling is refused" test $rc -eq 2
check "the committed mp4 is untouched" test "$before" = "$(sha256sum "$root/crates/wardenlens-e2e/fixtures/testpattern-320x180.mp4")"
out=$("$gen" 2>&1); rc=$?; check "no argument: exit 2" test $rc -eq 2
mkdir "$tmp/nobin"; ln -s "$(command -v dirname)" "$tmp/nobin/dirname"; ln -s "$(command -v mkdir)" "$tmp/nobin/mkdir"
out=$(PATH="$tmp/nobin" /bin/bash "$gen" "$tmp/out2" 2>&1); rc=$?; check "no ffmpeg: exit 1 and says so" bash -c "[[ $rc -eq 1 ]] && grep -q 'ffmpeg is not installed' <<<\"\$1\"" _ "$out"
exit $fail
