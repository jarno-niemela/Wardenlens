#!/usr/bin/env bash
# Regenerates the synthetic video fixture of ADR 0011 section 8 (ffmpeg's testsrc2 pattern, no site footage).
# Usage: fixtures/generate.sh <output-directory>      (a MAINTAINER tool: ffmpeg is never a gate dependency)
# It writes testpattern-320x180.h264 (Annex B) and testpattern-320x180.mp4 (fragmented MP4, 90 kHz timescale, the #309
# amendment) into the directory, which must not be this fixtures directory (compared with -ef, so a link, a bind mount or a symlinked script cannot hide it), and prints each file's SHA-256 beside the
# committed file's. A different x264 build may give different bytes: the committed files are NOT replaced by this script.
# The output directory must also be EMPTY (a new directory, or one you emptied): a copy or a hard link of this script, or of the
# fixtures directory, sits beside copies of the committed files, and no comparison with the script's own directory can see that.
# Each file is encoded into a fresh mktemp name in the output directory and then renamed into place (mv -T). The empty
# check above already keeps links out; the rename only guards against a concurrent writer that puts a symlink or a hard
# link under the final name after that check: it is REPLACED, never written through onto a committed fixture.
# To re-pin: copy the new file in by hand, update the SHA-256 in src/live_tests.rs, and commit them together.
set -euo pipefail
[[ $# -eq 1 && -n $1 ]] || { echo "usage: fixtures/generate.sh <output-directory>" >&2; exit 2; }
# The REAL script path (a symlink to this script, as in a maintainer's ~/bin, must not point `here` at the link's directory).
self=$(readlink -f -- "${BASH_SOURCE[0]}") || { echo "generate.sh: cannot resolve the script path" >&2; exit 1; }
here=$(cd -P -- "$(dirname -- "$self")" && pwd)
mkdir -p -- "$1"
out=$(cd -P -- "$1" && pwd)
[[ ! $out -ef $here ]] || { echo "generate.sh: refusing to write over the committed fixtures; choose another directory" >&2; exit 2; }
first=$(find "$out" -mindepth 1 -print -quit) || { echo "generate.sh: cannot list $out" >&2; exit 1; }
[[ -z $first ]] || { echo "generate.sh: refusing to write into the non-empty directory $out (it holds $first); choose a new or empty directory" >&2; exit 2; }
command -v ffmpeg >/dev/null || { echo "generate.sh: ffmpeg is not installed" >&2; exit 1; }
tmp_h264=$(mktemp -- "$out/.generate.XXXXXX") || { echo "generate.sh: cannot create a temporary file in $out" >&2; exit 1; }
tmp_mp4=$(mktemp -- "$out/.generate.XXXXXX") || { rm -f -- "$tmp_h264"; echo "generate.sh: cannot create a temporary file in $out" >&2; exit 1; }
trap 'rm -f -- "$tmp_h264" "$tmp_mp4"' EXIT

ffmpeg -hide_banner -loglevel error -y -f lavfi -i testsrc2=size=320x180:rate=10:duration=2 \
  -c:v libx264 -profile:v baseline -level 3.0 -preset veryslow -crf 28 -pix_fmt yuv420p \
  -g 10 -keyint_min 10 -sc_threshold 0 -bf 0 -an -fflags +bitexact -flags:v +bitexact -map_metadata -1 \
  -f h264 "$tmp_h264"
ffmpeg -hide_banner -loglevel error -y -f lavfi -i testsrc2=size=320x180:rate=10:duration=2 \
  -c:v libx264 -profile:v baseline -level 3.0 -preset veryslow -crf 28 -pix_fmt yuv420p \
  -g 10 -keyint_min 10 -sc_threshold 0 -bf 0 -an -fflags +bitexact -flags:v +bitexact -map_metadata -1 \
  -video_track_timescale 90000 -movie_timescale 90000 \
  -movflags frag_keyframe+empty_moov+default_base_moof -f mp4 "$tmp_mp4"
mv -T -- "$tmp_h264" "$out/testpattern-320x180.h264"
mv -T -- "$tmp_mp4" "$out/testpattern-320x180.mp4"

for f in testpattern-320x180.h264 testpattern-320x180.mp4; do
  new=$(sha256sum "$out/$f" | cut -d' ' -f1)
  if [[ -f $here/$f ]]; then
    old=$(sha256sum "$here/$f" | cut -d' ' -f1)
    if [[ $new == "$old" ]]; then verdict="identical to the committed file"; else verdict="DIFFERS from the committed file ($old)"; fi
  else verdict="no committed file"; fi
  printf '%s  %s  %s\n' "$new" "$f" "$verdict"
done
