//! **A caption line in an arbitrary face**, for the subtitle style page's preview of the
//! viewer's subtitle font (Settings > Audio & Subtitles > Subtitle style).
//!
//! The application's own text renderer draws only its bundled UI faces (SDL2_ttf over Inter and the
//! script fallbacks), while a text subtitle is drawn by libass in whichever face the viewer picked
//! (Arimo, the television's LG Display). The subtitle style preview
//! must show the picked face, so it shapes and rasterizes its lines through the same bundled text
//! facade `rtl.rs` binds for Arabic and Hebrew (HarfBuzz and FreeType in `libass-plx`, which open any
//! face file at a pixel size), and uploads each line as a premultiplied WHITE texture the caller
//! tints: once in the outline ink at the outline's offsets, once in the caption ink.
//!
//! The facade draws ONE face with no fallback, so a line holding a letter the face does not map (the
//! Japanese sample under Arimo) is refused here by the face's own cmap
//! (`plx_base::fontcov`), and the caller draws Inter, where libass would have fallen back per letter.
//!
//! Main thread only (it uploads textures). Lines are cached by (file, size, text), faces by
//! (file, size) and each file's cmap by file, so a preview that redraws without changing costs no
//! shaping and no file access; the oldest line texture is deleted and the oldest face closed past
//! their bounds. What a change still costs on the frame: a size the kept faces do not hold opens the
//! face file again (the facade opens a face at one pixel size, `plx_ass_text_open`), once per Left or
//! Right press on Size; a face's first line reads its cmap once. Neither was timed on the set.

use std::cell::RefCell;
use std::os::raw::c_uint;
use std::path::{Path, PathBuf};

/// One rendered line: its texture (premultiplied white coverage), its box and where its baseline sits.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CaptionRun {
    pub tex: c_uint,
    pub w: i32,
    pub h: i32,
    /// Rows from the box's top down to the baseline.
    pub ascent: i32,
}

type Key = (PathBuf, i32, String);

/// How many rendered lines stay resident: a two-line sample, while the size changes, plus slack.
const CACHE_LINES: usize = 8;
/// How many opened (file, size) faces stay resident: the sizes a run of Up/Down presses passes through.
const KEPT_FACES: usize = 4;

