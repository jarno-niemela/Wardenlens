//! Tests with recordings that are made here. No real footage.
#![expect(
    clippy::arithmetic_side_effects,
    reason = "test code over synthetic data; an overflow is a failing test"
)]

mod account;
mod adversary_825;
mod adversary_825_r2;
mod adversary_866;
mod adversary_866_r2;
mod event;
mod input;
mod labels;
mod mask_file;
mod measure;
mod reader;
mod replay;
mod run;
mod score;
mod taught;

use std::path::{Path, PathBuf};

use wardenlens_core::mp4box::{ByteSource, SourceError, fragment_table};
use wardenlens_mp4::{Fragment, Sample};

/// Three seconds of moving bars, one picture of 100 ms per fragment, the first one a keyframe.
const CLIP: &[u8] = include_bytes!("../../../../../wardenlens-decode/tests/fixtures/moving.mp4");
/// 2026-01-31T13:45:00Z.
const START: i64 = 1_769_867_100_000;

struct Bytes(&'static [u8]);

impl ByteSource for Bytes {
    fn byte_len(&self) -> u64 {
        self.0.len().try_into().unwrap()
    }

    fn read_exact_at(&mut self, offset: u64, buf: &mut [u8]) -> Result<(), SourceError> {
        let from = usize::try_from(offset).unwrap();
        buf.copy_from_slice(&self.0[from..from + buf.len()]);
        Ok(())
    }
}

/// The init segment of the clip and its pictures.
fn clip() -> (&'static [u8], Vec<&'static [u8]>) {
    let table = fragment_table(&mut Bytes(CLIP), None).unwrap();
    let at = |n: u64| usize::try_from(n).unwrap();
    let pictures = table.fragments.iter().map(|f| {
        let mdat = at(f.offset + f.moof_len);
        &CLIP[mdat + 8..mdat + at(f.mdat_len)]
    });
    (&CLIP[..at(table.init_len)], pictures.collect())
}

/// A file as the recorder writes it: one fragment per GOP, each `(start in ms, picture duration in ms, pictures)`.
fn recording(gops: &[(u64, u32, Vec<&[u8]>)]) -> Vec<u8> {
    let mut file = clip().0.to_vec();
    for (number, (start, duration, pictures)) in (1..).zip(gops) {
        let samples = (0..).zip(pictures).map(|(n, data)| Sample {
            data,
            duration: duration * 90,
            is_sync: n == 0,
        });
        Fragment::write(number, start * 90, &samples.collect::<Vec<_>>(), &mut file).unwrap();
    }
    file
}

/// `count` copies of the clip, 3 s each, one GOP each.
fn clips(count: u64) -> Vec<(u64, u32, Vec<&'static [u8]>)> {
    let pictures = clip().1;
    (0..count)
        .map(|n| (n * 3000, 100, pictures.clone()))
        .collect()
}

fn write(dir: &Path, name: &str, bytes: &[u8]) -> PathBuf {
    let path = dir.join(name);
    std::fs::write(&path, bytes).unwrap();
    path
}
