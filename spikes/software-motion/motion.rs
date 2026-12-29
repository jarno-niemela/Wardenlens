// ADR 0019 prototype (throwaway): five motion detection methods on synthetic grey frames, 320x240 at 5 fps.
// Build: rustc -O -C target-cpu=x86-64 motion.rs     `--cfg wide` uses f64 in place of f32 (section 5, tolerance)
//   motion gen SCENE            raw grey frames to stdout
//   motion run SCENE [cells]    frames from stdin; one row per method, or every frame's active cells
//   motion scenes               the names of the scenes
#[path = "rules/src/lib.rs"]
mod rules;
use rules::{Rules, Seen, Sight, Signal};
use std::io::{Read, Write};
use std::time::Instant;
#[cfg(not(wide))]
type F = f32;
#[cfg(wide)]
type F = f64;
const W: usize = 320;
const H: usize = 240;
const N: usize = W * H;
const WARM: usize = 25;
type Cells = [bool; 768];

// ---------- scenes ----------
const SCENES: [&str; 42] = [
    "still", "still-night", "sway", "walk", "slow", "fast", "small", "low-contrast", "step-even", "step-lamp", "step-spot", "drift-even", "drift-cloud", "walk-by-sway", "stop-and-stay",
    "lens-part", "lens-all", "flash-1", "flash-2", "flash-3", "brief", "flat-12", "flat-20", "covered", "dark-walk", "dark-torch", "dark-30", "dark-20", "dark-lamp",
    "patchy-20", "patchy-30", "fade-3", "fade-5", "fade-10", "near-coat", "strobe-short", "clock", "covered-clock", "dark-clock", "dark-walk-clock", "dark-walk-plant", "tree-half",
];
struct Dice(u64);
impl Dice {
    fn unit(&mut self) -> f32 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 >> 40) as f32 / 16_777_216.0
    }
    fn normal(&mut self) -> f32 {
        (0..6).map(|_| self.unit()).sum::<f32>() * 1.414 - 4.243
    }
}
fn hash(x: i32, y: i32, s: u32) -> f32 {
    let mut h = (x as u32).wrapping_mul(0x9E37_79B1) ^ (y as u32).wrapping_mul(0x85EB_CA77) ^ s.wrapping_mul(0xC2B2_AE3D);
    h = (h ^ (h >> 15)).wrapping_mul(0x2C1B_3C6D);
    h = (h ^ (h >> 12)).wrapping_mul(0x297A_2D39);
    ((h ^ (h >> 15)) >> 8) as f32 / 16_777_216.0 * 2.0 - 1.0
}
fn texture(x: f32, y: f32, scale: f32, seed: u32) -> f32 {
    let (x, y) = (x / scale, y / scale);
    let (i, j) = (x.floor(), y.floor());
    let s = |v: f32| v * v * (3.0 - 2.0 * v);
    let (u, v) = (s(x - i), s(y - j));
    let (i, j) = (i as i32, j as i32);
    let a = hash(i, j, seed) * (1.0 - u) + hash(i + 1, j, seed) * u;
    let b = hash(i, j + 1, seed) * (1.0 - u) + hash(i + 1, j + 1, seed) * u;
    a * (1.0 - v) + b * v
}
fn length(scene: &str) -> usize {
    match scene { "sway" | "walk-by-sway" => 900, _ => 325 }
}
/// Width, height, contrast, speed in pixels per frame, first frame.
fn object(scene: &str) -> Option<(f32, f32, f32, f32, usize)> {
    Some(match scene {
        "walk" => (24.0, 60.0, -45.0, 8.0, 100),
        "slow" => (24.0, 60.0, -45.0, 0.5, 100),
        "fast" => (24.0, 60.0, -45.0, 40.0, 100),
        "small" => (6.0, 12.0, -45.0, 1.5, 100),
        "flash-1" | "flash-2" | "flash-3" => (24.0, 60.0, -45.0, 4.0, 100),
        "lens-part" => (220.0, 240.0, -40.0, 0.0, 100),
        "lens-all" => (320.0, 240.0, -40.0, 0.0, 100),
        "brief" => (100.0, 240.0, -40.0, 170.0, 100),
        "flat-12" => (24.0, 60.0, -12.0, 8.0, 100),
        "flat-20" => (24.0, 60.0, -20.0, 8.0, 100),
        "strobe-short" | "dark-walk-clock" | "dark-walk-plant" => (24.0, 60.0, -45.0, 8.0, 100),
        "patchy-20" => (7.0, 47.0, 70.0, 2.0, 100),
        "patchy-30" => (7.0, 67.0, 70.0, 2.0, 100),
        "near-coat" => (320.0, 240.0, -70.0, 40.0, 100),
        "dark-walk" | "dark-30" | "dark-20" | "dark-lamp" => (24.0, 60.0, -45.0, 8.0, 100),
        "dark-torch" => (12.0, 12.0, 1500.0, 8.0, 100),
        "low-contrast" => (24.0, 60.0, -14.0, 8.0, 100),
        "walk-by-sway" => (24.0, 60.0, -45.0, 8.0, 700),
        "stop-and-stay" => (24.0, 60.0, -45.0, 8.0, 100),
        _ => return None,
    })
}
/// The object's box at a frame, while it is in the picture.
fn place(scene: &str, n: usize) -> Option<(f32, f32, f32, f32)> {
    let (w, h, _, v, from) = object(scene)?;
    let mut t = n.checked_sub(from)? as f32;
    if scene == "stop-and-stay" { t = t.min(20.0); }
    let start = if scene == "slow" { 60.0 } else { -w + 1.0 };
    let x = if scene == "brief" { -w + v * (t + 1.0) } else { start + v * t };
    if scene.starts_with("lens") { return Some((0.0, 0.0, w, h)); }
    if scene == "near-coat" { return (t < 28.0).then_some((0.0, 0.0, (v * (t + 1.0)).min(320.0), h)); }
    let y = if scene == "brief" { 0.0 } else if scene.starts_with("patchy") { 100.0 } else { 130.0 };
    (x < W as f32).then_some((x, y, w, h))
}
fn draw(scene: &str, n: usize, base: &[f32], dice: &mut Dice, out: &mut [u8]) {
    let sigma = if scene == "still-night" { 8.0 } else { 3.0 };
    let t = n as f32;
    let at = place(scene, n);
    for y in 0..H {
        for x in 0..W {
            let (fx, fy) = (x as f32, y as f32);
            let mut v = if scene.starts_with("flat") { 110.0 } else { base[y * W + x] };
            if (scene.contains("sway") || scene.ends_with("plant") || scene == "tree-half") && (200..270).contains(&x) && (60..130).contains(&y) {
                let move_x = 5.0 * (t * 0.55 + fy * 0.05).sin() + 2.0 * (t * 0.23).sin();
                v = 90.0 + 45.0 * texture(fx + move_x, fy, 9.0, 7);
            }
            if let (Some((ox, oy, ow, oh)), Some((_, _, contrast, ..))) = (at, object(scene)) {
                if fx >= ox && fx < ox + ow && fy >= oy && fy < oy + oh {
                    v = if scene.starts_with("patchy") { if (fy - oy) % if scene == "patchy-20" { 20.0 } else { 30.0 } < 7.0 { 180.0 } else { v } }
                        else if scene.starts_with("flat") || scene == "dark-torch" { 110.0 + contrast }
                        else if scene.starts_with("lens") { let d = if scene == "lens-part" { 25.0 } else { 60.0 } * ((n as f32 - 100.0) * 1.7).sin(); 70.0 + 50.0 * texture(fx + d, fy + d, 25.0, 9) }
                        else if scene == "brief" { 70.0 + 35.0 * texture(fx - ox, fy, 25.0, 9) }
                        else { 110.0 + contrast + contrast.abs() * 0.5 * texture(fx - ox, fy - oy, 6.0, 9) };
                }
            }
            v = match scene {
                "flash-1" | "flash-2" | "flash-3" if n >= 100 && (n - 100) / (scene.as_bytes()[6] - b'0') as usize % 2 == 0 => v * (1.0 + 0.9 * (-(fx / 200.0).powi(2)).exp()),
                "strobe-short" if (100..145).contains(&n) && n % 2 == 0 => v * (1.0 + 0.9 * (-(fx / 200.0).powi(2)).exp()),
                "fade-3" | "fade-5" | "fade-10" if n >= 150 => v * (1.0 + 0.9 * ((n - 149) as f32 / scene[5..].parse::<f32>().unwrap()).min(1.0) * (-(fx / 200.0).powi(2)).exp()),
                "covered" | "covered-clock" if n >= 150 => 15.0,
                // the plant stands in the light of a lamp, the person walks in the dark
                "dark-walk-plant" if (190..280).contains(&x) && (50..125).contains(&y) => v,
                "tree-half" => v * 0.5,
                "dark-walk" | "dark-torch" | "dark-clock" | "dark-walk-clock" | "dark-walk-plant" => v * 0.1,
                "dark-30" => v * 0.3,
                "dark-20" => v * 0.2,
                // one street lamp at the upper middle; the person walks through the edge of its light
                "dark-lamp" => v * (0.1 + 0.7 * (-((fx - 160.0).powi(2) + (fy - 90.0).powi(2)) / 3600.0).exp()),
                "step-even" if n >= 150 => v + 40.0,
                "step-lamp" if n >= 150 => v * (1.0 + 0.9 * (-(fx / 200.0).powi(2)).exp()),
                "step-spot" if n >= 150 => v * (1.0 + 0.9 * (-((fx - 90.0).powi(2) + (fy - 150.0).powi(2)) / 1500.0).exp()),
                "drift-even" => v + 60.0 * (t / 325.0),
                "drift-cloud" if n >= 150 => v * (1.0 + 0.5 * ((t - 150.0) / 50.0).min(1.0) * (1.0 - fx / 320.0)),
                _ => v,
            };
            // one line of text burnt in by the camera; the last two of its 12 digits tick every 10 s and every second
            if scene.ends_with("clock") && (4..124).contains(&x) && (4..18).contains(&y) {
                let (digit, dx) = ((x - 4) / 10, (x - 4) % 10);
                let tick = match digit { 10 => n / 50, 11 => n / 5, _ => 0 } as u32;
                if dx < 8 && hash((dx / 2) as i32, ((y - 4) / 2) as i32, 77 + digit as u32 * 13 + tick * 101) > 0.0 { v = 235.0; }
            }
            out[y * W + x] = (v + sigma * dice.normal()).round().clamp(0.0, 255.0) as u8;
        }
    }
}

