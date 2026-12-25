#!/usr/bin/env python3
"""ADR 0017 sections 4 and 5 as a prototype over stored cell grids; prints counts only.

Run: python3 -I rules.py DIR [--per-event] [--set NAME=VALUE ...] [--plan halves|online|prior]
DIR holds labels.json ([{cam,event,start_ms,end_ms,label}]), grid2/<cam>-<YYYY-MM-DD-HHMMSS-mmm> and bgrid/<cam>-<DDHH>
(both: 768 bytes per frame at 5 fps, changed pixels of 100 per cell; the first 25 frames are warm-up).
The data comes from real cameras and stays outside the repository.

Two differences from the product: the stored background was not re-seeded after a light step, so the second look here
counts FRESH cells (active now, not in the 5 frames before); and the picture mode (day or infrared) is unknown.
"""
import collections, datetime, glob, json, os, sys

K = dict(CELL=20, STEP=384, WIDE=115, GAP=2, BACK=15, MIN2=3, STREAK_MAX=2, STREAK_CELLS=3, STREAK_BACK=5, STREAK_WAIT=3,
         SEED=15, LOOK=40, HOLD=25, SLOT=300, RATE=0.05, ON=0.20, OFF=0.10, HITS=3, TRAVEL=4, GROW=1, BIG_MUL=2, BIG_ADD=6, WARM=25, LAG=2, TIMES=2, TIME=50)  # TIMES is 4 in the product: a stored clip covers one minute of its 5-minute slot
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


def tracks(frames, first):
    """Space-time components: blobs that touch (one cell apart at most) within GAP+1 frames are one track."""
    live, done = [], []
    for t, cells in enumerate(frames, first):
        for blob in blobs(cells) if len(cells) <= K["WIDE"] else []:
            near = grow(blob)
            mine = [tr for tr in live if any(near & tr[u] for u in range(t - K["GAP"] - 1, t + 1) if u in tr)]
            new = {t: set(blob)}
            for tr in mine:
                for u, c in tr.items():
                    new.setdefault(u, set()).update(c)
            live = [tr for tr in live if all(tr is not m for m in mine)] + [new]
        done += [tr for tr in live if t - max(tr) > K["GAP"]]
        live = [tr for tr in live if t - max(tr) <= K["GAP"]]
    return done + live


