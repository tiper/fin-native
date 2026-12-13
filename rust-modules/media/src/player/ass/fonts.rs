//! The faces every subtitle renderer starts with, and the order it adds them (plan D6).
//!
//! libass here runs with no font provider: it finds a face by FAMILY NAME among the faces handed
//! to `plx_ass_add_font`, and anything those faces lack falls to the default path (the CJK file,
//! with no coverage check). So Thai, Devanagari, Arabic and the other scripts of the account
//! language picker are reachable only because a face named for them is in the library:
//!
//!   * `appfont.ttf`, `appfont-bold.ttf` - Inter. Bold also answers to the family **"PlxSubs"**
//!     (a name record under Windows langID 0x0407), which the synthesized subtitle style names.
//!   * `fonts/subs/NotoSans<Script>-Bold.ttf` - one per script, cut by `tools/cut-noto-subs.py`,
//!     listed in `fonts/subs/manifest.json`. Each answers to "PlxSubs" and "Inter" as well as to its
//!     own name, and carries no Latin, digit or punctuation codepoint Inter Bold has.
//!
//! **The order is load-bearing.** libass breaks a tie between equally good members of a family by
//! the order they were added, and takes the first member for code 0 without a coverage check, so
//! both Inter faces go in before every Noto face: Latin, digits and punctuation can never be drawn
//! by a Noto face. The Noto faces follow in manifest order.
//!
//! **Read at create.** The bundled set is read from disk each time a renderer is created, handed to
//! libass (`ass_add_font` copies the bytes) and dropped: its resident cost is libass's one copy per
//! live renderer. The one exception is the viewer's typeface pick ([`choice`]): read once per process
//! and lent to libass by reference (`plx_ass_add_font_borrowed`), so a ~13 MB system face is resident
//! once, and outlives every renderer that borrows it.

use super::Fault;
use crate::player::text_style::{FaceFiles, FontFace};
use plx_plex::plex::session::SubtitleFont;
use serde::Deserialize;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

/// Inter Regular, then Inter Bold.
const INTER: [&str; 2] = ["appfont.ttf", "appfont-bold.ttf"];
/// Where the Noto faces and their manifest sit, under the app directory.
const SUBS_DIR: &str = "fonts/subs";
const MANIFEST: &str = "manifest.json";

#[derive(Deserialize)]
struct Manifest {
    faces: Vec<Entry>,
}

#[derive(Deserialize)]
struct Entry {
    file: String,
}

/// Every bundled face, in the order the renderer adds it. A missing or unreadable manifest is
/// `FontsUnavailable`, like a missing Inter: a package without them is broken, and subtitles that
/// silently lose a script are worse than a subtitle error that says why.
pub(super) fn bundled(asset_dir: &Path) -> Result<Vec<PathBuf>, Fault> {
    let dir = asset_dir.join(SUBS_DIR);
    let manifest: Manifest = std::fs::read(dir.join(MANIFEST))
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .ok_or(Fault::FontsUnavailable)?;
    if manifest.faces.is_empty() {
        return Err(Fault::FontsUnavailable);
    }
    let mut files: Vec<PathBuf> = INTER.iter().map(|name| asset_dir.join(name)).collect();
    for entry in manifest.faces {
        // A bare file name: the manifest is payload, but a path out of the directory is never right.
        let plain = !entry.file.is_empty()
            && entry.file.ends_with(".ttf")
            && !entry.file.contains(['/', '\\', '\0'])
            && !entry.file.starts_with('.');
        if !plain {
            return Err(Fault::FontsUnavailable);
        }
        files.push(dir.join(entry.file));
    }
    Ok(files)
}

/// The faces of the viewer's typeface pick that the bundled set does not hold: each with the name
/// libass is told (its file name) and its bytes, read ONCE per process and shared by every renderer
/// (`plx_ass_add_font_borrowed`), because the television's own LG Display file is ~13 MB. Inter and
/// any face that is missing or unreadable give nothing: the style's family then falls back to
/// "Inter" in libass, so a set without the file draws today's captions. A failed read is not
/// retried (the cache keeps the empty answer), so a missing system font costs one stat per process.
pub(crate) fn choice(asset_dir: &Path, font: SubtitleFont) -> Vec<(String, Arc<[u8]>)> {
    static CACHE: Mutex<Vec<(SubtitleFont, Vec<(String, Arc<[u8]>)>)>> = Mutex::new(Vec::new());
    let mut cache = CACHE.lock().unwrap_or_else(|e| e.into_inner());
    if let Some((_, faces)) = cache.iter().find(|(f, _)| *f == font) {
        return faces.clone();
    }
    let paths: Vec<PathBuf> = match FontFace::of(font).files {
        FaceFiles::Builtin => Vec::new(),
        FaceFiles::Bundled(files) => files.iter().map(|file| asset_dir.join(file)).collect(),
        FaceFiles::System(path) => vec![PathBuf::from(path)],
    };
    let mut faces = Vec::new();
    for path in paths {
        let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("").to_string();
        match std::fs::read(&path) {
            Ok(bytes) if !bytes.is_empty() && !name.is_empty() => faces.push((name, Arc::from(bytes))),
            _ => plx_base::eventlog::log(&format!("ass: subtitle font {font:?} has no readable face at {name}")),
        }
    }
    cache.push((font, faces.clone()));
    faces
}

#[cfg(test)]
mod tests;
