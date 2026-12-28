#!/usr/bin/env python3
"""ADR 0017 sections 4 and 5 as a prototype over cell grids; prints counts only.

Run: python3 -I rules.py DIR [--per-event] [--set NAME=VALUE ...] [--plan both|half|prior]
DIR holds labels.json ([{cam,event,start_ms,end_ms,label}]), grid2/<cam>-<YYYY-MM-DD-HHMMSS-mmm> and bgrid/<cam>-<DDHH>
(both: 768 bytes per frame at 5 fps, changed pixels of 100 per cell; the first 25 frames are warm-up).
The data comes from real cameras and stays outside the repository.

The rules are the ones of the ADR. What the stored grids cannot give is replaced in main() and prepare(), and only there:
- the clips are short: one clip stands for its slot (2 windows of 10 s instead of 4) and for its hour (1 slot instead of 3);
- the background was not seeded again after a light step: prepare() keeps only cells that were not active in the 5 frames before;
- hours are clock hours here, because the clips are samples: analysed time cannot be counted;
- the mode is unknown (all clips count as infrared) and there is no picture, so a plain picture (R0) is not looked for.
"""
import collections, datetime, glob, json, os, sys

K = dict(CELL=20, STEP=384, WIDE=115, GAP=2, BACK=15, MIN=3, SEED=15, LOOK=40, GIVEUP=75, LAG=2, WARM=25,
         STREAK_MAX=2, STREAK_CELLS=3, STREAK_BACK=5, STREAK_WAIT=3, BIG_MUL=2, BIG_ADD=6, DOUBT_CELLS=3, DOUBT_WIN=25, DOUBT_ALL=5, STREAK_WIN=5, HOLD=25,
         SLOT=300, WINDOW=50, TIMES=4, TRAVEL=4.0, SWELL=3, SWELL_MIN=6, SWELL_WAY=2.0, SWELL_MOVE=1.7, CAP=24, EDGE=0, HOURSLOTS=3, HOURS=6,
         BLOCK=8, APART=3, BLOCKS=42, IDLE=90, CHAIN=15, NEAR=3, CHAIN_LEN=2, SPEED_LEN=3, DIRECTED=0.5, EDGES=5, GROW=1)
