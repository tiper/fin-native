//! Rust replacement for src/img.c — image decode + GL upload, same C ABI (img.h).
//! Runs on the poster worker threads (decode) + the GL/main thread (upload).
//!
//! **What the panic guard actually covers.** The `catch_unwind` below turns a decoder *panic* — a
//! bounds or arithmetic failure inside the pure-Rust JPEG/PNG decoders on a truncated or malformed
//! file — into a NULL return, so a bad poster is a missing tile instead of a dead app, and so no
//! unwind reaches the C caller. It does **not** make decoding "never crash the app", which is what
//! this doc used to claim flatly: Rust's allocation-failure path is `handle_alloc_error`, which
//! **aborts** the process. An abort unwinds nothing, so it sails straight past every `catch_unwind`
//! in the tree — and an unbounded decode on a device whose manifest declares `requiredMemory: 160`
//! is exactly how you reach one. Bounding the allocation is therefore a separate, explicit job that
//! the guard cannot do for us; see [`decode_limits`].
use std::os::raw::{c_int, c_uchar, c_uint, c_void};
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::ptr;

extern "C" {
    fn malloc(size: usize) -> *mut c_void;
    fn free(ptr: *mut c_void);
}

use plx_base::eventlog::log;

/// The decode budget, sized for THIS device. `image`'s defaults are not one: `max_image_width` and
/// `max_image_height` default to `None` — no dimension cap at all — and `max_alloc` to **512 MiB**,
/// which a 32-bit ARM TV declaring `requiredMemory: 160` in `pkg/appinfo.json` cannot honour and
/// would abort trying to (see the module doc on why the `catch_unwind` cannot save us there).
///
/// Every image the app fetches is a `/photo/:/transcode?width=W&height=H&minSize=1` request whose
/// W×H **we** choose, so the legitimate ceiling is knowable rather than guessed:
///
/// | call site | box requested |
/// |---|---|
/// | `ui/detail.rs` hero art | 1920×1080 |
/// | `screens/home` hero backdrop | 1280×720 |
/// | `app/adapters/poster.rs` clearLogo (PNG) | 600×240 (`app::adapters::poster::LOGO_REQ_W`/`LOGO_REQ_H`) |
/// | `appkit/player_hud/sections.rs` Info episode still | 480×270 |
/// | `ui/widgets.rs` catalog poster | 250×375 |
///
/// — plus the plex.tv sign-in QR PNG, a few hundred pixels square. 1920×1080 is thus the largest
/// thing we ever ASK for, but the cap cannot be set there: `minSize=1` means *cover*, not *fit*, so
/// the server scales until the box is filled and an extreme source aspect comes back longer on its
/// long edge (a 2.4:1 backdrop into a 16:9 box → ~2592×1080; a 2:3 poster into it → 1920×2880).
/// **4096 on each axis** is over twice the requested box, so no legitimate cover-scaled result can
/// trip it, while the classic decompression bomb (a PNG header declaring 64000×64000) is rejected
/// from its HEADER — before a single pixel buffer is allocated, which is the whole point of a
/// strict dimension limit over a byte budget alone.
///
/// **32 MiB** is the byte budget and the tighter of the two gates (4096² would need ~50 MiB even at
/// 3 bytes/px, so a bomb that squeaks under the dimension caps still dies here). It sits against a
/// largest-legitimate decode of ~21 MiB (1920×2880 RGBA, the cover-scaled poster case) and ~6 MiB
/// for the common 1920×1080 RGB JPEG. Note it bounds the DECODER's allocations only — the
/// `to_rgba8()` conversion and the `malloc`'d copy handed back to the caller are ours and sit
/// outside it, which is a second reason to keep this well under the device's headroom, not at it.
fn decode_limits() -> image::Limits {
    // Field assignment rather than a struct literal: `Limits` is `#[non_exhaustive]`.
    let mut l = image::Limits::default();
    l.max_image_width = Some(4096);
    l.max_image_height = Some(4096);
    l.max_alloc = Some(32 * 1024 * 1024);
    // The simulator's supersampled renders request up to 4x these boxes, on a host with the memory.
    #[cfg(feature = "sim")]
    if plx_base::surface::render_scale() > 1 {
        l.max_image_width = Some(16384);
        l.max_image_height = Some(16384);
        l.max_alloc = Some(512 * 1024 * 1024);
    }
    l
}

