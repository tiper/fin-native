//! BlurHash into the four ambient corner colours the UI paints behind a page.
//!
//! PMS sends `UltraBlurColors`, four sRGB corners of a blurred backdrop, and the ambient wash keys
//! on them through `plx_plex::plex::UltraBlurColors::corners`. Jellyfin sends no such thing, but
//! every image tag comes with a BlurHash (`ImageBlurHashes`), a few cosine-transform terms of the
//! same picture. Evaluating that at four points near the corners gives the colours a blur would,
//! with no image fetch.
//!
//! The string is read as the BlurHash format specifies (github.com/woltapp/blurhash, MIT): base-83
//! digits, the first packing the component grid, the second the quantised maximum of the AC terms,
//! the next four the DC term (packed sRGB) and every further pair one AC term (three base-19
//! values, signed-square quantised). The picture is the sum of the terms times cosine basis
//! functions, in linear light.

use std::f32::consts::PI;

const ALPHABET: &[u8; 83] =
    b"0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz#$%*+,-.:;=?@[]^_{|}~";

/// How far in from each edge a corner is read: a blur averages a window, so its corner colour is
/// the picture's value a little inside, not at the very edge.
const INSET: f32 = 0.15;

/// One sRGB channel (0..1) as linear light.
fn to_linear(srgb: f32) -> f32 {
    if srgb <= 0.04045 {
        srgb / 12.92
    } else {
        ((srgb + 0.055) / 1.055).powf(2.4)
    }
}

/// Linear light back to an sRGB channel, clamped to 0..1 first.
fn to_srgb(linear: f32) -> f32 {
    let l = linear.clamp(0.0, 1.0);
    if l <= 0.003_130_8 {
        l * 12.92
    } else {
        1.055 * l.powf(1.0 / 2.4) - 0.055
    }
}

/// The base-83 number `digits` spell, or `None` for a character outside the alphabet.
fn base83(digits: &[u8]) -> Option<u32> {
    digits.iter().try_fold(0u32, |acc, d| {
        let v = ALPHABET.iter().position(|a| a == d)? as u32;
        acc.checked_mul(83)?.checked_add(v)
    })
}

/// The grid's width and its terms in linear light, row by row; `None` for a malformed hash.
fn decode(hash: &[u8]) -> Option<(usize, Vec<[f32; 3]>)> {
    let size = base83(hash.get(..1)?)? as usize;
    let (nx, ny) = (size % 9 + 1, size / 9 + 1);
    if hash.len() != 4 + 2 * nx * ny {
        return None;
    }
    let max_ac = (base83(&hash[1..2])? + 1) as f32 / 166.0;
    let ac = |q: u32| {
        let n = q as f32 / 9.0 - 1.0;
        n.signum() * n * n * max_ac
    };

    let dc = base83(&hash[2..6]).filter(|&v| v <= 0xFF_FFFF)?;
    let srgb = |shift: u32| to_linear(((dc >> shift) & 0xFF) as f32 / 255.0);
    let mut terms = vec![[srgb(16), srgb(8), srgb(0)]];
    for pair in hash[6..].chunks_exact(2) {
        let v = base83(pair).filter(|&v| v < 19 * 19 * 19)?;
        terms.push([ac(v / (19 * 19)), ac(v / 19 % 19), ac(v % 19)]);
    }
    Some((nx, terms))
}

/// The picture's sRGB colour at `(x, y)`, each in 0..1 across the image.
fn eval(nx: usize, terms: &[[f32; 3]], x: f32, y: f32) -> [f32; 3] {
    let mut sum = [0.0f32; 3];
    for (k, term) in terms.iter().enumerate() {
        let basis = (PI * x * (k % nx) as f32).cos() * (PI * y * (k / nx) as f32).cos();
        for (s, t) in sum.iter_mut().zip(term) {
            *s += t * basis;
        }
    }
    sum.map(to_srgb)
}

/// Four corners in `UltraBlurColors::corners` RING order — top-left, top-right, bottom-right,
/// bottom-left — as sRGB 0..1, or `None` for a malformed hash.
pub fn corners(hash: &str) -> Option<[[f32; 3]; 4]> {
    let (nx, terms) = decode(hash.as_bytes())?;
    let (lo, hi) = (INSET, 1.0 - INSET);
    Some([(lo, lo), (hi, lo), (hi, hi), (lo, hi)].map(|(x, y)| eval(nx, &terms, x, y)))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `v` as `n` base-83 digits.
    fn digits(v: u32, n: u32) -> impl Iterator<Item = char> {
        (0..n)
            .rev()
            .map(move |k| ALPHABET[(v / 83u32.pow(k) % 83) as usize] as char)
    }

    #[test]
    fn a_real_hash_gives_distinct_in_gamut_corners() {
        // the format's own sample hash
        let c = corners("LEHV6nWB2yk8pyo0adR*.7kCMdnj").expect("valid");
        assert!(c.iter().flatten().all(|x| (0.0..=1.0).contains(x)), "{c:?}");
        assert_ne!(c[0], c[2], "a picture with structure has different corners");
    }

    #[test]
    fn a_flat_hash_is_its_dc_colour_in_every_corner() {
        // a 1x1 grid: no AC term, the DC term packed sRGB 0xFF8000
        let hash: String = digits(0, 2).chain(digits(0xFF_8000, 4)).collect();
        let want = [1.0, 128.0 / 255.0, 0.0];
        for corner in corners(&hash).expect("valid") {
            assert!(
                corner.iter().zip(want).all(|(c, w)| (c - w).abs() < 1e-3),
                "{corner:?}"
            );
        }
    }

    #[test]
    fn malformed_hashes_are_none_never_a_panic() {
        let dc_past_24_bits: String = digits(0, 2).chain(digits(0x100_0000, 4)).collect();
        // a 1x2 grid whose one AC pair is past three base-19 values
        let ac_past_19_cubed: String = digits(9, 1)
            .chain(digits(0, 5))
            .chain(digits(19 * 19 * 19, 2))
            .collect();
        for h in [
            "",
            "abc",
            "LEHV6nWB2yk8pyo0adR*.7kCMdn", // one digit short of its grid
            "LEHV6nWB2yk8pyo0adR*.7kCMdn\"", // a character outside the alphabet
            "\u{e9}\u{e9}\u{e9}",          // multi-byte text
            &dc_past_24_bits,
            &ac_past_19_cubed,
        ] {
            assert!(corners(h).is_none(), "{h}");
        }
    }
}
