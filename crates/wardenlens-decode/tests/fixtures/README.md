`moving.mp4`: synthetic video for `tests/real_decoder.rs`, 3 s at 10 frames per second, H.264 without B-frames, one fragment per frame, 90 kHz.
Media time starts at zero and frame `n` starts at `n * 9000` ticks. Made with ffmpeg 8.0.1:

```bash
ffmpeg -f lavfi -i testsrc2=size=160x120:rate=10:duration=3 -c:v libx264 -preset veryfast -crf 35 -bf 0 -g 10 -pix_fmt yuv420p \
  -video_track_timescale 90000 -movflags +empty_moov+default_base_moof+frag_every_frame+omit_tfhd_offset -fflags +bitexact -flags +bitexact moving.mp4
```

`plant.mp4`: a bright block of 3x3 cells of the analysis that swings by one cell every 0.4 s before a still picture in colour (one in grey is night), 4 s, otherwise the same. The mask
that the tests of the judge learn (`learned` in `wardenlens-cli/src/wiring/judge/tests.rs`) covers it.

```bash
ffmpeg -f lavfi -i "color=c=gray:size=160x120:rate=10:duration=4,format=yuv420p,geq=lum='if(between(X,27+5*mod(floor(N/4),2),37+5*mod(floor(N/4),2))*between(Y,52,62),230,60+X/2)':cb=100:cr=156" \
  -c:v libx264 -preset veryfast -crf 25 -bf 0 -g 10 -keyint_min 10 -sc_threshold 0 -pix_fmt yuv420p \
  -video_track_timescale 90000 -movflags +empty_moov+default_base_moof+frag_every_frame+omit_tfhd_offset -fflags +bitexact -flags +bitexact plant.mp4
```