/// Decode compressed bytes into an OWNED RGBA buffer under the same limits, panic guard and
/// failure lines as [`img_decode_rgba`] — used by both poster decode workers and baked artwork
/// builders (the collection fan baker), returning owned RGBA without `malloc`.
pub fn img_decode_owned(data: &[u8]) -> Option<(u32, u32, Vec<u8>)> {
    if data.is_empty() {
        return None;
    }
    let len = data.len();
    // decode inside catch_unwind so a decoder panic can't unwind into C. `ImageReader` rather than
    // the `load_from_memory` one-liner purely so the limits above can be attached — that helper
    // hard-codes `Limits::default()` internally, with no way to pass any.
    //
    // The failure now carries its REASON, which it did not have to before: with limits in force,
    // "no image came back" covers both a corrupt file and one this device refuses to decode, and
    // those want opposite responses (ignore it vs. re-open the numbers in `decode_limits`). Same
    // `img: decode-none` prefix, so anything grepping the event log for it still matches.
    let decoded = catch_unwind(AssertUnwindSafe(|| -> Result<(u32, u32, Vec<u8>), String> {
        let mut rdr = image::ImageReader::new(std::io::Cursor::new(data))
            .with_guessed_format()
            .map_err(|e| format!("unreadable: {e}"))?;
        rdr.limits(decode_limits());
        let img = rdr.decode().map_err(|e| e.to_string())?;
        let r = img.to_rgba8();
        Ok((r.width(), r.height(), r.into_raw()))
    }));
    match decoded {
        Ok(Ok(t)) => Some(t),
        Ok(Err(why)) => {
            log(&format!("img: decode-none len={len} magic={} — {why}", magic(data)));
            None
        }
        Err(_) => {
            log(&format!("img: PANIC len={len} magic={}", magic(data)));
            None
        }
    }
}

/// [`img_decode_owned`] keeping three bytes a pixel (RGB) rather than four: for a large picture a
/// caller holds while it cuts pieces out of it (a sheet of scrubbing thumbnails), where the alpha
/// a JPEG never has would add a third to the buffer. A JPEG decodes straight to RGB, so this is
/// also one allocation fewer than converting.
pub fn img_decode_rgb_owned(data: &[u8]) -> Option<(u32, u32, Vec<u8>)> {
    if data.is_empty() {
        return None;
    }
    let len = data.len();
    let decoded = catch_unwind(AssertUnwindSafe(|| -> Result<(u32, u32, Vec<u8>), String> {
        let mut rdr = image::ImageReader::new(std::io::Cursor::new(data))
            .with_guessed_format()
            .map_err(|e| format!("unreadable: {e}"))?;
        rdr.limits(decode_limits());
        let r = rdr.decode().map_err(|e| e.to_string())?.into_rgb8();
        Ok((r.width(), r.height(), r.into_raw()))
    }));
    match decoded {
        Ok(Ok(t)) => Some(t),
        Ok(Err(why)) => {
            log(&format!("img: decode-none len={len} magic={} — {why}", magic(data)));
            None
        }
        Err(_) => {
            log(&format!("img: PANIC len={len} magic={}", magic(data)));
            None
        }
    }
}

/// The first six bytes as hex, for a failure line only — never built on the success path.
fn magic(data: &[u8]) -> String {
    data.iter().take(6).map(|b| format!("{b:02x}")).collect()
}

/// Copy owned RGBA into a `malloc`'d buffer that callers using [`img_decode_rgba`] (such as
/// login or refresh) release via [`img_free`].
/// Null on an empty input or a refused allocation; `detail` names the picture on the failure line
/// and is only called there.
///
/// The exit that is not the decoder's: the picture decoded, and it is the copy out into the
/// `malloc`'d buffer the caller owns that came back null. The SIZE is the field worth having.
/// `decode_limits` names this very allocation as one of the two that sit OUTSIDE the budget it
/// sets, and puts the largest legitimate decode at ~21 MiB (1920×2880 RGBA) — on a set whose
/// `pkg/appinfo.json` declares `requiredMemory: 160`. So the byte count answers the first question
/// a reader has: one outsized request, or a heap already full. Same `img:` prefix as the decoder's
/// two failures, so one `img:` grep finds this line and those.
pub fn img_malloc_copy(rgba: &[u8], detail: impl FnOnce() -> String) -> *mut c_uchar {
    if rgba.is_empty() {
        return ptr::null_mut();
    }
    let n = rgba.len();
    let px = unsafe { malloc(n) } as *mut c_uchar;
    if px.is_null() {
        // MARKER FIRST, and it takes no allocation: `log` borrows a `&str`, so a literal reaches
        // the file with nothing asked of the heap. The detailed line below goes through `format!`,
        // which allocates — from the same heap that just refused `n` bytes. For the common failure
        // (one outsized request against a heap with room for small ones) that is fine and the
        // second line lands. For the failure a reader most wants explained — a heap actually
        // exhausted — Rust's allocation-error handler ABORTS, so the detailed line would take the
        // process down in place of the diagnosis it was added to give. Ordered this way, the marker
        // survives either outcome, and a marker with no detail after it IS the second diagnosis.
        log("img: malloc-none");
        log(&format!("img: malloc-none {n} bytes for {}", detail()));
        return ptr::null_mut();
    }
    // SAFETY: `px` was just allocated with exactly `n` bytes and cannot overlap `rgba`.
    unsafe { ptr::copy_nonoverlapping(rgba.as_ptr(), px, n) };
    px
}

