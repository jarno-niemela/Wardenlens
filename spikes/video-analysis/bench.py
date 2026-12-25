#!/usr/bin/env python3
"""ADR 0017 appendix A: decoder cost and delay on synthetic video. Run: python3 -I bench.py FFMPEG WORKDIR STEP...
Steps: clips | cpu | main | live | cuvid | grid. FFMPEG is the program under test; the clips are made with `ffmpeg` of the PATH.
Everything is child of this process, so its rusage (os.wait4) is the child's own CPU and peak memory."""
import os, subprocess, sys, threading, time

FF, DIR, STEPS = sys.argv[1], sys.argv[2], sys.argv[3:]
SECS = 30
SUB = [("a", 640, 480, 10, "700k"), ("b", 640, 480, 10, "700k"), ("c", 704, 576, 25, "1M"), ("d", 640, 360, 15, "500k"), ("e", 640, 360, 25, "700k")]
MAIN = [("m1", 2560, 1920, 17, "6M"), ("m2", 2560, 1440, 25, "6M"), ("m3", 1920, 1080, 15, "4M")]
path = lambda n: os.path.join(DIR, n + ".mp4")


def args(extra=(), codec=()):
    return [FF, "-hide_banner", "-loglevel", "error", "-nostats", "-protocol_whitelist", "pipe", "-threads", "1", "-flags", "low_delay",
            *codec, *extra, "-probesize", "4096", "-analyzeduration", "0", "-f", "mov", "-i", "pipe:0", "-an", "-sn", "-dn", "-filter_threads", "1", "-vf",
            "fps=5,scale=320:240:flags=area,format=yuv420p", "-fps_mode", "passthrough", "-f", "rawvideo", "-flush_packets", "1", "pipe:1"]


def run(cmd, name, out=subprocess.DEVNULL):
    t = time.monotonic()
    with open(name, "rb") as f:
        p = subprocess.Popen(cmd, stdin=f, stdout=out, env={})
    _, status, ru = os.wait4(p.pid, 0)
    return status, ru.ru_utime + ru.ru_stime, ru.ru_maxrss / 1024, time.monotonic() - t


def clips():
    for n, w, h, fps, rate in SUB + MAIN:
        subprocess.run(["nice", "-n", "15", "ffmpeg", "-y", "-hide_banner", "-loglevel", "error", "-f", "lavfi", "-i",
                        f"testsrc2=size={w}x{h}:rate={fps},noise=alls=8:allf=t", "-t", str(SECS if h < 1000 else 10), "-c:v", "libx264", "-profile:v", "high",
                        "-preset", "veryfast", "-threads", "1", "-bf", "0", "-g", str(2 * fps), "-b:v", rate, "-pix_fmt", "yuv420p", "-movflags",
                        "+frag_every_frame+empty_moov+default_base_moof", path(n)], check=True)


def cpu(which, extra=(), label="all frames"):
    for n, w, h, fps, _ in which:
        s, c, rss, _ = run(args(extra), path(n))
        secs = SECS if h < 1000 else 10
        print(f"{label:11} {w}x{h}@{fps}: status {s}, {100 * c / secs:.1f} % of a core, peak {rss:.0f} MiB")


def pieces(name):
    d, k, head, frags = open(name, "rb").read(), 0, b"", []
    while k < len(d):
        n, kind = int.from_bytes(d[k:k + 4], "big"), d[k + 4:k + 8]
        if kind == b"moof":
            frags.append(d[k:k + n])
        elif kind == b"mdat":
            frags[-1] += d[k:k + n]
        elif not frags:
            head += d[k:k + n]
        k += n
    return head, frags


def live(codec=(), label="live"):
    """All five sub clips in real time, one fragment per frame: total CPU, memory, and the time from sending a frame to its picture."""
    lock, late, use, counts = threading.Lock(), [], [], []

    def one(n, fps):
        head, frags = pieces(path(n))
        p = subprocess.Popen(args(codec=codec), stdin=subprocess.PIPE, stdout=subprocess.PIPE, env={})
        sent, got = [], []

        def read():
            while len(p.stdout.read(115200)) == 115200:
                got.append(time.monotonic())
        r = threading.Thread(target=read)
        r.start()
        p.stdin.write(head)
        t0 = time.monotonic()
        for i, f in enumerate(frags):
            time.sleep(max(0, t0 + i / fps - time.monotonic()))
            sent.append(time.monotonic())
            p.stdin.write(f)
            p.stdin.flush()
        p.stdin.close()
        r.join()
        _, status, ru = os.wait4(p.pid, 0)
        with lock:
            use.append((ru.ru_utime + ru.ru_stime, ru.ru_maxrss / 1024, status))
            counts.append((len(frags), len(got)))
            late.extend(g - sent[min(len(sent) - 1, round(k * fps / 5))] for k, g in enumerate(got[:-2]))
    ts = [threading.Thread(target=one, args=(n, fps)) for n, _, _, fps, _ in SUB]
    [t.start() for t in ts]
    [t.join() for t in ts]
    late.sort()
    print(f"{label}: 5 streams, {SECS} s: {100 * sum(u[0] for u in use) / SECS:.1f} % of a core in all, peak {max(u[1] for u in use):.0f} MiB each,",
          f"{sum(u[1] for u in use):.0f} MiB in all; frames in/out {counts}; delay median {1000 * late[len(late) // 2]:.0f} ms,",
          f"p95 {1000 * late[int(len(late) * .95)]:.0f} ms, max {1000 * late[-1]:.0f} ms; status {[u[2] for u in use]}")


def grid():
    for n in ("a", "c"):
        yuv = os.path.join(DIR, n + ".yuv")
        with open(yuv, "wb") as f:
            run(args(), path(n), f)
        s, c, rss, _ = run([os.path.join(DIR, "grid")], yuv)
        print(f"grid {n}: {100 * c / SECS:.2f} % of a core, peak {rss:.0f} MiB, status {s}, {os.path.getsize(yuv) // 115200} frames")


for step in STEPS:
    {"clips": clips, "cpu": lambda: cpu(SUB), "main": lambda: (cpu(MAIN), cpu(MAIN, ("-skip_frame", "nokey"), "keyframes")), "live": live,
     "cuvid": lambda: live(("-c:v", "h264_cuvid"), "cuvid"), "grid": grid}[step]()
