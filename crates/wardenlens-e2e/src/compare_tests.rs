//! Table tests of the comparison (ADR 0011 section 6): delta 2 passes, delta 3 fails, one bad pixel fails, a
//! size difference fails, a blank image against a real one fails; every channel and both directions.

use super::*;

fn solid(w: u32, h: u32, px: [u8; 4]) -> Image {
    let rgba = px.repeat(usize::try_from(w * h).unwrap());
    Image::new(w, h, rgba).unwrap()
}

fn with_pixel(img: &Image, x: u32, y: u32, px: [u8; 4]) -> Image {
    let mut rgba = img.rgba().to_vec();
    let i = usize::try_from((y * img.width() + x) * 4).unwrap();
    rgba[i..i + 4].copy_from_slice(&px);
    Image::new(img.width(), img.height(), rgba).unwrap()
}

#[test]
fn the_constants_are_the_adr_values() {
    assert_eq!(CHANNEL_TOLERANCE, 2);
    assert_eq!(MAX_BAD_PIXELS, 0);
}

#[test]
fn identical_pictures_match() {
    let a = solid(4, 3, [10, 20, 30, 255]);
    assert_eq!(compare(&a, &a.clone()), Verdict::Match);
}

/// Every channel, both directions, every delta around the tolerance, at the ends of the range too.
#[test]
fn a_delta_up_to_the_tolerance_matches_and_one_more_does_not_on_every_channel() {
    for base in [0_u8, 1, 100, 253, 254, 255] {
        for channel in 0..4 {
            for delta in 0_u8..=5 {
                for up in [true, false] {
                    let mut px = [base; 4];
                    let moved = if up {
                        base.saturating_add(delta)
                    } else {
                        base.saturating_sub(delta)
                    };
                    px[channel] = moved;
                    let real_delta = base.abs_diff(moved);
                    let a = solid(3, 3, [base; 4]);
                    let b = with_pixel(&a, 1, 1, px);
                    let verdict = compare(&a, &b);
                    if real_delta <= 2 {
                        assert_eq!(
                            verdict,
                            Verdict::Match,
                            "base {base} ch {channel} d {real_delta}"
                        );
                    } else {
                        assert_eq!(
                            verdict,
                            Verdict::Mismatch(Mismatch {
                                count: 1,
                                bounds: (1, 1, 1, 1)
                            }),
                            "base {base} ch {channel} d {real_delta}"
                        );
                    }
                }
            }
        }
    }
}

#[test]
fn full_swing_does_not_overflow() {
    let a = solid(2, 2, [0, 0, 0, 0]);
    let b = solid(2, 2, [255, 255, 255, 255]);
    assert_eq!(
        compare(&a, &b),
        Verdict::Mismatch(Mismatch {
            count: 4,
            bounds: (0, 0, 1, 1)
        })
    );
    assert_eq!(
        compare(&b, &a),
        Verdict::Mismatch(Mismatch {
            count: 4,
            bounds: (0, 0, 1, 1)
        })
    );
}

#[test]
fn the_count_and_the_bounding_box_name_every_bad_pixel() {
    let a = solid(10, 8, [50, 50, 50, 255]);
    let b = with_pixel(&a, 2, 6, [90, 50, 50, 255]);
    let b = with_pixel(&b, 7, 1, [50, 50, 50, 0]);
    let b = with_pixel(&b, 4, 4, [51, 52, 50, 255]); // inside the tolerance: not counted
    assert_eq!(
        compare(&a, &b),
        Verdict::Mismatch(Mismatch {
            count: 2,
            bounds: (2, 1, 7, 6)
        })
    );
}

#[test]
fn a_size_difference_fails_in_either_dimension() {
    let a = solid(4, 4, [1, 2, 3, 255]);
    for (w, h) in [(5, 4), (4, 5), (3, 4), (4, 3), (8, 2)] {
        let b = solid(w, h, [1, 2, 3, 255]);
        assert_eq!(
            compare(&a, &b),
            Verdict::SizeDiffers {
                baseline: (4, 4),
                actual: (w, h)
            },
            "{w}x{h}"
        );
    }
}

#[test]
fn a_blank_picture_against_a_real_one_fails() {
    let real = with_pixel(&solid(6, 6, [255, 255, 255, 255]), 3, 3, [0, 0, 0, 255]);
    let blank = solid(6, 6, [0, 0, 0, 0]);
    assert!(matches!(compare(&real, &blank), Verdict::Mismatch(_)));
    assert!(matches!(compare(&blank, &real), Verdict::Mismatch(_)));
}

#[test]
fn the_diff_image_paints_the_bad_pixels_red_over_a_dimmed_actual() {
    let a = solid(3, 2, [200, 100, 40, 255]);
    let b = with_pixel(&a, 2, 1, [0, 0, 255, 255]);
    let diff = diff_image(&a, &b).unwrap();
    assert_eq!(diff.pixel(2, 1), Some([255, 0, 0, 255]));
    assert_eq!(diff.pixel(0, 0), Some([50, 25, 10, 255]));
    assert_eq!(diff.pixel(1, 1), Some([50, 25, 10, 255]));
}

#[test]
fn there_is_no_diff_image_for_a_size_difference() {
    assert!(diff_image(&solid(2, 2, [0; 4]), &solid(3, 2, [0; 4])).is_none());
}