/// Encode OPAQUE RGBA as an RGB PNG, the format baked artwork is persisted in: the alpha channel
/// is dropped (a quarter of the pixels to deflate, none of them information) and
/// [`img_decode_owned`] restores it as 255. `None` if the encoder refuses.
pub fn img_encode_png(w: u32, h: u32, rgba: &[u8]) -> Option<Vec<u8>> {
    let rgb: Vec<u8> = rgba.chunks_exact(4).flat_map(|p| [p[0], p[1], p[2]]).collect();
    let mut out = Vec::new();
    let enc = image::codecs::png::PngEncoder::new(&mut out);
    image::ImageEncoder::write_image(enc, &rgb, w, h, image::ExtendedColorType::Rgb8).ok()?;
    Some(out)
}

pub fn img_decode_rgba(
    buf: *const c_uchar,
    len: c_int,
    w: *mut c_int,
    h: *mut c_int,
) -> *mut c_uchar {
    if buf.is_null() || len <= 0 {
        return ptr::null_mut();
    }
    let data = unsafe { std::slice::from_raw_parts(buf, len as usize) };
    let Some((iw, ih, raw)) = img_decode_owned(data) else {
        return ptr::null_mut();
    };
    let px = img_malloc_copy(&raw, || format!("{iw}x{ih} len={len} magic={}", magic(data)));
    if px.is_null() {
        return ptr::null_mut();
    }
    unsafe {
        if !w.is_null() {
            *w = iw as c_int;
        }
        if !h.is_null() {
            *h = ih as c_int;
        }
    }
    px
}

pub fn img_free(px: *mut c_uchar) {
    if !px.is_null() {
        unsafe { free(px as *mut c_void) }
    }
}

/// Upload decoded RGBA pixels into a fresh GL texture (gfx owns the GL bindings). Main thread.
pub fn img_upload_rgba(px: *const c_uchar, w: c_int, h: c_int) -> c_uint {
    if px.is_null() || w <= 0 || h <= 0 {
        return 0;
    }
    crate::gfx::upload_rgba(0, w, h, px)
}

#[cfg(test)]
mod finnative_tests;

#[cfg(test)]
mod tests {
    use super::*;

    /// Minimal MSB-first JPEG entropy bitstream writer with `0xFF -> 0xFF 0x00` byte stuffing.
    struct JpegBits {
        bytes: Vec<u8>,
        acc: u32,
        nbits: u8,
    }

    impl JpegBits {
        fn new() -> Self {
            Self { bytes: Vec::new(), acc: 0, nbits: 0 }
        }

        fn push(&mut self, bits: u32, count: u8) {
            self.acc = (self.acc << count) | (bits & ((1u32 << count) - 1));
            self.nbits += count;
            while self.nbits >= 8 {
                self.nbits -= 8;
                let b = ((self.acc >> self.nbits) & 0xFF) as u8;
                self.bytes.push(b);
                if b == 0xFF {
                    self.bytes.push(0x00);
                }
            }
        }

        fn finish(mut self) -> Vec<u8> {
            if self.nbits > 0 {
                let pad = 8 - self.nbits;
                self.push((1u32 << pad) - 1, pad);
            }
            self.bytes
        }
    }

