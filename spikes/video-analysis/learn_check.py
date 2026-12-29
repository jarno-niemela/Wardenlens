#!/usr/bin/env python3
"""ADR 0017 sections 4 and 5 on synthetic cells: what trains the mask and what is judged how. Exit 1 when a line says FAIL.
Run: python3 -I learn_check.py GRID    (GRID: the program of grid.rs, for the light scenes)
Lines with `residual` are the known gaps of the ADR; they must stay as described there."""
import importlib.util, math, os, random, subprocess, sys

sys.dont_write_bytecode = True
spec = importlib.util.spec_from_file_location("rules", os.path.join(os.path.dirname(os.path.abspath(__file__)), "rules.py"))
R = importlib.util.module_from_spec(spec)
spec.loader.exec_module(R)
box = lambda x, y, w, h: frozenset(j * 32 + i for j in range(int(y), int(y) + h) for i in range(int(x), int(x) + w) if 0 <= i < 32 and 0 <= j < 24)
Q, bad = frozenset(), []


def check(name, ok, seen=""):
    print("ok  " if ok else "FAIL", name, "|", seen)
    bad.extend([] if ok else [name])


def slot(*clips, n=1):  # (first frame, frames) in n slots of 5 minutes
    out = [Q] * (1500 * n)
    for at, frames in clips:
        for k, c in enumerate(frames):
            out[at + k] |= c
    return R.slots(out)


def learned(parts, hours=range(0, 35, 5), per_hour=3, mask=None):
    """The same traffic in `per_hour` slots of each of these hours; by default more than section 4 asks for."""
    m = mask or R.Mask()
    for h in hours:
        for k in range(per_hour):
            m.slot(parts[k % len(parts)], h)
    return m


def judged(m, frames, **more):
    return R.judge([Q] * 60 + frames + [Q] * 40, 60, 60 + len(frames), m, **more)[:2]


