//! BlurHash into the four ambient corner colours the UI paints behind a page.
//!
//! PMS sends `UltraBlurColors`, four sRGB corners of a blurred backdrop, and the ambient wash (Home's
//! backdrop, the detail page's ground below the hero, the person page) keys on them through
//! `plx_plex::plex::UltraBlurColors::corners`. The player does not: its dims are neutral.
//! Jellyfin sends no such thing, but every image tag comes with a BlurHash (`ImageBlurHashes`), a
//! few DCT coefficients of the same picture. Evaluating that at four points near the corners gives
//! the colours a blur would, with no image fetch.
//!
//! Decoded per the published BlurHash format (github.com/woltapp/blurhash, MIT): the first digit
//! packs the component grid, the second the quantised maximum of the AC terms, the next four the
//! DC term (packed sRGB) and every further pair one AC term (three base-19 values, signed-square
//! quantised). The picture is the sum of the terms times cosine basis functions, in linear light.

use std::f32::consts::PI;

const ALPHABET: &[u8] = b"0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz#$%*+,-.:;=?@[]^_{|}~";

/// How far in from each edge a corner is read: a blur averages a window, so its corner colour is
/// the picture's value a little inside, not at the very edge.
const INSET: f32 = 0.15;

/// The base-83 number `digits` spell, or `None` for a character outside the alphabet.
fn base83(digits: &[u8]) -> Option<u32> {
    digits.iter().try_fold(0u32, |acc, d| {
        let v = ALPHABET.iter().position(|a| a == d)?;
        acc.checked_mul(83)?.checked_add(v as u32)
    })
}

fn to_linear(srgb: f32) -> f32 {
    if srgb <= 0.04045 { srgb / 12.92 } else { ((srgb + 0.055) / 1.055).powf(2.4) }
}

fn to_srgb(linear: f32) -> f32 {
    let l = linear.clamp(0.0, 1.0);
    if l <= 0.003_130_8 { l * 12.92 } else { 1.055 * l.powf(1.0 / 2.4) - 0.055 }
}

/// The DCT terms of `hash`, row by row, with the grid's width and height; `None` if malformed.
fn decode(hash: &str) -> Option<(usize, usize, Vec<[f32; 3]>)> {
    let b = hash.as_bytes();
    let size = base83(b.get(..1)?)? as usize;
    let (nx, ny) = (size % 9 + 1, size / 9 + 1);
    if b.len() != 4 + 2 * nx * ny {
        return None;
    }
    let max_ac = (base83(&b[1..2])? + 1) as f32 / 166.0;

    let dc = base83(&b[2..6])?;
    if dc > 0xFF_FFFF {
        return None;
    }
    let channel = |shift: u32| to_linear(((dc >> shift) & 0xFF) as f32 / 255.0);
    let mut terms = Vec::with_capacity(nx * ny);
    terms.push([channel(16), channel(8), channel(0)]);

    let level = |q: u32| {
        let n = q as f32 / 9.0 - 1.0;
        n.signum() * n * n * max_ac
    };
    for pair in b[6..].chunks_exact(2) {
        let v = base83(pair).filter(|v| *v < 19 * 19 * 19)?;
        terms.push([level(v / 361), level(v / 19 % 19), level(v % 19)]);
    }
    Some((nx, ny, terms))
}

/// The picture's sRGB colour at `(x, y)`, each in 0..1 across the image.
fn eval(nx: usize, ny: usize, terms: &[[f32; 3]], x: f32, y: f32) -> [f32; 3] {
    let mut sum = [0.0f32; 3];
    for j in 0..ny {
        for i in 0..nx {
            let basis = (PI * x * i as f32).cos() * (PI * y * j as f32).cos();
            for (s, t) in sum.iter_mut().zip(terms[j * nx + i]) {
                *s += t * basis;
            }
        }
    }
    sum.map(to_srgb)
}

/// Four corners in `UltraBlurColors::corners` RING order — top-left, top-right, bottom-right,
/// bottom-left — as sRGB 0..1, or `None` for a malformed hash.
pub fn corners(hash: &str) -> Option<[[f32; 3]; 4]> {
    let (nx, ny, terms) = decode(hash)?;
    let (lo, hi) = (INSET, 1.0 - INSET);
    Some([(lo, lo), (hi, lo), (hi, hi), (lo, hi)].map(|(x, y)| eval(nx, ny, &terms, x, y)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_real_hash_gives_four_distinct_in_gamut_corners() {
        // the format's own sample hash
        let c = corners("LEHV6nWB2yk8pyo0adR*.7kCMdnj").expect("valid");
        for corner in c {
            assert!(corner.iter().all(|x| (0.0..=1.0).contains(x)), "{corner:?}");
        }
        assert_ne!(c[0], c[2], "a picture with structure has different corners");
    }

    #[test]
    fn a_flat_hash_is_its_dc_colour_in_every_corner() {
        // 1x1 grid, no AC term, DC = packed sRGB 0xFF8000
        let dc = 0xFF_8000u32;
        let digit = |v: u32| ALPHABET[v as usize] as char;
        let hash: String = [0, 0, dc / 83u32.pow(3), dc / 83u32.pow(2) % 83, dc / 83 % 83, dc % 83]
            .map(digit)
            .iter()
            .collect();
        let c = corners(&hash).expect("valid");
        for corner in c {
            assert!((corner[0] - 1.0).abs() < 0.01 && (corner[1] - 0.5).abs() < 0.01 && corner[2] < 0.01, "{corner:?}");
        }
    }

    #[test]
    fn malformed_hashes_are_none_never_a_panic() {
        // too short, one digit short of its grid, a digit outside the alphabet, multi-byte text,
        // a DC term past 24 bits and an AC pair past its three base-19 values
        for h in ["", "abc", "900000~~", "LEHV6nWB2yk8pyo0adR*.7kCMdn", "LEHV6nWB2yk8pyo0adR*.7kCMdn\"", "\u{e9}\u{e9}\u{e9}", "00~~~~"] {
            assert!(corners(h).is_none(), "{h}");
        }
    }
}
