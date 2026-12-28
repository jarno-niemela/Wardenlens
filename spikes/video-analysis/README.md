# Video analysis spike (ticket #813)

Measurements and prototypes behind `docs/adr/0017-video-analysis-and-false-alarm-filtering.md`; its Appendix A has the commands. Nothing here is linked into the workspace.

| file | purpose |
|---|---|
| `bench.py` | CPU, memory and delay of a decoder child on synthetic clips; five live streams at once |
| `grid.rs` | the frame, background and cell model of section 3 on raw yuv420p |
| `scenes.sh` | synthetic scenes for `grid.rs`: quiet, lamp, lamp then person, crossing, cloth |
| `rules.py` | learning and judging (sections 4 and 5) over stored cell grids, and the evaluation of section 10; prints counts |
| `learn_check.py` | synthetic traffic, doubt and light scenes: what is learned, what is judged how, and the known gaps; needs `grid` |
| `store.py` | the new columns, CHECKs, indexes and statements of section 6 on synthetic rows, with every late verdict |
| `sandbox.rs`, `probe.c` | the self-restricting launcher of section 2, and a program that tries to get out of it |
| `openh264.rs` | the in-process decoder alternative |

All inputs are synthetic, except those of `rules.py`: labelled events of real cameras. They stay outside the repository, and with
`--per-event` its output names cameras and events, so only the totals may be quoted.