def travels(tr):
    mid = [(sum(i % 32 for i in c) / len(c), sum(i // 32 for i in c) / len(c)) for c in tr.values()]
    way = max(max(m[k] for m in mid) - min(m[k] for m in mid) for k in (0, 1))
    size = max(1 + max(max(f(i) for i in c) - min(f(i) for i in c) for f in (lambda i: i % 32, lambda i: i // 32))
               for c in tr.values())
    return way >= max(K["TRAVEL"], size)


class Mask:
    def __init__(self):
        self.share, self.weight, self.hits, self.size, self.on = [0.0] * 768, [0.0] * 768, [0] * 768, [0.0] * 768, set()

    def slot(self, trs):
        times, crossed, peak = collections.defaultdict(set), set(), collections.Counter()
        for tr in trs:
            cells = set().union(*tr.values())
            if len(tr) < K["MIN2"]:
                continue
            if travels(tr):
                crossed |= grow(cells)
                continue
            for t, c in tr.items():
                for i in c:
                    times[i].add(t // K["TIME"])
                for b in blobs(c):
                    for i in b:
                        peak[i] = max(peak[i], len(b))
        hit = {i for i in times if len(times[i]) >= K["TIMES"]}  # it comes back again and again, a passer-by does not
        if not hit - crossed:
            return
        for i in set(range(768)) - crossed:
            on = i in hit
            self.weight[i] += K["RATE"] * (1 - self.weight[i])
            self.share[i] += K["RATE"] * (on - self.share[i])
            if on:
                self.hits[i] = min(255, self.hits[i] + 1)
                self.size[i] = max(peak[i], self.size[i] * 0.9 + peak[i] * 0.1)
            r = self.share[i] / self.weight[i]
            if self.hits[i] >= K["HITS"] and r >= K["ON"]:
                self.on.add(i)
            elif i in self.on and r < K["OFF"]:
                self.on.discard(i)
                self.hits[i] = 0


def judge(A, a, b, mask):
    """-> (verdict, reason, frames after the open at which it was first set, end state reached)."""
    M = mask.on
    for _ in range(K["GROW"]):
        M = grow(M)
    lo, verdict = max(K["WARM"], a - K["BACK"]), ("pending", None, None)
    step = None
    end = min(len(A), b + K["HOLD"])
    t = max(a - K["LAG"], lo)  # frames reach the judge LAG frames late
    for u in range(lo, t + 1):
        if u < len(A) and len(A[u]) > K["STEP"]:
            step = u
    while t < len(A) and (t < end or (step is not None and t <= step + K["SEED"] + K["LOOK"])):
        if len(A[t] - A[t - 1]) > K["STEP"] or (len(A[t]) > K["STEP"] and step is None):
            step = t
        if step is not None:
            seen = range(max(step + K["SEED"], lo), t + 1)
            fresh = [A[u] - frozenset().union(*A[max(0, u - 5):u]) for u in seen]
            if sum(len(f) >= 2 for f in fresh) >= K["MIN2"]:
                return ("real", "after a light step", t - a)
            if t == step + K["SEED"] + K["LOOK"] and verdict[0] == "pending":
                verdict = ("filtered", "light change", t - a)
            t += 1
            continue
        streak = usual = block = False
        for tr in tracks(A[lo:t + 1], lo):
            out = [len(c - M) for c in tr.values()]
            if sum(n >= 2 for n in out) >= K["MIN2"]:
                return ("real", "outside", t - a)
            large = 0
            for c in tr.values():
                for bl in blobs(c):
                    s = max((mask.size[i] for i in bl & mask.on), default=None)
                    large += s is not None and len(bl) > max(K["BIG_MUL"] * s, s + K["BIG_ADD"])
            if large >= K["MIN2"]:
                return ("real", "much larger", t - a)
            if any(out):
                ended = t - max(tr) > K["GAP"]
                if sum(n > 0 for n in out) >= K["MIN2"] or not ended:
                    block = True
                elif len(tr) <= K["STREAK_MAX"] and max(out) >= K["STREAK_CELLS"] and min(tr) >= a - K["STREAK_BACK"]:
                    streak |= t - max(tr) >= K["STREAK_WAIT"]
            usual |= sum(len(c & M) >= 2 for c in tr.values()) >= K["MIN2"]
        if any(len(c) > K["WIDE"] for c in A[lo:t + 1]):
            block = True
        if verdict[0] == "pending" and not block and (usual or streak):
            verdict = ("filtered", "usual motion" if usual else "streak", t - a)
        t += 1
    return verdict if verdict[0] != "pending" else ("none", "no evidence" if t >= end and end == b + K["HOLD"] else "frames end", None)


def active(data):
    return [frozenset(i for i, v in enumerate(data[k:k + 768]) if v >= K["CELL"]) for k in range(0, len(data) - 767, 768)]


def train_tracks(A, first=0):
    calm, wait = [], K["WARM"]
    for c in A:
        wait = 100 if len(c) > K["WIDE"] else wait - 1  # the stored background needs 20 s after a wide change
        calm.append(frozenset() if wait > 0 else c)
    return tracks(calm, first)


def main():
    root, plans, per_event = sys.argv[1], ["halves", "online", "prior"], "--per-event" in sys.argv
    for i, arg in enumerate(sys.argv):
        if arg == "--set":
            name, value = sys.argv[i + 1].split("=")
            K[name] = type(K[name])(float(value))
        if arg == "--plan":
            plans = [sys.argv[i + 1]]
    labels = json.load(open(os.path.join(root, "labels.json")))
    grids, prior = collections.defaultdict(list), collections.defaultdict(list)
    for f in glob.glob(os.path.join(root, "grid2", "*")):
        cam, *d = os.path.basename(f).split("-")
        at = datetime.datetime.strptime("-".join(d[:4]), "%Y-%m-%d-%H%M%S").replace(tzinfo=datetime.UTC).timestamp()
        grids[cam].append((at + int(d[4]) / 1000, active(open(f, "rb").read())))
    for f in sorted(glob.glob(os.path.join(root, "bgrid", "*"))):
        data = open(f, "rb").read()
        if not f.endswith(".part") and len(data) >= 60 * 768:
            prior[os.path.basename(f).split("-")[0]].append(active(data))
    for plan in plans:
        table, when = collections.Counter(), collections.defaultdict(list)
        for cam in sorted({x["cam"] for x in labels}):
            files = sorted(grids[cam], key=lambda g: g[0])
            slots = collections.defaultdict(list)
            for at, A in files:
                slots[int(at // K["SLOT"])] += train_tracks(A, round(at % K["SLOT"] * 5))
            keys = sorted(slots)
            half = keys[len(keys) // 2]
            memo = {}

            def mask_for(slot):
                use = {"halves": [k for k in keys if (k < half) != (slot < half)], "online": [k for k in keys if k < slot],  # after the clips of the days before
                       "prior": []}[plan]
                if tuple(use) not in memo:
                    m = Mask()
                    for A in prior[cam] if plan != "halves" else []:
                        m.slot(train_tracks(A))
                    for k in use:
                        m.slot(slots[k])
                    memo[tuple(use)] = m
                return memo[tuple(use)]

            for x in [x for x in labels if x["cam"] == cam]:
                s = x["start_ms"] / 1000
                at, A = [g for g in files if g[0] <= s][-1]
                a, b = round((s - at) * 5), round(((x["end_ms"] or x["start_ms"]) / 1000 - at) * 5)
                v = judge(A, a, b, mask_for(int(at // K["SLOT"])))
                table[x["label"], v[0], v[1]] += 1
                if v[2] is not None:
                    when[v[0], v[1]].append((max(0, v[2] + K["LAG"]) / 5, a >= K["WARM"] + K["BACK"]))
                if per_event:
                    print("  ", cam, x["event"], x["label"], v, "start frame", a, "of", len(A))
            print(plan, cam, "mask cells before growing (percent of the picture after)",
                  [(len(m.on), round(len(grow(m.on)) / 7.68, 1)) for m in ([memo[k] for k in memo] if plan != "online" else [memo[max(memo)]])])
        for key, n in sorted(table.items(), key=str):
            print(f"{plan:7} {key[0]:13} {key[1]:9} {key[2]!s:19} {n}")
        bad = [(k, n) for k, n in table.items() if k[0] != "real"]
        print(f"{plan:7} not real: filtered {sum(n for k, n in bad if k[1] == 'filtered')} of {sum(n for _, n in bad)};",
              "real: filtered", sum(n for k, n in table.items() if k[0] == "real" and k[1] == "filtered"), "of", sum(x["label"] == "real" for x in labels))
        for key, v in sorted(when.items(), key=str):
            w = sorted(s for s, warm in v if warm)
            if w:
                print(f"{plan:7} seconds to {key[0]}, {key[1]} (warm look-back only): n {len(w)}, at open {w.count(0)}, median {w[len(w)//2]}, max {w[-1]}")


if __name__ == "__main__":
    main()