    /// Encode one non-interleaved baseline scan of `blocks` flat 8x8 blocks with constant DC
    /// value `dc` (all AC coefficients zero). Uses DC table {0: `0`, 9: `10`, 10: `110`} and
    /// AC table {EOB(0x00): `0`}.
    fn encode_flat_scan(blocks: usize, dc: i16) -> Vec<u8> {
        let mut bw = JpegBits::new();
        for i in 0..blocks {
            let diff = if i == 0 { dc } else { 0 };
            if diff == 0 {
                bw.push(0b0, 1);
            } else {
                let cat = (16 - diff.unsigned_abs().leading_zeros()) as u8;
                match cat {
                    9 => bw.push(0b10, 2),
                    10 => bw.push(0b110, 3),
                    _ => panic!("unexpected DC category {cat} for diff {diff}"),
                }
                let mag = if diff > 0 {
                    diff as u32
                } else {
                    (diff as i32 + (1 << cat) - 1) as u32
                };
                bw.push(mag, cat);
            }
            // AC EOB (0x00)
            bw.push(0b0, 1);
        }
        bw.finish()
    }

    /// Build a valid 32x32 multi-scan (non-interleaved: 3 separate SOS markers, one per Y/Cb/Cr
    /// plane) baseline (`SOF0`) 4:2:0 JPEG filled with a solid red (`Y=76, Cb=85, Cr=255`).
    fn build_multiscan_baseline_420_red_jpeg() -> Vec<u8> {
        let mut out = Vec::new();
        // SOI
        out.extend_from_slice(&[0xFF, 0xD8]);
        // DQT: table 0, 8-bit precision, all 1s
        out.extend_from_slice(&[0xFF, 0xDB, 0x00, 0x43, 0x00]);
        out.extend_from_slice(&[1u8; 64]);
        // SOF0: 8-bit, 32x32, 3 components: Y (2x2), Cb (1x1), Cr (1x1)
        out.extend_from_slice(&[
            0xFF, 0xC0, 0x00, 0x11, 0x08, 0x00, 0x20, 0x00, 0x20, 0x03, //
            0x01, 0x22, 0x00, // Y: H=2, V=2, Tq=0
            0x02, 0x11, 0x00, // Cb: H=1, V=1, Tq=0
            0x03, 0x11, 0x00, // Cr: H=1, V=1, Tq=0
        ]);
        // DHT DC table 0: lengths [1, 1, 1, 0..] -> symbols [0, 9, 10]
        out.extend_from_slice(&[
            0xFF, 0xC4, 0x00, 0x16, 0x00, //
            1, 1, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, //
            0, 9, 10,
        ]);
        // DHT AC table 0: lengths [1, 0..] -> symbol [0x00 (EOB)]
        out.extend_from_slice(&[
            0xFF, 0xC4, 0x00, 0x14, 0x10, //
            1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, //
            0x00,
        ]);

        // Solid red in ITU-R BT.601 YCbCr: Y=76, Cb=85, Cr=255 -> DC = (val - 128) * 8.
        // 32x32 with 4:2:0 has 4x4 = 16 Y blocks, 2x2 = 4 Cb blocks, 2x2 = 4 Cr blocks.
        let scans: [(u8, usize, i16); 3] = [
            (1, 16, (76 - 128) * 8),  // Y
            (2, 4, (85 - 128) * 8),   // Cb
            (3, 4, (255 - 128) * 8),  // Cr
        ];
        for (comp_id, blocks, dc) in scans {
            out.extend_from_slice(&[
                0xFF, 0xDA, 0x00, 0x08, 0x01, comp_id, 0x00, 0x00, 0x3F, 0x00,
            ]);
            out.extend_from_slice(&encode_flat_scan(blocks, dc));
        }

        // EOI
        out.extend_from_slice(&[0xFF, 0xD9]);
        out
    }

    #[test]
    fn multiscan_baseline_420_jpeg_decodes_true_color_without_green_striping() {
        let jpeg = build_multiscan_baseline_420_red_jpeg();
        let (w, h, rgba) = img_decode_owned(&jpeg).expect("multi-scan baseline 4:2:0 JPEG decodes");
        assert_eq!((w, h), (32, 32));
        assert_eq!(rgba.len(), 32 * 32 * 4);
        for (idx, px) in rgba.chunks_exact(4).enumerate() {
            let (x, y) = (idx % 32, idx / 32);
            assert!(
                px[0] >= 245 && px[1] <= 10 && px[2] <= 10 && px[3] == 255,
                "pixel ({x}, {y}) decoded as {:?}, expected solid red (~254, 0, 0, 255)",
                px
            );
        }
    }
}