NEAR = [frozenset(y * 32 + x for y in range(max(0, i // 32 - 1), min(24, i // 32 + 2))
                  for x in range(max(0, i % 32 - 1), min(32, i % 32 + 2))) for i in range(768)]


def grow(cells):
    return set().union(*(NEAR[i] for i in cells)) if cells else set()


def blobs(cells):
    left, out = set(cells), []
    while left:
        todo = [left.pop()]
        blob = set(todo)
        while todo:
            new = NEAR[todo.pop()] & left
            left -= new
            blob |= new
            todo += new
        out.append(blob)
    return out


def tracks(frames, first=0):
    """Space-time components: blobs that touch (one cell apart at most) within GAP+1 frames are one track. Wide frames add nothing."""
    live, done = [], []
    for t, cells in enumerate(frames, first):
        for blob in blobs(cells) if len(cells) <= K["WIDE"] else []:
            near = grow(blob)
            mine = [tr for tr in live if any(near & tr[u] for u in range(t - K["GAP"] - 1, t + 1) if u in tr)]
            new = {t: set(blob)}
            for tr in sorted(mine, key=len, reverse=True):
                if new.keys() == {t} and len(tr) > 1 and len(mine) == 1:
                    tr.setdefault(t, set()).update(blob)  # the common case, without a copy
                    new = tr
                    break
                for u, c in tr.items():
                    new.setdefault(u, set()).update(c)
            live = [tr for tr in live if all(tr is not m for m in mine)] + [new]
        done += [tr for tr in live if t - max(tr) > K["GAP"]]
        live = [tr for tr in live if t - max(tr) <= K["GAP"]]
    return done + live


def passes(tr):
    """Section 4: this track is somebody or something going through or coming near, or too large. It never trains."""
    at = sorted(tr)
    mid = [(sum(i % 32 for i in tr[t]) / len(tr[t]), sum(i // 32 for i in tr[t]) / len(tr[t])) for t in at]
    way = max(max(m[k] for m in mid) - min(m[k] for m in mid) for k in (0, 1))
    if way >= K["TRAVEL"] or any(len(b) > K["CAP"] for c in tr.values() for b in blobs(c)):
        return True
    if K["EDGE"] and any(i % 32 in (0, 31) or i // 32 in (0, 23) for t in (at[0], at[-1]) for i in tr[t]):
        return True
    third = max(1, len(at) // 3)
    a, b = (sorted(len(tr[t]) for t in part)[third // 2] for part in (at[:third], at[-third:]))
    return len(at) >= 9 and max(a, b) >= K["SWELL_MIN"] and max(a, b) >= (K["SWELL_MOVE"] if way >= K["SWELL_WAY"] else K["SWELL"]) * min(a, b)


def towards(a, b, start, end, to):
    """b begins at most EDGES cells ahead of the edge where a left, seen in the direction in which the centre of a moved."""
    if max(a) > max(b) + K["CHAIN"]:
        return False
    for k in (0, 1):
        axis = (lambda i: i % 32) if k == 0 else (lambda i: i // 32)
        own, other, moved = [axis(i) for i in a[max(a)]], [axis(i) for i in b[min(b)]], end[k] - start[k]
        ahead = min(other) - max(own) if moved > 0 else min(own) - max(other)
        if abs(moved) >= K["DIRECTED"] and 0 <= ahead <= K["EDGES"] and abs(end[1 - k] - to[1 - k]) <= K["NEAR"]:
            return True
    return False


def marked(trs):
    """[(track, never trains)]. A chain: tracks that begin near the end of another one, at most CHAIN frames later, both seen in at least
    CHAIN_LEN frames (insects and rain are not), near its end, near where it would be by then at its own speed (or was, if it is still seen), or ahead of its edge. It is judged as one way."""
    flags = [passes(tr) for tr in trs]
    centre = [{t: (sum(i % 32 for i in c) / len(c), sum(i // 32 for i in c) / len(c)) for t, c in tr.items()} for tr in trs]
    group = list(range(len(trs)))
    for x, a in enumerate(trs):
        for y, b in enumerate(trs):
            pause = min(b) - max(a)
            if x == y or min(len(a), len(b)) < K["CHAIN_LEN"] or min(b) <= min(a) or pause > K["CHAIN"]:
                continue
            start, end, to = centre[x][min(a)], centre[x][max(a)], centre[y][min(b)]
            if pause <= 0:  # still seen: compared with where it was then
                places = [centre[x][max(t for t in a if t <= min(b))]]
            else:
                ahead = pause / (max(a) - min(a))
                places = [end] + ([[q + (q - p) * ahead for p, q in zip(start, end)]] if len(a) >= K["SPEED_LEN"] else [])
            if any(max(abs(p - q) for p, q in zip(place, to)) <= K["NEAR"] for place in places) or towards(a, b, start, end, to):
                old, new = group[y], group[x]
                group = [new if g == old else g for g in group]
    for g in set(group):
        mine = [x for x in range(len(trs)) if group[x] == g]
        mid = [m for x in mine for m in centre[x].values()]
        if any(max(m[k] for m in mid) - min(m[k] for m in mid) >= K["TRAVEL"] for k in (0, 1)):
            for x in mine:
                flags[x] = True
    return list(zip(trs, flags))


def slots(frames):
    """Tracks of a longer piece, cut at the slot ends: [[(part, passes)]]. What a track did before the cut still counts."""
    n = K["SLOT"] * 5
    out, trs = [], tracks(frames)
    for s in range(-(-len(frames) // n)):
        seen = [{t: c for t, c in tr.items() if t // n <= s} for tr in trs]
        parts = [({t: c for t, c in tr.items() if t // n == s}, bad) for tr, bad in marked([tr for tr in seen if tr])]
        out.append([(tr, bad) for tr, bad in parts if tr])
    return out


class Mask:
    """Section 4. `hours[i]`: hours with motion of cell i, counted per block of 8 hours; `size[i]`: its usual size."""

    def __init__(self):
        self.hours, self.size, self.on = [{} for _ in range(768)], [0.0] * 768, set()
        self.now, self.count = None, collections.Counter()  # the running hour and its slots with a hit, per cell

    def slot(self, parts, hour, need=None):
        """One slot of 5 minutes. `hour` counts analysed hours, not clock hours. need: slots with a hit that make the hour count."""
        if hour != self.now:
            self.now, self.count = hour, collections.Counter()
            for i in [i for i in self.on if hour // K["BLOCK"] - max(self.hours[i]) > K["IDLE"]]:
                self.on.discard(i)
                self.hours[i], self.size[i] = {}, 0.0
        times, crossed, peak = collections.defaultdict(set), set(), collections.Counter()
        for tr, passing in parts:
            if passing:
                crossed |= grow(set().union(*tr.values()))
            elif len(tr) >= K["MIN"]:
                for t, c in tr.items():
                    for i in c:
                        times[i].add(t // K["WINDOW"])
                    for b in blobs(c):
                        for i in b:
                            peak[i] = max(peak[i], len(b))
        for i in {i for i in times if len(times[i]) >= K["TIMES"]} - crossed:
            self.size[i] = max(peak[i], self.size[i] * 0.9 + peak[i] * 0.1)
            self.count[i] += 1
            if self.count[i] == (need or K["HOURSLOTS"]):
                block = hour // K["BLOCK"]
                self.hours[i] = h = {b: n for b, n in self.hours[i].items() if block - b < K["BLOCKS"]}
                h[block] = h.get(block, 0) + 1
                if sum(h.values()) >= K["HOURS"] and block - min(h) >= K["APART"]:
                    self.on.add(i)


def judge(A, a, b, mask, infrared=True, warm=None, plain=lambda t: False, switch=()):
    """Frames A, event from frame a to b. plain(t): the picture is nearly uniform or dark; switch: frames of a mode change.
    -> (verdict, reason, frames after the open at which it was set). Section 5, one pass per frame."""
    E = set(mask.on)
    for _ in range(K["GROW"]):
        E = grow(E)
    lo = max(K["WARM"] if warm is None else warm, a - K["BACK"])
    verdict, doubt, step, first = ("pending", None, None), None, None, None
    isstep = lambda t: len(A[t]) > K["STEP"] or t in switch
    end, t = min(len(A), b + K["HOLD"]), max(a - K["LAG"], lo)
    ready = t
    u = lo - 1
    while u + 1 < len(A) and (u + 1 < end or step is not None):
        u += 1  # the newest frame; frames of the look-back are read first, verdicts are given from `ready` on
        if isstep(u):
            step, first = u, u if first is None else first
            if u - first > K["GIVEUP"]:
                doubt = doubt or "light goes on changing"
        if step is not None and plain(u):
            doubt = doubt or "covered or dark"
        wide = [v for v in range(lo, u + 1) if len(A[v]) > K["WIDE"] and not isstep(v)]
        waiting = False
        if any(u - v >= K["LAG"] and not any(isstep(w) for w in range(v, min(len(A), v + K["LAG"] + 1))) for v in wide):
            doubt = doubt or "wide change"
        waiting |= bool(wide) and u - wide[-1] < K["LAG"]
        real, usual, streak, outside, streaks, lit = None, False, False, collections.Counter(), collections.Counter(), False
        fresh = lambda v: any(s < v <= s + K["SEED"] for s in steps)
        steps = [v for v in range(lo, u + 1) if isstep(v)]
        # every step cuts the tracks: before and after it the background is another one
        cuts = [lo] + [s + 1 for s in steps] + [u + 1]
        for x, y in zip(cuts, cuts[1:]):
            for tr in tracks([A[v] if not isstep(v) else frozenset() for v in range(x, y)], x):
                out = {v: len(c - E) for v, c in tr.items() if c - E}
                old = {v: n for v, n in out.items() if not fresh(v)}
                if sum(n >= 2 for n in old.values()) >= K["MIN"]:
                    real = real or "outside"
                large = 0
                for v, c in tr.items():
                    for bl in blobs(c) if not fresh(v) else []:
                        s = max((mask.size[i] for i in grow(bl) & mask.on), default=None) if bl & E else None
                        large += s is not None and len(bl) > max(K["BIG_MUL"] * s, s + K["BIG_ADD"])
                if large >= K["MIN"]:
                    real = real or "much larger"
                if any(s < v <= s + K["SEED"] + K["LOOK"] for v in out for s in steps):
                    lit = True
                ended = u - max(tr) > K["GAP"]
                if out and infrared and len(tr) <= K["STREAK_MAX"]:
                    waiting |= not ended
                    if ended and max(out.values()) >= K["STREAK_CELLS"] and min(tr) >= a - K["STREAK_BACK"]:
                        streak |= u - max(tr) >= K["STREAK_WAIT"]
                elif out and max(out.values()) >= K["DOUBT_CELLS"]:
                    doubt = doubt or "outside cells"
                (streaks if infrared and out and len(tr) <= K["STREAK_MAX"] and max(out.values()) >= K["STREAK_CELLS"] else outside).update(out)
                usual |= sum(len(c & E) >= 2 for v, c in tr.items() if not fresh(v)) >= K["MIN"]
        many = lambda seen, window: any(y - x < window for x, y in zip(sorted(seen), sorted(seen)[K["MIN"] - 1:]))
        if many(outside, K["DOUBT_WIN"]) or many(outside | streaks, K["STREAK_WIN"]) or len(outside | streaks) >= K["DOUBT_ALL"]:
            doubt = doubt or "outside frames"
        if lit:
            doubt = doubt or "moved after a light step"
        if u < ready:
            continue
        at = u - a
        if real:
            return ("real", real + (" after a light step" if step is not None else ""), at)
        if doubt:
            if verdict[0] in ("pending", "filtered"):
                verdict = ("none", doubt, at)
        elif step is not None and u == step + K["SEED"] + K["LOOK"]:
            if verdict[0] == "pending":
                verdict = ("filtered", "light change", at)
        elif step is None and verdict[0] == "pending" and not waiting and (usual or streak):
            verdict = ("filtered", "usual motion" if usual else "streak", at)
        if step is not None and u >= step + K["SEED"] + K["LOOK"]:
            step = first = None
    if verdict[0] == "pending":
        return ("none", "no evidence" if u + 1 >= b + K["HOLD"] and step is None else "frames end", None)
    return verdict


def active(data):
    return [frozenset(i for i, v in enumerate(data[k:k + 768]) if v >= K["CELL"]) for k in range(0, len(data) - 767, 768)]


def prepare(A):
    """The stored background was not seeded again: after a light step keep what was not active in the 5 frames before."""
    out, step = [], None
    for t, c in enumerate(A):
        new = c - A[t - 1] if t else frozenset()
        if len(new) > K["STEP"] or (len(c) > K["STEP"] and step is None):
            step = t
            out.append(c)
        elif step is not None:
            out.append(c - frozenset().union(*A[max(0, t - 5):t]))
        else:
            out.append(c)
    return out


def train(A):
    calm, wait = [], K["WARM"]
    for c in A:
        wait = 100 if len(c) > K["WIDE"] else wait - 1  # the stored background needs 20 s after a wide change
        calm.append(frozenset() if wait > 0 else c)
    return marked(tracks(calm))


def main():
    K.update(TIMES=2)
    root, plans, per_event = sys.argv[1], ["both", "half", "prior"], "--per-event" in sys.argv
    for i, arg in enumerate(sys.argv):
        if arg == "--set":
            name, value = sys.argv[i + 1].split("=")
            K[name] = type(K[name])(float(value))
        if arg == "--plan":
            plans = [sys.argv[i + 1]]
    labels = json.load(open(os.path.join(root, "labels.json")))
    grids, prior = collections.defaultdict(list), collections.defaultdict(list)
    stamp = lambda text, form: datetime.datetime.strptime(text, form).replace(tzinfo=datetime.UTC).timestamp()
    for f in glob.glob(os.path.join(root, "grid2", "*")):
        cam, *d = os.path.basename(f).split("-")
        at = stamp("-".join(d[:4]), "%Y-%m-%d-%H%M%S")
        grids[cam].append((at + int(d[4]) / 1000, active(open(f, "rb").read())))
    month = datetime.datetime.fromtimestamp(min(x["start_ms"] for x in labels) / 1000, datetime.UTC).strftime("%Y-%m-")
    for f in sorted(glob.glob(os.path.join(root, "bgrid", "*"))):
        data = open(f, "rb").read()
        if not f.endswith(".part") and len(data) >= 60 * 768:
            cam, hour = os.path.basename(f).split("-")
            prior[cam].append((int(stamp(month + hour, "%Y-%m-%d%H") // 3600), train(active(data)), 1))
    for plan in plans:
        table, when = collections.Counter(), collections.defaultdict(list)
        for number, cam in enumerate(sorted({x["cam"] for x in labels}), 1):
            files = sorted(grids[cam], key=lambda g: g[0])
            evening = collections.defaultdict(list)
            for at, A in files:
                evening[int(at // K["SLOT"])] += train(A)
            keys = sorted(evening)
            half = keys[len(keys) // 2]
            masks = {}
            for later in (False, True):
                m = masks[later] = Mask()
                feed = prior[cam] if plan != "half" else []
                if plan != "prior":
                    feed = feed + [(k * K["SLOT"] // 3600, evening[k], None) for k in keys if (k < half) == later]
                for hour, parts, need in sorted(feed, key=lambda f: f[0]):
                    m.slot(parts, hour, need)
            for x in [x for x in labels if x["cam"] == cam]:
                s = x["start_ms"] / 1000
                at, A = [g for g in files if g[0] <= s][-1]
                a, b = round((s - at) * 5), round(((x["end_ms"] or x["start_ms"]) / 1000 - at) * 5)
                v = judge(prepare(A), a, b, masks[int(at // K["SLOT"]) >= half])
                table[x["label"], v[0], v[1]] += 1
                if v[2] is not None:
                    when[v[0], v[1]].append((max(0, v[2] + K["LAG"]) / 5, a >= K["WARM"] + K["BACK"]))
                if per_event:
                    print("  ", cam, x["event"], x["label"], v, "start frame", a, "of", len(A))
            print(f"{plan:6} camera {number}: mask cells (percent of the picture after growing)", [(len(m.on), round(len(grow(m.on)) / 7.68, 1)) for m in masks.values()])
        for key, n in sorted(table.items(), key=str):
            print(f"{plan:6} {key[0]:13} {key[1]:9} {key[2]!s:32} {n}")
        bad = [(k, n) for k, n in table.items() if k[0] != "real"]
        print(f"{plan:6} not real: filtered {sum(n for k, n in bad if k[1] == 'filtered')} of {sum(n for _, n in bad)};",
              "real: filtered", sum(n for k, n in table.items() if k[0] == "real" and k[1] == "filtered"), "of", sum(x["label"] == "real" for x in labels))
        for key, v in sorted(when.items(), key=str):
            w = sorted(s for s, warm in v if warm)
            if w:
                print(f"{plan:6} seconds to {key[0]}, {key[1]} (warm look-back only): n {len(w)}, at open {w.count(0)}, median {w[len(w)//2]}, max {w[-1]}")


if __name__ == "__main__":
    main()
