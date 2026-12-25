#!/usr/bin/env bash
# ADR 0017 appendix A: synthetic scenes through the codec and the grid prototype. Usage: scenes.sh WORKDIR (holds ./grid)
# Prints, per scene and second of video, the state of the last frame and the most active cells in that second.
set -euo pipefail
cd "$1"
wall="color=c=gray:s=320x240:r=10:d=30,drawgrid=w=40:h=30:t=4:c=0x606060,format=yuv420p"
lamp="geq=lum='clip(lum(X,Y)*(1+gte(T,10)*(0.9+0.3*min((T-10)/2,1))*exp(-(X/260)*(X/260)))+(random(1)-0.5)*8,0,255)':cb='128+gte(p(X,Y),0)*6':cr=128"
grey="geq=lum='clip(lum(X,Y)+(random(1)-0.5)*8,0,255)':cb=128:cr=128"
box="color=c=0x303030:s=24x60:r=10:d=30"
scene() { # NAME FILTERGRAPH
  nice -n 15 ffmpeg -y -hide_banner -loglevel error -filter_complex "$2" -t 30 -c:v libx264 -profile:v high -preset veryfast -threads 1 -bf 0 -g 20 -b:v 500k "$1.mp4"
  echo "$1"
  ffmpeg -hide_banner -loglevel error -i "$1.mp4" -vf fps=5,scale=320:240:flags=area,format=yuv420p -f rawvideo - | ./grid |
    awk '{ s = int($1 / 5); if ($3 > m[s]) m[s] = $3; st[s] = $2; c = $4 } END { for (i = 5; i < 30; i++) printf "%d:%s/%d ", i, st[i], m[i]; printf "\n  chroma at the end %s\n", c }'
}
scene quiet "$wall,$grey"
scene lamp "$wall,$lamp"
scene lamp-then-person "${wall}[w];${box}[b];[w][b]overlay=x='40+12*(t-14)':y=120:enable='gte(t,14)',$lamp"
scene person-crosses "${wall}[w];${box}[b];[w][b]overlay=x='-30+25*(t-10)':y=120:enable='gte(t,10)',$grey"
scene cloth "${wall}[w];${box}[b];[w][b]overlay=x='150+8*sin(5*t)':y=120:enable='gte(t,10)',$grey"