// ---------- shared ----------
fn smooth(luma: &[u8], out: &mut [F]) {
    let mut col = [0u16; W + 2];
    for y in 0..H {
        let (a, b) = (y.saturating_sub(1), (y + 1).min(H - 1));
        for x in 0..W { col[x + 1] = (a..=b).map(|r| u16::from(luma[r * W + x])).sum(); }
        let rows = (b - a + 1) as F;
        for x in 0..W {
            let c = if x == 0 || x == W - 1 { 2.0 } else { 3.0 };
            out[y * W + x] = F::from(col[x] + col[x + 1] + col[x + 2]) / (rows * c);
        }
    }
}
fn median(values: &[F], sort: &mut [F]) -> F {
    sort.copy_from_slice(values);
    *sort.select_nth_unstable_by(N / 2, F::total_cmp).1
}
fn cells(changed: impl Fn(usize) -> bool) -> Cells {
    let mut out = [false; 768];
    for (c, o) in out.iter_mut().enumerate() {
        let (cx, cy) = (c % 32 * 10, c / 32 * 10);
        let mut k = 0;
        for y in cy..cy + 10 { for x in cx..cx + 10 { k += u8::from(changed(y * W + x)); } }
        *o = k >= 20;
    }
    out
}
#[derive(Clone, Copy, PartialEq)]
enum Order { Start, Reseed, Settle, Steady }
trait Method { fn step(&mut self, b: &[F], order: Order) -> Cells; }

