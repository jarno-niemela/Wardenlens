`moving.mp4`: synthetic video for `tests/real_decoder.rs`, 3 s at 10 frames per second, H.264 without B-frames, one fragment per frame, 90 kHz.
Media time starts at zero and frame `n` starts at `n * 9000` ticks. Made with ffmpeg 8.0.1:

```bash
ffmpeg -f lavfi -i testsrc2=size=160x120:rate=10:duration=3 -c:v libx264 -preset veryfast -crf 35 -bf 0 -g 10 -pix_fmt yuv420p \
  -video_track_timescale 90000 -movflags +empty_moov+default_base_moof+frag_every_frame+omit_tfhd_offset -fflags +bitexact -flags +bitexact moving.mp4
```
