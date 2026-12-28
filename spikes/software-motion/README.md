# Software motion detection spike (ticket #845)

Prototype behind `docs/adr/0019-software-motion-detection.md` (Appendix A). Throwaway, std-only, not linked into the workspace. All pictures are synthetic.

| file | purpose |
|---|---|
| `motion.rs` | scene generator, the five methods, the start and end rule; prints CPU time, hits and false events |
| `run.sh` | every scene as generated and after an H.264 round trip, and 32-bit against 64-bit results |
