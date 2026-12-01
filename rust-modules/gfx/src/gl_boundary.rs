//! **The GL imports, declared once, with a host-test half that reaches no driver.**
//!
//! Every GL entry point this crate calls is declared through [`gl_imports!`], which emits ONE of
//! two things from the same list:
//!
//! * the real `extern "C"` imports, in every build that renders — the ARM cross build, the
//!   simulator, and any `cargo build`;
//! * a private module of inert functions with the same signatures, under
//!   `cfg(any(test, feature = "test-support"))`, which is how a HOST TEST binary compiles this
//!   crate (`test-support` arrives from the dependents' `[dev-dependencies]`).
//!
//! **Why the second half exists.** `build.rs` links `OpenGL.framework` for the host test binary —
//! it has to, since the `extern` block must resolve at link time — but no host test ever creates a
//! window or a GL context. On macOS the driver's per-thread dispatch table is then a null vtable
//! and EVERY entry point dereferences a fixed offset into it: an immediate SIGSEGV inside
//! `libGL.dylib`, not a graceful `GL_INVALID_OPERATION`. Measured 2026-12-01 with a probe that
//! calls each entry point in a forked child with no context: all 17 probed faulted with signal 11,
//! `glClearColor` and `glUniform4f` among them. `delete_tex` below carries the same guard for one
//! call and documents the same finding; this is that boundary made structural, so a new GL call
//! cannot reintroduce it.
//!
//! It went unnoticed because the host unit suite is gated on `ubuntu-latest` (`.github/workflows/
//! ci.yml`), where Mesa's no-context dispatch is inert, so the same test passes there. It is the
//! macOS legs that died: the daily `Build bench` gate, and developers' own Macs. Two shapes were
//! reached from a test that draws a VISIBLE walk (`plx_ui::Painter::root()`, which is not a
//! recording painter and so emits for real):
//!
//! * `gfx::frame_clear_alphas` -> `set_clear_color` -> `glClearColor`;
//! * `player_hud::classic::draw_scrim_at` -> `Painter::rect` -> `draw_rect` -> `draw_ramp` ->
//!   `glUniform*`.
//!
//! **The inert half returns what an absent driver returns**: zero for every value, null for every
//! pointer, and it leaves output parameters untouched — so a program or texture name is 0, a
//! uniform location is 0, a framebuffer is incomplete, `glGetError` is `GL_NO_ERROR`, and every
//! `glGetString` caller takes its own documented null path. That is the behaviour the Linux gate
//! has always exercised, which is why this changes no host test's verdict; it only stops the
//! macOS legs from dying. Nothing about device or simulator rendering changes: neither build
//! enables `test-support`.
//!
//! A stub is `unsafe fn` so every existing `unsafe { .. }` call site compiles unchanged, and its
//! parameters are unnamed because it reads none of them.

/// Declare GL entry points for both halves of the boundary. See the module docs.
///
/// Each entry is `fn name(args) -> ret; stub;`, where `stub` is the value the host-test half
/// returns (`()` for a void entry). `link "sym"` renames the REAL import only (the `_raw` imports
/// whose safe wrapper takes the plain name); attributes before `fn` reach both halves, so a
/// `cfg`-gated entry stays gated in both.
macro_rules! gl_imports {
    ($(
        $(#[$attr:meta])*
        fn $name:ident $(link $link:literal)? ($($arg:ident : $ty:ty),* $(,)?) $(-> $ret:ty)? ; $stub:expr ;
    )*) => {
        #[cfg(not(any(test, feature = "test-support")))]
        extern "C" {
            $(
                $(#[$attr])*
                $(#[link_name = $link])?
                fn $name($($arg : $ty),*) $(-> $ret)?;
            )*
        }

        #[cfg(any(test, feature = "test-support"))]
        mod gl_without_a_context {
            #![allow(dead_code)] // the whole boundary is mirrored; not every entry is called in every test configuration
            #![allow(non_snake_case)] // these stand in for C symbols, exactly as the extern half spells them
            #[allow(unused_imports)]
            use std::os::raw::{c_char, c_int, c_uint, c_void};
            $(
                $(#[$attr])*
                pub unsafe fn $name($(_ : $ty),*) $(-> $ret)? { $stub }
            )*
        }
        #[cfg(any(test, feature = "test-support"))]
        use gl_without_a_context::*;
    };
}

pub(crate) use gl_imports;

#[cfg(test)]
mod tests {
    /// **No GL entry point is declared outside `gl_imports!`.** A raw `extern "C"` GL import
    /// resolves against `OpenGL.framework` in a host test binary too, where there is no context and
    /// every call faults (the module docs). The boundary is only a boundary while every import goes
    /// through it, and a new one added the obvious way — an `extern` block beside the existing code —
    /// would compile, pass on the Linux gate, and kill the macOS legs again. This reads the crate's
    /// own sources, so a NEW file is covered without being listed here.
    #[test]
    fn every_gl_import_goes_through_the_boundary() {
        fn walk(dir: &std::path::Path, out: &mut Vec<String>) {
            let mut linked_gl = false;
            for entry in std::fs::read_dir(dir).expect("the crate's src directory") {
                let path = entry.expect("a directory entry").path();
                if path.is_dir() {
                    walk(&path, out);
                    continue;
                }
                if path.extension().and_then(|e| e.to_str()) != Some("rs") {
                    continue;
                }
                let text = std::fs::read_to_string(&path).expect("a readable source file");
                // Every `extern "C"` block in this file (any spacing), and whether it declares a
                // GL symbol — by its local name, or under a `link_name` alias, the shape the
                // `_raw` imports use: an aliased import evades a name-only scan.
                for block in text.split("extern \"C\"").skip(1) {
                    for line in block.lines() {
                        let t = line.trim();
                        if t == "}" {
                            break; // the block's own close, at whatever indent
                        }
                        if t.starts_with("fn gl") && t[5..].starts_with(|c: char| c.is_uppercase()) {
                            out.push(format!("{}: {t}", path.display()));
                        }
                        // The attribute precedes the declaration, so remember it across lines.
                        if t.starts_with("#[") {
                            linked_gl = linked_gl || {
                                let rest = t.trim_start_matches(|c: char| c == '[' || c == '#');
                                rest.starts_with("link_name") && rest.contains("\"gl")
                            };
                            continue;
                        }
                        if linked_gl && t.starts_with("fn ") {
                            out.push(format!("{}: {t}", path.display()));
                            linked_gl = false;
                        } else {
                            linked_gl = false;
                        }
                    }
                }
            }
        }
        let mut offenders = Vec::new();
        walk(
            &std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src"),
            &mut offenders,
        );
        assert!(
            offenders.is_empty(),
            "GL imports must be declared through gl_imports! so a host test reaches no driver:\n{}",
            offenders.join("\n")
        );
    }
}