thread_local! {
    static LINES: RefCell<Vec<(Key, CaptionRun)>> = const { RefCell::new(Vec::new()) };
    static FACES: RefCell<Vec<((PathBuf, i32), super::rtl::Face)>> = const { RefCell::new(Vec::new()) };
    /// Each face file's cmap, read once (`None`: the file is missing or not a font).
    static COVERAGE: RefCell<Vec<(PathBuf, Option<plx_base::fontcov::Coverage>)>> = const { RefCell::new(Vec::new()) };
    #[cfg(any(test, feature = "test-support"))]
    static ASKED: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

/// Test-support: how many lines [`caption_run`] was asked for on this thread, ever. A draw that must do no face work
/// (a recording walk) compares two readings.
#[cfg(any(test, feature = "test-support"))]
pub fn asked() -> u64 {
    ASKED.with(|n| n.get())
}

/// Does the face file `path` map every letter of `text`? Read once per file; a missing file maps nothing.
fn covers(path: &Path, text: &str) -> bool {
    COVERAGE.with(|all| {
        let mut all = all.borrow_mut();
        let at = match all.iter().position(|(p, _)| p == path) {
            Some(at) => at,
            None => {
                all.push((path.to_path_buf(), plx_base::fontcov::of_file(path).ok()));
                all.len() - 1
            }
        };
        all[at].1.as_ref().is_some_and(|cov| text.chars().all(|c| c.is_whitespace() || cov.contains(c as u32)))
    })
}

/// Shape and rasterize `text` in `path` at `px`: the coverage box, before any upload. The face is opened
/// once per (file, size) and the oldest closed past [`KEPT_FACES`].
fn shape(path: &Path, px: i32, text: &str) -> Option<super::rtl::Shaped> {
    let shaped = FACES.with(|faces| {
        let mut faces = faces.borrow_mut();
        let at = match faces.iter().position(|((f, s), _)| f == path && *s == px) {
            Some(at) => at,
            None => {
                faces.push(((path.to_path_buf(), px), super::rtl::Face::open(path, px)?));
                while faces.len() > KEPT_FACES {
                    faces.remove(0); // dropping the face closes it
                }
                faces.len() - 1
            }
        };
        faces[at].1.render(text, false)
    })?;
    (shaped.w > 0 && shaped.h > 0 && shaped.alpha.len() == (shaped.w * shaped.h) as usize).then_some(shaped)
}

/// `text` (one left-to-right line) in the face file `path` at `px` (its em in pixels). `None` when the
/// file is missing or lacks a letter of `text`, the text facade is unavailable or nothing renders: the
/// caller draws its own face.
pub fn caption_run(path: &Path, px: i32, text: &str) -> Option<CaptionRun> {
    #[cfg(any(test, feature = "test-support"))]
    ASKED.with(|n| n.set(n.get().wrapping_add(1)));
    if text.is_empty() || px <= 0 {
        return None;
    }
    let key: Key = (path.to_path_buf(), px, text.to_string());
    if let Some(run) = LINES.with(|lines| lines.borrow().iter().find(|(k, _)| *k == key).map(|(_, r)| *r)) {
        return Some(run);
    }
    if !covers(path, text) {
        return None;
    }
    let shaped = shape(path, px, text)?;
    let rgba: Vec<u8> = shaped.alpha.iter().flat_map(|&a| [a, a, a, a]).collect();
    let tex = upload(shaped.w, shaped.h, &rgba);
    if tex == 0 {
        return None;
    }
    let run = CaptionRun { tex, w: shaped.w, h: shaped.h, ascent: shaped.ascent };
    LINES.with(|lines| {
        let mut lines = lines.borrow_mut();
        lines.push((key, run));
        while lines.len() > CACHE_LINES {
            let (_, old) = lines.remove(0);
            super::gfx::delete_tex(old.tex);
        }
    });
    Some(run)
}

/// Upload a line, or, in a HOST TEST, do not: the seam `ui::icons::upload` and `ui::underlay::upload` have. A host
/// test has no GL context, so the GL imports there are inert ([`crate::gl_boundary`]) and a real upload would name no
/// texture, which [`caption_run`] reads as "nothing renders"; a test that renders a line (the native tests below, with
/// the host `libass-plx` staged) is handed a stand-in name instead, specced in `gfx::tex_ledger` as the real upload
/// would be, so it sees the run the television draws.
fn upload(w: i32, h: i32, rgba: &[u8]) -> c_uint {
    #[cfg(not(any(test, feature = "test-support")))]
    {
        super::gfx::upload_rgba(0, w, h, rgba.as_ptr())
    }
    #[cfg(any(test, feature = "test-support"))]
    {
        use std::sync::atomic::{AtomicU32, Ordering};
        let _ = rgba;
        /// Far above any name a test hand-picks, and apart from `ui::icons`' stand-ins.
        const STAND_IN_BASE: u32 = 0x4352_0000;
        static NEXT: AtomicU32 = AtomicU32::new(STAND_IN_BASE);
        let tex = NEXT.fetch_add(1, Ordering::Relaxed);
        super::gfx::tex_ledger::specified(tex, w, h);
        tex
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The preview refuses a line its face cannot draw, from the face's own cmap: Arimo draws Latin and
    /// Cyrillic but no Japanese, so a Japanese sample falls back to Inter; a missing file maps nothing.
    /// (No texture is touched: the refusal comes before any shaping.)
    #[test]
    fn a_line_with_a_letter_the_face_lacks_is_refused() {
        let pkg = super::super::rtl::asset_dir();
        let arimo = pkg.join("subfont-arimo-bold.ttf");
        assert!(covers(&arimo, "This is how"));
        assert!(covers(&arimo, "Так будут выглядеть"));
        assert!(!covers(&arimo, "字幕はこう見えます"));
        assert!(caption_run(&arimo, 36, "字幕").is_none());
        assert!(!covers(&pkg.join("no-such-face.ttf"), "H"));
    }
}

#[cfg(test)]
mod native_tests {
    //! Against the HOST build of the bundle and the shipped faces in `pkg/`, ignored by default like
    //! `rtl.rs`'s native tests (`make check-ass` runs them with `--include-ignored`).
    use super::*;

    #[test]
    #[ignore = "needs the host libass-plx (make libass-host)"]
    fn a_shipped_subtitle_face_renders_a_line() {
        let pkg = super::super::rtl::asset_dir();
        for file in ["subfont-arimo-bold.ttf"] {
            let small = shape(&pkg.join(file), 36, "Hxg").unwrap_or_else(|| panic!("{file} rendered nothing"));
            let large = shape(&pkg.join(file), 72, "Hxg").unwrap();
            assert!(small.w > 20 && small.h > 20 && small.ascent > 0 && small.ascent < small.h, "{file}: {}x{} ascent {}", small.w, small.h, small.ascent);
            assert!(large.w > small.w * 3 / 2, "{file}: twice the em is wider");
            assert!(small.alpha.iter().any(|&a| a > 200), "{file}: solid ink");
        }
        let run = caption_run(&pkg.join("subfont-arimo-bold.ttf"), 36, "Hxg").expect("a line the face maps is a run");
        assert!(run.tex != 0 && run.w > 20 && run.ascent > 0, "{run:?}");
        assert_eq!(caption_run(&pkg.join("subfont-arimo-bold.ttf"), 36, "Hxg"), Some(run), "a redraw is served from the cache");
        assert!(caption_run(&pkg.join("no-such-face.ttf"), 36, "Hxg").is_none(), "a missing file draws nothing (before any upload)");
        assert!(caption_run(&pkg.join("subfont-arimo-bold.ttf"), 36, "字幕").is_none(), "a letter the face lacks: the caller draws Inter");
    }
}
