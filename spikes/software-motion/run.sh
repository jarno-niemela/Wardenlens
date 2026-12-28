#!/usr/bin/env bash
# ADR 0019 appendix A. Usage: run.sh WORKDIR [SCENE...]: every scene as generated and after an H.264 round trip like a sub
# stream's (640x480, 100 kbit/s at 5 fps), then f32 against f64 cells (section 5).
set -euo pipefail
here=$(cd "$(dirname "$0")" && pwd)
work=$1; shift
rustc -A warnings -O "$here/motion.rs" -o "$work/motion"
rustc -A warnings -O --cfg wide "$here/motion.rs" -o "$work/motion64"
cd "$work"
[ $# -gt 0 ] || mapfile -t scenes < <(./motion scenes)
[ $# -eq 0 ] || scenes=("$@")
raw=(-f rawvideo -pix_fmt gray -s 320x240 -r 5)
: > clean.txt; : > codec.txt; : > wide.txt
for s in "${scenes[@]}"; do
  ./motion gen "$s" > scene.raw
  ./motion run "$s" < scene.raw >> clean.txt
  ffmpeg -y -loglevel error "${raw[@]}" -i scene.raw -vf scale=640:480,format=yuv420p -c:v libx264 -profile:v high -preset veryfast -threads 1 -bf 0 -g 10 -b:v 100k scene.mp4
  ffmpeg -loglevel error -i scene.mp4 -vf scale=320:240:flags=area,format=gray -f rawvideo - | ./motion run "$s" >> codec.txt
  ./motion run "$s" cells < scene.raw > a.txt; ./motion64 run "$s" cells < scene.raw > b.txt
  paste -d' ' a.txt b.txt | awk -v s="$s" '{ n = 0; if ($3 != $6) for (i = 1; i <= 768; i++) n += substr($3, i, 1) != substr($6, i, 1); f[$1]++; d[$1] += n; if (n > m[$1]) m[$1] = n; k[$1] += gsub(1, "", $3) }
    END { for (x in f) printf "%s %s frames %d active %d differ %d most in a frame %d\n", s, x, f[x], k[x], d[x], m[x] }' >> wide.txt
done
