# Software motion detection spike (ticket #845)

Prototype behind `docs/adr/0019-software-motion-detection.md` (Appendix A). Throwaway, not linked into the workspace. All pictures are synthetic.

| file | purpose |
|---|---|
| `motion.rs` | scene generator and the five methods, std only; prints CPU time, hits, starts and false events at each sensitivity |
| `run.sh` | every scene as generated and after an H.264 round trip, and 32-bit against 64-bit results |
| `rules/` | the event rules of section 3 (std only) and their tests against the real event engine: `cd rules && cargo test --locked` |