# --- learning: usual motion
cloth = lambda x, n=20: [box(x + (k // 2) % 2, 10, 3, 3) for k in range(n)]
windy = lambda x: slot(*[(n * 150, cloth(x)) for n in range(8)])
for name, hours, per_hour, want in (("5 hours on two days", (0, 1, 2, 24, 25), 3, False), ("6 hours on two days", (0, 1, 2, 23, 24, 25), 3, True), ("16 hours in a row", range(7, 23), 12, False),
                                    ("24 hours in a row and one more", range(25), 3, True), *((f"{n} hours a day for 3 days", [d * 24 + k for d in range(3) for k in range(n)], 3, True) for n in (2, 6, 8, 12, 24)),
                                    ("4 hours in the morning and 4 in the evening", [d * 24 + k for d in range(2) for k in (8, 9, 10, 11, 18, 19, 20, 21)], 3, True),
                                    ("6 hours, 2 slots in each", (0, 1, 2, 24, 25, 26), 2, False), ("6 hours, one every 3 days", range(0, 432, 72), 3, False), ("90 hours in a row in every 12th slot", range(90), 1, False)):
    m = learned(windy(5), hours, per_hour)
    check(f"cloth, {name}: {'learned' if want else 'not learned'}", bool(m.on) == want, f"{len(m.on)} cells")
m = learned(windy(5))
size = len(m.on)
learned(windy(20), range(35, 752), 12, m)
check("90 blocks (720 hours) with wind only elsewhere forget nothing", len(m.on & box(0, 0, 12, 24)) == size, f"{size} cells")
learned(windy(20), range(752, 756), 12, m)
check("in the 91st block without motion the place is forgotten", not m.on & box(0, 0, 12, 24), "")
both = learned([a + b for a, b in zip(windy(5), slot((200, [box(k / 2, 12, 2, 4) for k in range(64)])))])
check("cloth beside a path with a crossing in every slot: learned outside the path only", not both.on & R.grow(box(0, 12, 32, 4)) and both.on, f"{len(both.on)} cells")

rnd = random.Random(3)
insects = lambda clip: [c | (box(rnd.randrange(30), rnd.randrange(20), 1, 4) if rnd.random() < 0.1 else Q) for c in clip]
always = lambda x: [c for _ in range(25) for c in cloth(x, 40) + [Q] * 20]
drops = [slot((0, insects(always(5)))) for _ in range(12)]
trains = 0
for drop in drops:
    one = R.Mask()
    one.slot(drop[0], 0, need=1)
    trains += any(one.hours[i] for i in range(768))
check("cloth with an insect or a drop every 2 s: at least 9 of 12 slots train it", trains >= 9, trains)


def hedge(every):  # 8 cells wide, a branch of 2x2 cells moves for 1 to 2 s, on average every `every` seconds
    out = [Q] * 1520
    for t in range(1500):
        if rnd.random() < 0.2 / every:
            b = box(5 + rnd.randrange(7), 10 + rnd.randrange(3), 2, 2)
            for k in range(4 + rnd.randrange(7)):
                out[t + k] |= b
    return out[:1500]


for every, want in ((7, True), (2, False)):
    m = learned(sum((slot((0, hedge(every))) for _ in range(12)), []), [d * 24 + h for d in range(3) for h in range(12)], 12)
    check(f"{'' if want else '  residual: '}a hedge with a moving branch every {every} s, 12 hours a day for 3 days: {'learned' if want else 'not learned, stays visible'}", bool(m.on) == want, f"{len(m.on)} cells")

# --- learning: people. Each kind of traffic comes again in 3 slots of 7 hours over 30 hours
near = [box(15 - k // 20, 6, 1 + k // 10, 2 + k // 8) for k in range(75)]
slow = [box(16 - (1 + k // 45) / 2, 8, 1 + k // 45, 2 + k // 25) for k in range(225)]
walk = [box(16 - (1 + k // 8) / 2, 7, 1 + k // 8, 3 + k // 4) for k in range(40)]
far = [box(15, 9, 1 + k // 20, 2 + k // 20) for k in range(80)]
sway = [box(13 + (k // 5) % 2, 7, 6, 13) for k in range(300)]
end_on = [box(15, 8 + k / 30, 2 + (k >= 38), 3 + k // 26) for k in range(75)]
farther = [box(15, 8 + k / 25, 2 + (k >= 25), 4 + k // 17) for k in range(50)]
steady = [box(k / 3, 8, 2, 5) for k in range(90)]
faint = [c if k % 10 < 6 else Q for k, c in enumerate(steady)]
quick = [box(0.8 * k, 8, 2, 5) for k in range(40)]
rnd = random.Random(1)
missed = lambda: [c if (k + p) % 10 < 6 else Q for p in (rnd.randrange(10),) for k, c in enumerate(steady)]
visitor = lambda s: walk + [box(13 + (k // 5) % 2, 7, 6, 13) for k in range(s * 5)] + walk[::-1]


def path(w, h, way, secs, y):  # seen only on a stretch of `way` cells
    n = int(secs * 5)
    return [box(-w + (way + w) * k / n, y, w, h) & box(0, y, way, h) for k in range(n)]


spread = lambda clip, n: slot(*[(110 + k * (1300 // n), clip) for k in range(n)])
people = {
    **{f"{n} approaches per slot": (spread(near, n), near) for n in (1, 2, 3, 4)}, "approach and walk away": (slot((100, near), (700, near[::-1])), near),
    "one 45 s approach": (spread(slow, 1), slow), **{f"visitor stands {s} s at the door": (spread(visitor(s), 1), visitor(s)) for s in (10, 20, 30, 40)},
    **{f"{n} passes of a 3x6 person across a 5-cell doorway": (spread([box(10 + k / 5, 8, 3, 6) for k in range(25)], n), [box(10 + k / 5, 8, 3, 6) for k in range(25)]) for n in (4, 6)},
    **{f"near person 5x14 on 12 cells, {n} times": (spread(path(5, 14, 12, 4, 6), n), path(5, 14, 12, 4, 6)) for n in (4, 6)},
    **{f"near person 4x12 on 10 cells, {n} times": (spread(path(4, 12, 10, 3, 6), n), path(4, 12, 10, 3, 6)) for n in (4, 6)},
    "somebody far away comes nearer, 2 to 20 cells, 4 times": (spread(far, 4), far), "somebody close sways in one place, 78 cells": (slot((100, sway)), sway),
    **{f"path seen end-on, 2x3 to 3x5 cells in 15 s, {n} times": (spread(end_on, n), end_on) for n in (2, 4)}, "end-on, 2x4 to 3x6 cells, 4 times": (spread(farther, 4), farther),
    **{f"walkers across the picture seen in 6 of 10 frames, {n} times": (spread(faint, n), faint) for n in (2, 4)},
    **{f"walkers seen in {seen} of 10 frames, 0.8 cells per frame, 8 times": (spread([c if k % 10 < seen else Q for k, c in enumerate(quick)], 8), quick) for seen in (3, 4, 5)},
    **{f"the same, missed at random moments, {n} times": (sum((slot(*[(110 + k * (1300 // n), missed()) for k in range(n)]) for _ in range(3)), []), faint) for n in (4, 8)},
    "crossing": (spread([box(k / 2, 12, 2, 4) for k in range(64)], 4), [box(k / 2, 12, 2, 4) for k in range(64)]),
    "walks in and stays 23 minutes": (slot((200, [box(k / 2, 10, 2, 4) for k in range(20)] + [box(10 + (k // 3) % 2, 10, 2, 4) for k in range(6900)]), n=5), [box(k / 2, 10, 2, 4) for k in range(20)] + [box(10 + (k // 3) % 2, 10, 2, 4) for k in range(60)]),
}
for name, (parts, again) in people.items():
    m = learned(parts, per_hour=max(3, len(parts)))
    v = judged(m, again)
    check(f"{name}: nothing learned, the next one is real", not m.on and v[0] == "real", f"{len(m.on)} cells, {v}")
gap = {"tiny and end-on, 1x3 to 2x4 cells": [box(15, 8 + k / 40, 1 + (k >= 20), 3 + (k >= 20)) for k in range(40)], "gap of 3 cells, person 2x4, 1.2 s": path(2, 4, 3, 1.2, 10), "gap of 3 cells, person 2x4, 3 s": [box(14 + k / 5, 10, 2, 4) for k in range(16)], "works in one place": [box(12 + (k // 5) % 2, 10, 2, 4) for k in range(300)]}
for name, clip in gap.items():
    parts = spread(clip, 4)
    once, m = learned(parts, (0,), 12), learned(parts)
    check(f"{name}, 4 times per slot for one hour: nothing learned, the next one is real", not once.on and judged(once, clip)[0] == "real", judged(once, clip))
    check(f"  residual: the same in 3 slots of 6 hours on two days is learned", bool(m.on), f"{len(m.on)} cells, {judged(m, clip)}")
for wide, hidden in ((2, 2), (2, 3), (2, 4), (3, 1), (3, 3), (4, 1), (4, 4), (3, 5)):
    posts = [frozenset(i for i in box(-wide + 0.3 * k, 10, wide, wide + 2) if i % 32 % (3 + hidden) < 3) for k in range(120)]
    m = learned(spread(posts, 5))
    v = judged(m, posts, infrared=False)
    check(f"{'  residual: ' if hidden == 5 else ''}a row of posts, 3 cells visible and {hidden} hidden, 5 equal passes per slot, {wide} cells wide: {'learned' if hidden == 5 else 'not learned'}", bool(m.on) == (hidden == 5) == (v[0] == "filtered"), f"{len(m.on)} cells, {v}")

wall = [[110 + (x * 7 + y * 3) % 23 + 12 * ((x // 40 + y // 30) % 2) for x in range(320)] for y in range(240)]
rnd = random.Random(7)
still = [[bytes(v + rnd.randrange(-3, 4) for v in line) for _ in range(6)] for line in wall]


def towards(near, far):
    """Somebody between `far` and `near` metres, towards or away from a camera 2.5 m high, 15 degrees down, 98 degrees wide, as cells of grid.rs."""
    tall, speed, lane, back = rnd.uniform(1.6, 1.85), rnd.uniform(1.1, 1.6), rnd.uniform(-0.4, 0.4), rnd.random() < 0.5
    c, s, n, out = math.cos(math.radians(15)), math.sin(math.radians(15)), int((far - near) / speed * 5), bytearray()
    for t in range(-40, n + 10):
        rows = [bytearray(rnd.choice(line)) for line in still]
        if 0 <= t < n:
            d = near + speed * t / 5 if back else far - speed * t / 5
            y = lambda z: round(120 + 140 * ((2.5 - z) * c - d * s) / (d * c + (2.5 - z) * s))
            deep = d * c + (2.5 - tall / 2) * s
            x, w = 160 + 140 * (lane + 0.05 * math.sin(1.9 * t)) / deep, 70 / deep
            a, b = max(0, round(x - w / 2)), min(320, round(x + w / 2))
            for j in range(max(0, y(tall)), min(240, y(0))):
                rows[j][a:b] = b"\x2d" * (b - a)
        out += b"".join(rows) + b"\x80" * 38400
    return R.active(subprocess.run([sys.argv[1], "--raw"], input=bytes(out), stdout=subprocess.PIPE, check=True).stdout)[40:]


for near_m, far_m, per, want in ((4, 18, 4, False), (5, 9, 2, False), (5, 9, 6, True)):
    many = [towards(near_m, far_m) for _ in range(12)]
    m = learned(sum((slot(*[(110 + k * (1300 // per), rnd.choice(many[4:])) for k in range(per)]) for _ in range(4)), []), per_hour=4)
    got = [judged(m, clip, infrared=False)[0] for clip in many[:4]]
    check(f"{'  residual: ' if want else ''}a stretch from {far_m} to {near_m} m, {per} persons per slot, up to {max(len(c) for clip in many for c in clip)} cells: {'some of the next 4 are filtered' if want else 'the next 4 are shown'}",
          ("filtered" in got) == want, f"{len(m.on)} cells, {got}")

# --- judging with a learned cloth
m = learned(windy(5))
base = cloth(5, 60)
add = lambda extra, n=60: [c | extra(k) for k, c in enumerate(cloth(5, n))]
check("cloth alone is filtered", judged(m, base) == ("filtered", "usual motion"), "")
for name, frames, infrared, want in (
        ("day: 48 cells pass in 2 frames", add(lambda k: box(18 + 3 * (k - 5), 6, 6, 8) if k in (5, 6) else Q), False, "none"),
        ("infrared: the same is a streak (residual)", add(lambda k: box(18 + 3 * (k - 5), 6, 6, 8) if k in (5, 6) else Q), True, "filtered"),
        ("a distant walker, 1 cell in 2 of 5 frames, day", add(lambda k: box(12 + k // 5, 14, 1, 1) if k % 5 < 2 else Q), False, "none"),
        ("the same in infrared", add(lambda k: box(12 + k // 5, 14, 1, 1) if k % 5 < 2 else Q), True, "none"),
        ("somebody close fills 171 cells for 5 s", add(lambda k: box(32 - min(9, 3 * (k - 39)), 6, 9, 18) if 40 <= k < 65 else Q, 90), False, "none real"),
        ("the same, from 2 cells", add(lambda k: box(32 - min(9, 2 * (k - 39)), 6, 9, 18) if 40 <= k < 65 else Q, 90), True, "none real"),
        ("somebody enters the mask from outside", add(lambda k: box(20 - k / 4, 9, 2, 4)), True, "real"),
        ("somebody starts inside and leaves", add(lambda k: box(6 + k / 4, 9, 2, 4)), True, "real")):
    v = judged(m, frames, infrared=infrared)
    check(name, v[0] in want.split(), v)
run = lambda w, h, v: [box(-w + v * (k + 1), 6, w, h) for k in range((31 + w) // v)]
sight = {**{f"runner {w}x{h}, {v} cells per frame": run(w, h, v) for w, h, v in ((2, 4, 3), (2, 5, 4), (3, 8, 4), (4, 13, 5), (5, 16, 6), (5, 16, 7), (4, 12, 8))}, "walker 2x5 seen in 2 of 5 frames": [c if k % 5 < 2 else Q for k, c in enumerate(steady)],
         "walker 2x5 seen in 1 of 4 frames": [c if k % 4 < 1 else Q for k, c in enumerate(steady)], "ten sightings in 20 s": [box(3 * (k // 10), 8, 2, 5) if k % 10 == 0 else Q for k in range(100)],
         "five sightings in 20 s": [box(6 * (k // 20), 8, 2, 5) if k % 20 == 0 else Q for k in range(100)]}
for name, f in sight.items():
    f = f + [Q] * max(0, 20 - len(f))
    got = [judged(R.Mask(), f), judged(m, [a | b for a, b in zip(cloth(5, len(f)), f)]), R.judge([Q] * 85 + f + [Q] * 80, 60, 70, R.Mask(), switch=(60,))[:2]]
    check(f"infrared, {name}: alone, with cloth, 5 s after a light step", all(v[0] in ("none", "real") for v in got), got)
v = judged(R.Mask(), [box(9, 8, 2, 5)] * 2 + [Q] * 40)
check("infrared, one thing in 2 frames is a streak", v == ("filtered", "streak"), v)
v = judged(R.Mask(), [box(9, 8, 2, 5) if k % 30 == 0 else Q for k in range(120)])
check("  residual: four sightings of one frame each in 20 s", v[0] == "filtered", v)
A = [Q] * 60 + cloth(5) + [Q] * 200
A = [c | (box(20, 9, 2, 4) if 107 <= k < 111 else Q) for k, c in enumerate(A)]
v = R.judge(A, 60, 80, m, switch=(103,))
check("cloth filtered, lamp just before the close, movement just after it: none", v[0] == "none" and v[2] > 20 + R.K["HOLD"], v)
v = R.judge([Q] * 60 + cloth(5, 40) + [Q] * 260, 60, 220, m, switch=tuple(range(110, 230, 10)))
check("cloth filtered, then the light changes for 24 s: none", v[0] == "none", v)
v = R.judge([Q] * 400, 60, 70, R.Mask(), switch=(60, 110))
check("two switches 10 s apart, then calm: light change", v[:2] == ("filtered", "light change"), v)
v = R.judge([Q] * 60 + cloth(5, 40) + [Q] * 260, 60, 220, m, switch=(120,), plain=lambda t: t == 130)
check("cloth filtered, then the lens is covered for a moment after a step: none", v[:2] == ("none", "covered or dark"), v)
wide = R.Mask()
wide.on, wide.size = set(box(4, 4, 16, 16)), [4.0] * 768
v = judged(wide, [box(10, 8, 5, 8)] * 20)
check("40 cells where 4 are usual: much larger", v == ("real", "much larger"), v)
edge = R.Mask()
edge.on, edge.size = set(box(4, 4, 3, 3)), [4.0 if i in box(4, 4, 3, 3) else 0.0 for i in range(768)]
v = judged(edge, [box(7, 3, 1, 5) | box(3, 3, 1, 5) | box(3, 3, 5, 1) | box(3, 7, 5, 1)] * 20)
check("a blob on the grown border only: judged with the size of the learned cells beside it", v == ("real", "much larger"), v)


# --- light, on the cells of grid.rs. The wall is lighter on the right, the lamp shines from the left
def scene(paint, n=160):
    """paint(t) -> (lamp on, body or None)"""
    rnd = random.Random(1)
    dark = [30 + x * 4 // 10 - 25 * (x // 40 % 2) for x in range(320)]  # dark stripes: a wall has detail
    lit = [min(250, v + int(110 * 2.718 ** -((x / 200) ** 2))) for x, v in enumerate(dark)]
    rows = {on: [bytes(max(0, min(255, v + rnd.randrange(-3, 4))) for v in line) for _ in range(97)] for on, line in ((False, dark), (True, lit))}
    out, plain = bytearray(), []
    for t in range(n):
        on, body = paint(t)
        f = bytearray(b"".join(rows[on][(j * 7 + t * 13) % 97] for j in range(240)))
        if body:
            x, y, w, h, lum = body
            for j in range(max(0, y), min(240, y + h)):
                a, b = max(0, x), min(320, x + w)
                f[j * 320 + a:j * 320 + b] = bytes([lum]) * max(0, b - a)
        cells = [sum(sum(f[(y + j) * 320 + x:(y + j) * 320 + x + 10]) for j in range(10)) / 100 for y in range(0, 240, 10) for x in range(0, 320, 10)] if t >= 60 else [0]
        mean = sum(cells) / len(cells)
        plain.append(mean < 20 or (sum((v - mean) ** 2 for v in cells) / len(cells)) ** 0.5 < 5)
        out += f + b"\x80" * 38400
    return R.active(subprocess.run([sys.argv[1], "--raw"], input=bytes(out), stdout=subprocess.PIPE, check=True).stdout), plain


def light(paint, a=60, b=70, m=None):
    cells, plain = scene(paint)
    return R.judge(cells, a, b, m or R.Mask(), plain=lambda t: plain[t])[:2]


on = lambda t: t >= 60
for name, paint, want in (
        ("a lamp alone is a light change", lambda t: (on(t), None), "filtered"),
        ("lamp, person 4 s later", lambda t: (on(t), (12 * (t - 80), 100, 30, 90, 30) if t >= 80 else None), "real"),
        ("lamp, person leaves within 2 s", lambda t: (on(t), (32 * (t - 60), 100, 30, 90, 30) if 60 <= t < 70 else None), "none real"),
        *((f"lamp, person crosses for {s} s", lambda t, n=int(s * 5): (on(t), (60 + 200 * (t - 61) // n, 80, 30, 60, 30) if 61 <= t < 61 + n else None), "none real") for s in (1, 2, 2.8, 4)),
        ("lamp, a close person moves during the whole second look", lambda t: (on(t), (20 + abs((12 * (t - 66)) % 240 - 120), 60, 90, 120, 20) if t >= 66 else None), "none real"),
        ("somebody covers the lens for good", lambda t: (False, (0, 0, 320, 240, 15) if on(t) else None), "none"),
        ("somebody covers the lens with something bright", lambda t: (False, (0, 0, 320, 240, 200) if on(t) else None), "none"),
        ("residual: the lamp shows a person who stands still", lambda t: (on(t), (140, 100, 30, 90, 30) if on(t) else None), "filtered")):
    v = light(paint)
    check(name, v[0] in want.split(), v)
A = [Q] * 200
check("a change to infrared alone is a light change", R.judge(A, 60, 70, R.Mask(), switch=(60,))[:2] == ("filtered", "light change"), "")
A = [Q] * 65 + [box(9, 9, 1, 1)] + [Q] * 134
v = R.judge(A, 60, 70, R.Mask(), switch=(60,))[:2]
check("one cell in one frame of the warm-up is doubt", v[0] == "none", v)
A = [Q] * 75 + [box(k / 2, 12, 2, 4) for k in range(40)] + [Q] * 80
check("a change to infrared, then somebody walks", R.judge(A, 60, 70, R.Mask(), switch=(60,))[0] == "real", "")
sys.exit(f"{len(bad)} failed" if bad else 0)