// ---------- 1 three-frame difference ----------
struct Diff { p1: Vec<F>, p2: Vec<F>, d1: Vec<F>, d2: Vec<F>, s: Vec<F> }
impl Method for Diff {
    fn step(&mut self, b: &[F], o: Order) -> Cells {
        if o == Order::Start { self.p1.copy_from_slice(b); }
        if o == Order::Start || o == Order::Reseed { self.p2.copy_from_slice(&self.p1); }
        for k in 0..N { self.d1[k] = b[k] - self.p1[k]; self.d2[k] = b[k] - self.p2[k]; }
        let (m1, m2) = (median(&self.d1, &mut self.s), median(&self.d2, &mut self.s));
        let c = cells(|k| (self.d1[k] - m1).abs() > 10.0 && (self.d2[k] - m2).abs() > 10.0);
        std::mem::swap(&mut self.p1, &mut self.p2);
        self.p1.copy_from_slice(b);
        c
    }
}
// ---------- 2 running average (#814) ----------
struct Average { last: Vec<F>, g: Vec<F>, d: Vec<F>, s: Vec<F> }
impl Average {
    fn update(&mut self, b: &[F], o: Order) {
        if o == Order::Start { self.g.copy_from_slice(b); }
        if o == Order::Reseed { self.g.copy_from_slice(&self.last); }
        let r = if o == Order::Steady { 0.03 } else { 0.2 };
        for k in 0..N { self.d[k] = b[k] - self.g[k]; self.g[k] += r * self.d[k]; }
        self.last.copy_from_slice(b);
    }
}
impl Method for Average {
    fn step(&mut self, b: &[F], o: Order) -> Cells {
        self.update(b, o);
        let m = median(&self.d, &mut self.s);
        cells(|k| (self.d[k] - m).abs() > 10.0)
    }
}
// ---------- 3 Gaussian mixture (Stauffer and Grimson 1999, own rates per their footnote 3) ----------
struct Mixture { p: Vec<[[F; 3]; 3]>, last: Vec<F>, d: Vec<F>, s: Vec<F>, fg: Vec<bool>, n: u32 }
const ALPHA: F = 0.002; const T: F = 0.9; const V0: F = 100.0; const VMIN: F = 16.0; const VMAX: F = 100.0;
impl Method for Mixture {
    fn step(&mut self, b: &[F], o: Order) -> Cells {
        if o == Order::Start || o == Order::Reseed {
            let from = if o == Order::Start { b } else { &self.last };
            for (p, &x) in self.p.iter_mut().zip(from) { *p = [[1.0, x, V0], [0.0, 0.0, V0], [0.0, 0.0, V0]]; }
            self.n = 1;
        }
        self.n += 1;
        let a = (1.0 / self.n as F).max(ALPHA);
        let r = if o == Order::Steady { 0.03 } else { 0.2 };
        for k in 0..N { self.d[k] = b[k] - self.p[k][0][1]; }
        let m = median(&self.d, &mut self.s);
        for k in 0..N {
            let p = &mut self.p[k];
            let x = b[k];
            // sorted by weight; background = first ones whose weights sum to more than T
            let (mut sum, mut hit, mut bg) = (0.0, 3, false);
            for (i, c) in p.iter().enumerate() {
                let d = x - m - c[1];
                if c[0] > 0.0 && d * d < 6.25 * c[2] { hit = i; bg = sum <= T; break; }
                sum += c[0];
            }
            self.fg[k] = !bg;
            for c in p.iter_mut() { c[0] *= 1.0 - a; }
            if hit == 3 {
                p[2] = [a, x, V0];
                hit = 2;
            } else {
                let c = &mut p[hit];
                let d = x - c[1];
                c[0] += a; c[1] += r * d;
                c[2] = (c[2] + r * (d * d - c[2])).clamp(VMIN, VMAX);
            }
            let total = p[0][0] + p[1][0] + p[2][0];
            for c in p.iter_mut() { c[0] /= total; }
            while hit > 0 && p[hit][0] > p[hit - 1][0] { p.swap(hit, hit - 1); hit -= 1; }
        }
        self.last.copy_from_slice(b);
        cells(|k| self.fg[k])
    }
}
// ---------- 4 census against the running average ----------
struct Census { a: Average, old: Vec<F>, ch: Vec<bool> }
const REACH: usize = 3;
impl Method for Census {
    fn step(&mut self, b: &[F], o: Order) -> Cells {
        if o == Order::Start { self.a.g.copy_from_slice(b); }
        if o == Order::Reseed { let l = std::mem::take(&mut self.a.last); self.a.g.copy_from_slice(&l); self.a.last = l; }
        self.old.copy_from_slice(&self.a.g);
        self.a.update(b, if o == Order::Steady { o } else { Order::Settle });
        let g = &self.old;
        let near = [-(REACH as isize) * (W as isize + 1), -(REACH as isize) * W as isize, -(REACH as isize) * (W as isize - 1), -(REACH as isize),
            REACH as isize, REACH as isize * (W as isize - 1), REACH as isize * W as isize, REACH as isize * (W as isize + 1)];
        self.ch.fill(false);
        for y in REACH..H - REACH { 
            for x in REACH..W - REACH {
                let k = y * W + x;
                let (eb, eg) = (6.0 + 0.04 * b[k], 6.0 + 0.04 * g[k]);
                let mut n = 0u8;
                for o in near {
                    let j = k.wrapping_add_signed(o);
                    let (p, q) = (b[j] - b[k], g[j] - g[k]);
                    let digit = |v: F, e: F| i8::from(v > e) - i8::from(v < -e);
                    // a digit differs only if the local contrast also moved by more than the band: no flicker at its edge
                    n += u8::from(digit(p, eb) != digit(q, eg) && (p - q).abs() > eb);
                }
                self.ch[k] = n >= 2;
            }
        }
        cells(|k| self.ch[k])
    }
}
// ---------- 5 block flow, net travel per cell ----------
struct Flow { hist: Vec<Vec<u8>>, d: Vec<F>, s: Vec<F>, acc: [[f32; 2]; 768], full: bool, v: [[i32; 2]; 768] }
const R: i32 = 16; const BASE: usize = 2; const NET: f32 = 16.0; const MOST: usize = 115;
fn sad(a: &[u8], b: &[u8], ax: usize, ay: usize, bx: usize, by: usize, m: i16, stop: u32) -> u32 {
    let mut s = 0u32;
    for r in 0..10 {
        let (p, q) = (&a[(ay + r) * W + ax..][..10], &b[(by + r) * W + bx..][..10]);
        s += p.iter().zip(q).map(|(&p, &q)| (i16::from(p) - i16::from(q) - m).unsigned_abs() as u32).sum::<u32>();
        if s >= stop { break; }
    }
    s
}
impl Method for Flow {
    fn step(&mut self, b: &[F], o: Order) -> Cells {
        let now: Vec<u8> = b.iter().map(|v| v.round() as u8).collect();
        if o == Order::Start { self.hist = vec![now.clone(); BASE]; self.acc = [[0.0; 2]; 768]; }
        if o == Order::Reseed { let l = self.hist[BASE - 1].clone(); self.hist = vec![l; BASE]; self.acc = [[0.0; 2]; 768]; }
        let old = &self.hist[0];
        for k in 0..N { self.d[k] = F::from(now[k]) - F::from(old[k]); }
        let m = median(&self.d, &mut self.s) as i16;
        let mut next = [[0.0f32; 2]; 768];
        // more changed blocks than a wide change: no search, the changed blocks are the result
        let all: Cells = std::array::from_fn(|c| { let (x, y) = (c % 32 * 10, c / 32 * 10); sad(&now, old, x, y, x, y, m, u32::MAX) > 400 });
        let many = all.iter().filter(|c| **c).count() > MOST;
        for c in 0..768 {
            let (x, y) = (c % 32 * 10, c / 32 * 10);
            let zero = sad(&now, old, x, y, x, y, m, u32::MAX);
            self.v[c] = [0, 0];
            let keep = self.acc[c];
            next[c] = [keep[0] * 0.9, keep[1] * 0.9]; // nothing seen: fades
            if zero <= 400 && !(self.full && (320..320 + MOST).contains(&c)) { continue; }
            if many { continue; }
            let (mut best, mut v) = (zero, [0, 0]);
            for dy in -R..=R { for dx in -R..=R {
                let (bx, by) = (x as i32 - dx, y as i32 - dy);
                if bx < 0 || by < 0 || bx > W as i32 - 10 || by > H as i32 - 10 { continue; }
                let cost = 6 * (dx.unsigned_abs() + dy.unsigned_abs());
                let limit = if self.full { u32::MAX } else { best };
                let s = sad(&now, old, x, y, bx as usize, by as usize, m, limit).saturating_add(cost);
                if s < best { best = s; v = [dx, dy]; }
            } }
            if best * 10 > zero * 7 { continue; } // no clear match: says nothing
            self.v[c] = v;
            // travel so far, taken from where the block was one frame ago (half the shift for BASE 2)
            let (fx, fy) = ((x as i32 + 5 - v[0] / BASE as i32) / 10, (y as i32 + 5 - v[1] / BASE as i32) / 10);
            let from = self.acc[(fy.clamp(0, 23) * 32 + fx.clamp(0, 31)) as usize];
            let step = [v[0] as f32 / BASE as f32, v[1] as f32 / BASE as f32];
            for i in 0..2 { next[c][i] = if from[i] * step[i] < 0.0 { step[i] } else { from[i] + step[i] }; }
        }
        self.acc = next;
        if many { self.hist.remove(0); self.hist.push(now); return all; }
        self.hist.remove(0);
        self.hist.push(now);
        std::array::from_fn(|c| self.v[c] != [0, 0] && self.acc[c][0].abs().max(self.acc[c][1].abs()) >= NET)
    }
}

