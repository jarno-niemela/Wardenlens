#!/usr/bin/env python3
"""ADR 0017 section 4 on synthetic cells: what trains the mask, how fast it learns and forgets. Run: python3 -I learn_check.py"""
import importlib.util, os

spec = importlib.util.spec_from_file_location("rules", os.path.join(os.path.dirname(os.path.abspath(__file__)), "rules.py"))
R = importlib.util.module_from_spec(spec)
spec.loader.exec_module(R)
R.K["TIMES"] = 4
box = lambda x, y, w, h: frozenset(j * 32 + i for j in range(int(y), int(y) + h) for i in range(int(x), int(x) + w) if 0 <= i < 32 and 0 <= j < 24)
QUIET = [frozenset()] * 1500


def slot(*clips):  # (first frame, frames) of one 5-minute slot
    out = list(QUIET)
    for at, frames in clips:
        for k, c in enumerate(frames):
            out[at + k] = out[at + k] | c
    return R.tracks(out, 0)


cloth = lambda x: [box(x + (k // 2) % 2, 10, 3, 3) for k in range(20)]
windy = lambda x: slot(*[(n * 150, cloth(x)) for n in range(8)])
cross = slot((200, [box(k / 2, 12, 2, 4) for k in range(64)]))
nearer = slot((200, [box(15 - k // 20, 6, 1 + k // 10, 2 + k // 8) for k in range(75)]))
stay = slot((200, [box(k / 2, 10, 2, 4) for k in range(20)] + [box(10 + (k // 3) % 2, 10, 2, 4) for k in range(900)]))


def feed(mask, trs, n):
    for k in range(n):
        mask.slot(trs)
        yield k + 1, len(mask.on)


first = lambda it, want: next((k for k, n in it if want(n)), None)
m = R.Mask()
print("windy place: in the mask after slots:", first(feed(m, windy(5), 20), bool))
print("quiet slots: cells before and after 1000:", len(m.on), [n for _, n in feed(m, slot(), 1000)][-1])
list(feed(m, windy(5), 40))
print("after 43 slots of wind there, other motion only: all of it forgotten after slots:", first(((k, len(m.on & box(0, 0, 12, 24))) for k, _ in feed(m, windy(20), 100)), lambda n: n == 0))
for name, trs in (("one crossing per slot", cross), ("one approach per slot (grows in place)", nearer), ("walks in and stays 3 minutes", stay)):
    m = R.Mask()
    print(f"{name}: cells after 50 slots:", [n for _, n in feed(m, trs, 50)][-1])
m = R.Mask()
for k in range(60):
    m.slot(windy(5) + (cross if k % 2 else []))
print("windy place on a path, a crossing in every second slot: cells", len(m.on))
