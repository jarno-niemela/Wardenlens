// ADR 0017 section 3 as a prototype. stdin: yuv420p 320x240 frames (115,200 bytes) at 5 fps. stdout: one line per frame:
// frame number, state (warm|ok|step), active cells, chroma mean, then the active cells as x,y (at most 12).
// Build: rustc -O grid.rs    `--raw` writes 768 bytes per frame (changed pixels of 100) instead.
use std::io::{BufWriter, Read, Write};
const W: usize = 320;
const H: usize = 240;
const LUMA: usize = W * H;

fn main() {
    let raw = std::env::args().any(|a| a == "--raw");
    let (mut inp, mut out) = (std::io::stdin().lock(), BufWriter::new(std::io::stdout().lock()));
    let mut buf = vec![0u8; LUMA * 3 / 2];
    let (mut blur, mut bg, mut diff, mut sort) = (vec![0f32; LUMA], Vec::new(), vec![0f32; LUMA], vec![0f32; LUMA]);
    let (mut warm, mut n) = (25u32, 0u64);
    while inp.read_exact(&mut buf).is_ok() {
        for y in 0..H {
            for x in 0..W {
                let (mut s, mut c) = (0u32, 0u32);
                for yy in y.saturating_sub(1)..=(y + 1).min(H - 1) {
                    for xx in x.saturating_sub(1)..=(x + 1).min(W - 1) {
                        s += u32::from(buf[yy * W + xx]);
                        c += 1;
                    }
                }
                blur[y * W + x] = s as f32 / c as f32;
            }
        }
        if bg.is_empty() {
            bg.clone_from(&blur);
        }
        for k in 0..LUMA {
            diff[k] = blur[k] - bg[k];
        }
        sort.copy_from_slice(&diff);
        let med = *sort.select_nth_unstable_by(LUMA / 2, f32::total_cmp).1;
        let mut cells = [0u8; 768];
        let rate = if warm > 0 { 0.2 } else { 0.03 };
        for k in 0..LUMA {
            if (diff[k] - med).abs() > 10.0 {
                cells[k / W / 10 * 32 + k % W / 10] += 1;
            }
            bg[k] += rate * diff[k];
        }
        let active: Vec<usize> = (0..768).filter(|&i| cells[i] >= 20).collect();
        let step = active.len() > 384;
        let state = if step { "step" } else if warm > 0 { "warm" } else { "ok" };
        if step {
            bg.clone_from(&blur); // a light step seeds the background again (ADR 0017 section 3)
            warm = 15;
        } else {
            warm = warm.saturating_sub(1);
        }
        if raw {
            out.write_all(&cells).unwrap();
        } else {
            let chroma: u32 = buf[LUMA..].iter().map(|&v| u32::from(v.abs_diff(128))).sum();
            let at: Vec<String> = active.iter().take(12).map(|i| format!("{},{}", i % 32, i / 32)).collect();
            writeln!(out, "{n} {state} {} {:.2} {}", active.len(), chroma as f32 / 38400.0, at.join(" ")).unwrap();
        }
        n += 1;
    }
}