// ---------- one method over one scene ----------
#[derive(Default)]
struct Row { ms: Vec<f64>, cpu: f64, seen: usize, hit: usize, noisy: usize, away: usize, valid: usize, steps: usize, sens: [(Option<usize>, usize, bool, bool); 3], cells: Vec<Cells> }
fn near(scene: &str, n: usize, c: usize) -> bool {
    place(scene, n).is_some_and(|(x, y, w, h)| {
        let (cx, cy) = ((c % 32 * 10) as f32, (c / 32 * 10) as f32);
        cx + 20.0 > x && cx - 10.0 < x + w && cy + 20.0 > y && cy - 10.0 < y + h
    })
}
/// Cells with at most one empty cell between them are one blob, as for the tracks of ADR 0017.
fn blobs(c: &Cells) -> Vec<Vec<usize>> {
    let (mut left, mut all) = (*c, vec![]);
    for first in 0..768 {
        if !left[first] { continue; }
        let (mut stack, mut blob) = (vec![first], vec![]);
        left[first] = false;
        while let Some(i) = stack.pop() {
            blob.push(i);
            for y in (i / 32).saturating_sub(2)..=(i / 32 + 2).min(23) { for x in (i % 32).saturating_sub(2)..=(i % 32 + 2).min(31) {
                let j = y * 32 + x;
                if left[j] { left[j] = false; stack.push(j); }
            } }
        }
        all.push(blob);
    }
    all
}
/// Of the 768 cell means: the mean, the deviation, and the spread from the 5th to the 95th percentile (ADR 0019 section 3).
fn plain(f: &[u8]) -> (f64, f64, f64) {
    let mut m: Vec<f64> = (0..768).map(|c| (0..100).map(|p| f64::from(f[(c / 32 * 10 + p / 10) * W + c % 32 * 10 + p % 10])).sum::<f64>() / 100.0).collect();
    let mean = m.iter().sum::<f64>() / 768.0;
    let deviation = (m.iter().map(|v| (v - mean).powi(2)).sum::<f64>() / 768.0).sqrt();
    m.sort_by(f64::total_cmp);
    (mean, deviation, m[729] - m[38])
}
/// A stand-in for the learned mask: the cells the average had active in a twentieth of the frames before the object, grown by one.
fn mask(cells: &[Cells], until: usize) -> Cells {
    let mut e = [false; 768];
    for i in 0..768 {
        if cells[WARM..until].iter().filter(|c| c[i]).count() * 20 < until - WARM { continue; }
        for y in (i / 32).saturating_sub(1)..=(i / 32 + 1).min(23) { for x in (i % 32).saturating_sub(1)..=(i % 32 + 1).min(31) { e[y * 32 + x] = true; } }
    }
    e
}
fn run(scene: &str, frames: &[u8], method: &mut dyn Method, dump: bool, name: &str) -> Row {
    let cpu = || std::fs::read_to_string("/proc/thread-self/schedstat").unwrap().split(' ').next().unwrap().parse::<f64>().unwrap() / 1e6;
    let begin = cpu();
    let (mut row, mut b) = (Row::default(), vec![0.0; N]);
    let (mut warm, mut settle, mut order) = (WARM, 0usize, Order::Start);
    let mut reports = Vec::new();
    for (n, f) in frames.chunks_exact(N).enumerate() {
        let t = Instant::now();
        smooth(f, &mut b);
        let c = method.step(&b, order);
        row.cells.push(c);
        row.ms.push(t.elapsed().as_secs_f64() * 1e3);
        let k = c.iter().filter(|c| **c).count();
        let step = k > 384;
        order = if step { Order::Reseed } else if warm > 1 || settle > 1 { Order::Settle } else { Order::Steady };
        let settling = settle > 0;
        settle = if step { 15 } else { settle.saturating_sub(1) };
        if warm > 0 { warm -= 1; if step { warm = warm.max(15); } reports.push((0, 0, None)); continue; }
        if dump { println!("{name} {n} {}", c.iter().map(|c| if *c { '1' } else { '0' }).collect::<String>()); }
        if step { row.steps += 1; reports.push((k, 0, Some(settling))); continue; }
        reports.push((k, 1, None));
        row.valid += 1;
        let at = c.iter().enumerate().filter(|(i, c)| **c && near(scene, n, *i)).count();
        if place(scene, n).is_some() { row.seen += 1; row.hit += usize::from(at > 0); }
        row.away += k - at;
        row.noisy += usize::from(k > at);
        let blob = blobs(&c).iter().map(Vec::len).max().unwrap_or(0);
        reports[n].1 = if k > MOST { 769 } else { blob + 1 };
    }
    row.cpu = (cpu() - begin) / row.ms.len() as f64;
    for (i, least) in [4usize, 2, 1].iter().enumerate() {
        let mut rules = Rules::new(5000);
        let mut end = 0;
        for (n, f) in frames.chunks_exact(N).enumerate() {
            let seen = match reports[n] {
                (_, 0, Some(settling)) => Seen::Step { settling },
                (_, 0, None) => Seen::Nothing,
                (_, blob, _) => Seen::Valid { moving: blob > *least, sight: match plain(f).2 { v if v < 5.0 => Sight::Blind, v if v < 6.0 => Sight::Edge, _ => Sight::Clear } },
            };
            row.sens[i].2 = rules.is_blind();
            let signal = rules.frame(n as i64 * 200, n as u64 * 200, seen);
            row.sens[i].3 |= rules.is_open() && rules.is_doubt();
            match signal {
                // a start in the engine's 5 s hold is the same event
                Some(Signal::Active(_)) if end == 0 || n > end + 25 => match place(scene, n) {
                    Some(_) if row.sens[i].0.is_none() => row.sens[i].0 = Some(n - object(scene).unwrap().4),
                    Some(_) => {}
                    None if object(scene).is_some_and(|o| n >= o.4 && n < o.4 + 5) => row.sens[i].0 = Some(n - object(scene).unwrap().4),
                    None => row.sens[i].1 += 1,
                },
                Some(Signal::Inactive(_) | Signal::Lost(_)) => end = n,
                _ => {}
            }
        }
    }
    row
}
fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let scene = args.get(1).map_or("", String::as_str);
    match args.first().map(String::as_str) {
        Some("scenes") => println!("{}", SCENES.join("\n")),
        Some("gen") => {
            let base: Vec<f32> = (0..N).map(|k| {
                let (x, y) = ((k % W) as f32, (k / W) as f32);
                110.0 + 22.0 * texture(x, y, 40.0, 1) + 14.0 * texture(x, y, 7.0, 2) - if k / W % 30 < 2 { 20.0 } else { 0.0 }
            }).collect();
            let (mut dice, mut out) = (Dice(0x1234_5678_9ABC), vec![0u8; N]);
            let mut to = std::io::stdout().lock();
            for n in 0..length(scene) { draw(scene, n, &base, &mut dice, &mut out); to.write_all(&out).unwrap(); }
        }
        Some("run") => {
            let mut all = Vec::new();
            std::io::stdin().read_to_end(&mut all).unwrap();
            let dump = args.get(2).is_some();
            if !dump {
                let f: Vec<&[u8]> = all.chunks_exact(N).collect();
                let (mut same, mut most) = (0, 0);
                for w in f.windows(2) { same = if w[0] == w[1] { same + 1 } else { 0 }; most = most.max(same); }
                let (mean, deviation, spread) = plain(f[f.len() - 1]);
                println!("{scene:14} last picture: mean {mean:.1} deviation of cells {deviation:.1} spread {spread:.1}; longest run of equal pictures {most}");
            }
            let z = || vec![0.0 as F; N];
            let average = || Average { last: z(), g: z(), d: z(), s: z() };
            let flow = |full| Flow { hist: vec![], d: z(), s: z(), acc: [[0.0; 2]; 768], full, v: [[0; 2]; 768] };
            let mut kept: Vec<(&str, Vec<Cells>)> = vec![];
            for (name, make) in [
                ("difference", &(|| Box::new(Diff { p1: z(), p2: z(), d1: z(), d2: z(), s: z() }) as Box<dyn Method>) as &dyn Fn() -> Box<dyn Method>),
                ("average", &|| Box::new(average())),
                ("mixture", &|| Box::new(Mixture { p: vec![[[0.0; 3]; 3]; N], last: z(), d: z(), s: z(), fg: vec![false; N], n: 0 })),
                ("census", &|| Box::new(Census { a: average(), old: z(), ch: vec![false; N] })),
                ("flow", &|| Box::new(flow(false))),
                ("flow-worst", &|| Box::new(flow(true))),
            ] {
                if name == "flow-worst" && scene != "walk" { continue; }
                let mut r = run(scene, &all, &mut *make(), dump, name);
                if dump { continue; }
                r.ms.sort_by(f64::total_cmp);
                let show = |(good, wrong, ..): (Option<usize>, usize, bool, bool)| format!("{}/{wrong}", good.map_or("-".into(), |g| format!("{:.1}s", g as f64 / 5.0)));
                println!("{scene:14} {name:11} cpu ms {:5.2} median {:5.2} | object seen {:3}/{:3} | other cells {:6} in {:3} of {:3} frames | light steps {:3} | start/false: low {} medium {} high {}{}{}",
                    r.cpu, r.ms[r.ms.len() / 2], r.hit, r.seen, r.away, r.noisy, r.valid, r.steps, show(r.sens[0]), show(r.sens[1]), show(r.sens[2]), if r.sens[1].2 { " | blind" } else { "" }, if r.sens[1].3 { " | steps" } else { "" });
                kept.push((name, r.cells));
            }
            // section 4: what the judge (the average) and the raising method see outside the mask while something usual moves
            if ["sway", "plant", "clock", "tree-half"].iter().any(|s| scene.ends_with(s)) && !dump {
                let first = object(scene).map_or(length(scene), |o| o.4);
                let e = mask(&kept.iter().find(|k| k.0 == "average").unwrap().1, first);
                for (name, cells) in &kept {
                    let outside = |c: &Cells, least: usize| blobs(c).iter().any(|b| b.len() >= 2 && b.iter().filter(|i| !e[**i]).count() >= least);
                    let count = |from: usize, to: usize, least| cells[from..to].iter().filter(|c| outside(c, least)).count();
                    println!("{scene:14} {name:11} mask {} cells | frames with a moving blob outside it: before the object {} (2 cells: {}) of {}, with it {} (2 cells: {})",
                        e.iter().filter(|c| **c).count(), count(WARM, first, 1), count(WARM, first, 2), first - WARM, count(first, length(scene), 1), count(first, length(scene), 2));
                }
            }
        }
        _ => eprintln!("motion scenes | gen SCENE | run SCENE [cells]"),
    }
}
