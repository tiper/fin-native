use super::*;

/// A 4×2 solid (200, 40, 40) picture encoded lossy (`VP8 `): the WebP some servers answer every
/// artwork request with, whatever format the client asks for.
const WEBP_LOSSY: &[u8] = b"\x52\x49\x46\x46\x3e\x00\x00\x00\x57\x45\x42\x50\x56\x50\x38\x20\x32\x00\x00\x00\xd0\x01\x00\x9d\x01\x2a\x04\x00\x02\x00\x00\xc0\x12\x25\xa0\x02\x74\xba\x01\xf8\x00\x03\xb0\x00\xfe\xf7\xc4\x5f\xff\x46\x1f\xc3\x0f\xe1\x87\xf8\xc1\xff\xf6\xa5\x9f\xb5\x2c\xfd\xa9\x67\xfd\xa6\x20\x00";
/// The same picture encoded lossless (`VP8L`).
const WEBP_LOSSLESS: &[u8] = b"\x52\x49\x46\x46\x1e\x00\x00\x00\x57\x45\x42\x50\x56\x50\x38\x4c\x11\x00\x00\x00\x2f\x03\x40\x00\x00\x07\x50\x94\x22\x17\xa5\xff\x81\x88\xe8\x7f\x00\x00";

fn near(pixel: &[u8], expected: [u8; 3]) -> bool {
    pixel.iter().zip(expected).all(|(&got, want)| got.abs_diff(want) <= 8)
}

#[test]
fn webp_artwork_decodes() {
    for (name, data) in [("lossy", WEBP_LOSSY), ("lossless", WEBP_LOSSLESS)] {
        let (w, h, rgba) = img_decode_owned(data).unwrap_or_else(|| panic!("{name} WebP did not decode"));
        assert_eq!((w, h), (4, 2), "{name}");
        assert!(rgba.chunks_exact(4).all(|p| near(&p[..3], [200, 40, 40]) && p[3] == 255), "{name}");

        let (w, h, rgb) = img_decode_rgb_owned(data).unwrap_or_else(|| panic!("{name} WebP did not decode to RGB"));
        assert_eq!((w, h, rgb.len()), (4, 2, 4 * 2 * 3), "{name}");
        assert!(rgb.chunks_exact(3).all(|p| near(p, [200, 40, 40])), "{name}");
    }
}
