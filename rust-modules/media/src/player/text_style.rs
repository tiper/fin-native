//! The look of a text subtitle, as numbers: the viewer's size and position picks mapped to the
//! constants the synthesized ASS header (`text_ass::header`) and the screen's HUD lift are built
//! from. Pure, but for [`read_system_face`], the boot-time read of the television face's cmap (and
//! [`system_face_letters`], the host's read of what it found); nothing here touches libass or the screen.
//!
//! Media cannot use appkit and the synthesized header needs these values, so the mapping lives
//! here and appkit reads it (plan `libass-text-subs` §2.5). [`today_baseline`] and its companions
//! mirror the maths `player_hud::caption_geometry_for`/`caption_layout` use, kept with hard-coded
//! constants so a tie test in appkit can pin that the two cannot drift apart.

use plx_plex::plex::session::{SubtitleBackground, SubtitleEdge, SubtitleFont, SubtitlePosition, SubtitleSize, SubtitleTone};

/// The logical canvas a text-origin subtitle frame is rendered into (`PlayResX/Y` of the header).
/// `plx_base::surface::LOGICAL_*` is the one definition of the canvas; they are whole numbers.
pub const SCR_W: f32 = plx_base::surface::LOGICAL_W;
pub const SCR_H: f32 = plx_base::surface::LOGICAL_H;

/// The caption's face in px at scale 1 (the default Medium size), before [`size_scale`].
pub const CAPTION_FACE: f32 = 36.0;

/// The vertical pitch of one caption line at scale 1; it scales with the face.
pub const CAPTION_LINE_PITCH: f32 = 48.0;

/// The widest a caption line runs at the base face: about 42 characters of bold caption text.
pub const CAPTION_WRAP_W: f32 = 760.0;

/// The widest a caption line ever runs, at any size: three quarters of the screen.
pub const CAPTION_MAX_W: f32 = SCR_W * 0.75;

/// The caption line count the block is bottom-anchored at; the Timing capsule's y is fixed by it.
pub const CAPTION_ANCHOR_LINES: usize = 3;

/// The gap between the bottom of the frame and the bottom of the bespoke caption block at the Low
/// position (`SCR_H - SUB_BASE_Y`), and, symmetrically, the gap between the top of the frame and the
/// top of the first line of a top-aligned cue ([`TOP_MARGIN_V`]). It is the geometry of the block
/// the appkit draw places, which the Timing capsule is cleared against, so it is NOT the libass
/// `MarginV` of the Low position: libass sets the same line on a different box ([`INK_TRIM`]).
pub const BOTTOM_GAP: f32 = 100.0;

/// How much nearer the frame's bottom libass's `MarginV` sits than [`BOTTOM_GAP`], so the ink
/// baseline of a one-line cue lands where [`today_ink_baseline`] puts it. Fixed by the native
/// golden (`ass::tests::synth`): with `MarginV = BOTTOM_GAP`, libass's Inter Bold baseline
/// sat 3.56 / 3 / 2 / 2 px ABOVE today's at the four sizes (971 / 968 / 966 / 963 against
/// 974.56 / 971 / 968 / 965 at Low), because the two layouts put the line on different boxes;
/// shifting every size down by 3 px leaves each within 1. It costs 3 px of the clearance the HUD
/// lift leaves under the band's ceiling (the lifted ink of "Hxg" ends about 2 px past it, today's
/// "g" about 1).
pub const INK_TRIM: f32 = 3.0;

/// The inset the bespoke caption draw adds under a line's top (`player_hud::draw_caption_block`
/// draws at `line_top + 4`).
pub const CAPTION_TEXT_INSET: f32 = 4.0;

/// The top of classic's control row, the one input of [`HudBand::CLASSIC`]: a text caption lifted
/// with the HUD up must end above it, deep marks included (plan §2.4, as amended: the golden's
/// criterion is this row, not the ceiling above it). Nothing else reads it; every reader takes the
/// band as an argument.
const HUD_CONTROLS_TOP_Y: f32 = SCR_H - 288.0;

/// The gap between a HUD's control row and the ceiling a lifted caption is held under: classic's own
/// 792 - 780. The lifted ink of "Hxg" overhangs that ceiling by about 2 px ([`INK_TRIM`]).
pub const CAPTION_INK_CLEARANCE: f32 = 12.0;

/// The top of the safe area (`plx_ui::consts::SAFE`'s y, which media cannot name): a caption lifted
/// clear of a section never rises past it ([`HudBand::clear_rise`]).
pub const CAPTION_SAFE_TOP_Y: f32 = 54.0;

/// The `MarginV` of the top-aligned styles: independent of the Position setting.
pub const TOP_MARGIN_V: f32 = BOTTOM_GAP;

/// Where the caption block sits with the transport DOWN, before the Position pick. With the
/// transport UP it lifts to the ceiling of the HUD's [`HudBand`].
pub const SUB_BASE_Y: f32 = SCR_H - BOTTOM_GAP;

/// **The band a HUD occupies at the bottom of the screen**, as the numbers every caption reader
/// needs: the top of the control row (`controls_top_y`), the ceiling a lifted caption is held
/// under (`ceil_y`, clear of the row's top by [`CAPTION_INK_CLEARANCE`]), the fixed distance a
/// text caption moves up while the HUD is up (`lift`, `SUB_BASE_Y - ceil_y`, the same at every
/// Position and size: plan §2.4; a boxed caption also rises by its box's padding, [`TextStyle::box_lift`])
/// and, while a player section is open, how much further a caption
/// has risen to clear it (`rise`). It is a value the layout reports, never a global: the readers
/// (`caption_geometry_for`, `hud_lift`, `today_baseline`, the libass lift) take it as an argument.
///
/// **The rise** (`docs/hud-plugins.md`, "Captions"): a caption's bottom limit is the HUD-up limit P of
/// the viewer's Position (`ceil_y - position_lift`) while no section is open, and
/// `min(P, S - CAPTION_INK_CLEARANCE)` while one is, `S` being the resting top of everything the HUD
/// has open. `rise[i]` is `P - limit` for Position `i` in [`SubtitlePosition::LADDER`] order (every
/// rung of the px ladder, lowest first), so a Position that already clears the section has none, and the limit is `P - rise`
/// exactly: a band with every `rise` zero leaves every reader's arithmetic as it was. The rise is
/// motion (a spring the HUD steps, `player_hud::motion`), which is why it is a field of the value
/// the readers take and not something they compute.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct HudBand {
    pub ceil_y: f32,
    pub controls_top_y: f32,
    pub lift: f32,
    pub rise: [f32; SubtitlePosition::RUNGS],
}

impl HudBand {
    /// The one constructor: `ceil_y` and `lift` follow from the control row's top; nothing is open.
    pub const fn from_controls_top(controls_top_y: f32) -> Self {
        let ceil_y = controls_top_y - CAPTION_INK_CLEARANCE;
        Self { ceil_y, controls_top_y, lift: SUB_BASE_Y - ceil_y, rise: [0.0; SubtitlePosition::RUNGS] }
    }

    /// Classic's band: control row at 792, ceiling 780, lift 200 (`text_style::tests` pins them).
    pub const CLASSIC: Self = Self::from_controls_top(HUD_CONTROLS_TOP_Y);

    /// This band with the rise a section has lifted the captions by (one entry per Position).
    pub const fn with_rise(self, rise: [f32; SubtitlePosition::RUNGS]) -> Self {
        Self { rise, ..self }
    }

    /// P: where the HUD-up limit of `position` sits with no section open. A pick below Low stands
    /// at Low's limit (the band's ceiling) rather than under it, where the control row is.
    pub fn rest_limit(&self, position: SubtitlePosition) -> f32 {
        self.ceil_y - position_lift(position).max(0.0)
    }

    /// How far a bottom-anchored text caption at `position` moves up while the HUD is up, before any
    /// section rise: the band's [`lift`](Self::lift), plus whatever a pick below Low sits under the
    /// Low baseline, so the lifted caption ends at [`rest_limit`](Self::rest_limit) and never runs
    /// into the control row. At Low and above it is exactly `lift` (plan §2.4).
    pub fn lift_for(&self, position: SubtitlePosition) -> f32 {
        self.lift + (-position_lift(position)).max(0.0)
    }

    /// The rise of `position`'s limit, before the safe-area clamp ([`clear_rise`](Self::clear_rise)).
    pub fn rise_for(&self, position: SubtitlePosition) -> f32 {
        self.rise.get(position.index() as usize).copied().unwrap_or(0.0)
    }

    /// The rise each Position takes to stand `CAPTION_INK_CLEARANCE` above a block whose top edge is
    /// `block_top`: `max(0, P - (block_top - CAPTION_INK_CLEARANCE))`. A Position already above that
    /// takes none (Position gives way first).
    pub fn rise_to_clear(&self, block_top: f32) -> [f32; SubtitlePosition::RUNGS] {
        SubtitlePosition::LADDER.map(|p| (self.rest_limit(p) - (block_top - CAPTION_INK_CLEARANCE)).max(0.0))
    }

    /// **The safe-area clamp**: of the `rise` a caption of `height` px was given, the part that keeps
    /// its top at or under [`CAPTION_SAFE_TOP_Y`] when its bottom stands on `rest - rise`. A caption
    /// that would cross it stops there and overlaps the section instead (captions are drawn above
    /// sections); its size never gives way. A caption already past the safe top at `rest` (P itself) is
    /// not moved further, and a zero rise stays exactly zero.
    pub fn clear_rise(rise: f32, rest: f32, height: f32) -> f32 {
        rise.min((rest - CAPTION_SAFE_TOP_Y - height).max(0.0))
    }
}

/// The Timing capsule's bottom y: [`SUB_BASE_Y`] cleared by the tallest caption block that stays
/// bottom-anchored, so a three-line caption never overlaps the capsule.
pub const CAPSULE_BOTTOM_Y: f32 = SUB_BASE_Y - CAPTION_ANCHOR_LINES as f32 * CAPTION_LINE_PITCH;

/// The screen's bottom margin (`plx_ui::consts::MARGIN_Y`, which media cannot name): the lowest y
/// a caption block may reach with the transport down.
pub const CAPTION_FLOOR_Y: f32 = SCR_H - 54.0;

/// libass sizes a face by its OS/2 win metrics, not by its em: for the shipped Inter Bold,
/// `(usWinAscent 2269 + usWinDescent 660) / unitsPerEm 2048`. A style's `Fontsize` is therefore
/// `CAPTION_FACE * scale * INTER_BOLD_WIN_EM` to draw today's em. `text_style::tests::inter_win_ratio`
/// reads the shipped TTF and fails if this stops being true.
pub const INTER_BOLD_WIN_ASCENT_EM: f64 = 2269.0 / 2048.0;
pub const INTER_BOLD_WIN_DESCENT_EM: f64 = 660.0 / 2048.0;
pub const INTER_BOLD_WIN_EM: f64 = INTER_BOLD_WIN_ASCENT_EM + INTER_BOLD_WIN_DESCENT_EM;

/// Inter Bold's `hhea` ascender over its em (`1984 / 2048`): SDL_ttf puts the baseline of the
/// bespoke draw `ceil(face * INTER_BOLD_HHEA_ASCENT_EM)` rows under a line's draw y.
/// `text_style::tests::inter_win_ratio` pins it to the shipped TTF.
pub const INTER_BOLD_HHEA_ASCENT_EM: f32 = 1984.0 / 2048.0;

/// The face-size multiplier for the viewer's size pick: its px over the Medium face's
/// [`CAPTION_FACE`] (the named sizes are 28/36, 1.0, 1.25, 1.5 and 65/36; a size from the style
/// page anything from 0.5 to 2.0).
pub fn size_scale(size: SubtitleSize) -> f32 {
    size.px() as f32 / CAPTION_FACE
}

/// How far ABOVE the Low baseline the viewer's Position pick lifts the caption: the pick's gap
/// less [`BOTTOM_GAP`]. Low is the baseline every build before the preference drew, so it lifts
/// nothing; a gap under Low's is a negative lift, which moves the caption DOWN towards the bottom
/// edge.
pub fn position_lift(position: SubtitlePosition) -> f32 {
    position.gap_px() as f32 - BOTTOM_GAP
}

/// The pixel width a caption line wraps at for the viewer's size `scale`.
pub fn wrap_width(scale: f32) -> f32 {
    (CAPTION_WRAP_W * scale).min(CAPTION_MAX_W)
}

/// The left and right margin of the synthesized styles: the wrap width centred on the frame,
/// rounded to the whole pixel an ASS margin is.
pub fn side_margin(scale: f32) -> u32 {
    ((SCR_W - wrap_width(scale)) / 2.0).round().max(0.0) as u32
}

/// The `MarginV` of the bottom-aligned styles: the gap under the last line ([`BOTTOM_GAP`] less
/// [`INK_TRIM`]) plus the Position lift.
pub fn bottom_margin_v(position: SubtitlePosition) -> u32 {
    (BOTTOM_GAP - INK_TRIM + position_lift(position)).round() as u32
}

/// The y (frame pixels, from the top) of the bottom of the last line box of a bottom-aligned cue
/// at `position`: `PlayResY - MarginV`, where libass puts it (plan §2.2). The screen's lift uses it
/// to tell a bottom region from a top or middle one.
pub fn bottom_anchor_y(position: SubtitlePosition) -> f32 {
    SCR_H - bottom_margin_v(position) as f32
}

/// The `Fontsize` of the synthesized styles at `scale`: today's em times the Inter win ratio.
pub fn font_size(scale: f32) -> f64 {
    CAPTION_FACE as f64 * scale as f64 * INTER_BOLD_WIN_EM
}

/// The renderer-wide line spacing (`ass_set_line_spacing`, frame pixels) that turns libass's
/// face-height advance into today's pitch of `CAPTION_LINE_PITCH * scale`.
pub fn line_spacing(scale: f32) -> f64 {
    CAPTION_LINE_PITCH as f64 * scale as f64 - font_size(scale)
}

/// Where a subtitle typeface's files come from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FaceFiles {
    /// Inter: the renderer's own bundled faces (`ass::fonts::bundled`), nothing more to add.
    Builtin,
    /// Files the package ships beside the binary (plain names in the app directory).
    Bundled(&'static [&'static str]),
    /// One file of the television's own system fonts, used where it is and never shipped (an
    /// absolute path). A set without it draws Inter: libass falls back to the family "Inter".
    System(&'static str),
}

/// **One typeface the synthesized text-subtitle style can name** (the viewer's `SubtitleFont`).
/// libass sizes a face by its OS/2 win metrics and every face draws a different cap height at one
/// em, so the style's `Fontsize` is scaled per face to draw [`INTER_CAP_EM`]'s cap height at the
/// viewer's size: a size pick reads the same whichever face is chosen, and the line pitch stays
/// `CAPTION_LINE_PITCH * scale` ([`line_spacing_for`]).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct FontFace {
    /// The family the style's `Fontname` names: libass matches it against the face's name records
    /// (family, full and PostScript names).
    pub family: &'static str,
    /// Whether the style asks for bold (`Bold: -1`). Off for a family whose named face is already
    /// the weight to draw (Inter Bold under its "PlxSubs" alias, LG Display's one regular face).
    pub bold: bool,
    pub files: FaceFiles,
    /// `(usWinAscent + usWinDescent) / unitsPerEm` of the face libass draws.
    pub win_em: f64,
    /// `usWinDescent / unitsPerEm` of that face: libass sets a line's baseline this many ems above the
    /// bottom of its line box (`ass_font_get_asc_desc`), so each face stands at its own height in the box
    /// ([`baseline_rise`]).
    pub win_descent_em: f64,
    /// `sCapHeight / unitsPerEm` of that face.
    pub cap_em: f64,
    /// What a face the package ships maps (read from its file by
    /// `each_shipped_face_draws_the_letters_its_table_says`); `None` for the television's own, whose
    /// file differs by set and is read where it is ([`read_system_face`], [`Self::letters`]).
    pub drawn: Option<Drawn>,
}

/// Inter Bold's cap height over its em (`1490 / 2048`): the cap height every face is sized to.
pub const INTER_CAP_EM: f64 = 1490.0 / 2048.0;

// The shipped alternative face (`pkg/subfont-arimo-bold.ttf`, SIL OFL 1.1), read from its OS/2 and
// head tables; `text_style::tests::subtitle_face_metrics_match_the_shipped_files` reads the file.
/// Arimo Bold (Arial's metrics): upm 2048, win 2136 + 797, cap height 1409.
pub const ARIMO_WIN_EM: f64 = (2136.0 + 797.0) / 2048.0;
pub const ARIMO_WIN_DESCENT_EM: f64 = 797.0 / 2048.0;
pub const ARIMO_CAP_EM: f64 = 1409.0 / 2048.0;

impl FontFace {
    /// The face of a viewer's pick.
    pub fn of(font: SubtitleFont) -> FontFace {
        match font {
            SubtitleFont::Inter => FontFace {
                family: super::text_ass::STYLE_FONT,
                bold: false,
                files: FaceFiles::Builtin,
                win_em: INTER_BOLD_WIN_EM,
                win_descent_em: INTER_BOLD_WIN_DESCENT_EM,
                cap_em: INTER_CAP_EM,
                // the Noto faces were cut for exactly what Inter lacks
                drawn: Some(Drawn::named(&[], false)),
            },
            // The television's own UI typeface (`/usr/share/fonts`, webOS 4.x): one 500-weight face
            // whose family record reads "LG Display-Regular", drawn at its own weight. Measured on an
            // OLED55C8 (webOS 4.4.3): upm 1000, win 950 + 220, cap height 711. What it draws is read
            // from the set's own file at boot (on that set: Thai, Arabic, Hebrew and CJK past Latin,
            // Greek and Cyrillic, 43,457 codepoints; a few rare letters, Azerbaijani ə among them,
            // fall back one by one).
            SubtitleFont::LgDisplay => FontFace {
                family: "LG Display-Regular",
                bold: false,
                files: FaceFiles::System("/usr/share/fonts/LG_Display-Regular.ttf"),
                win_em: 1170.0 / 1000.0,
                win_descent_em: 220.0 / 1000.0,
                cap_em: 711.0 / 1000.0,
                drawn: None,
            },
            SubtitleFont::Arimo => FontFace {
                family: "Arimo",
                bold: true,
                files: FaceFiles::Bundled(&["subfont-arimo-bold.ttf"]),
                win_em: ARIMO_WIN_EM,
                win_descent_em: ARIMO_WIN_DESCENT_EM,
                cap_em: ARIMO_CAP_EM,
                drawn: Some(Drawn::named(&["Hebrew"], false)),
            },
        }
    }
}

/// [`font_size`] for the face of `font`: the em that draws Inter Bold's cap height at `scale`, as a
/// libass `Fontsize` (the face's win height).
pub fn font_size_for(scale: f32, font: SubtitleFont) -> f64 {
    let face = FontFace::of(font);
    CAPTION_FACE as f64 * scale as f64 * (INTER_CAP_EM / face.cap_em) * face.win_em
}

/// **How much higher libass sets `font`'s baseline than Inter Bold's** in the same line box, in canvas px
/// (negative: lower). A bottom-aligned line box ends where the style's margin puts it whatever the face,
/// and libass stands the baseline the face's win descent above that (`ass_font_get_asc_desc`), at the em
/// that gives Inter Bold's cap height ([`font_size_for`]): Arimo's deeper descent stands it higher, LG
/// Display's shallower one lower. The subtitle style page's sample lifts a face's letters by it, so they sit
/// in the box where libass draws them (#657).
pub fn baseline_rise(scale: f32, font: SubtitleFont) -> f32 {
    let face = FontFace::of(font);
    let em = CAPTION_FACE as f64 * scale as f64;
    (em * (INTER_CAP_EM / face.cap_em) * face.win_descent_em - em * INTER_BOLD_WIN_DESCENT_EM) as f32
}

/// [`line_spacing`] for the face of `font`: the pitch stays `CAPTION_LINE_PITCH * scale`.
pub fn line_spacing_for(scale: f32, font: SubtitleFont) -> f64 {
    CAPTION_LINE_PITCH as f64 * scale as f64 - font_size_for(scale, font)
}

/// **The letters a subtitle's language is written in**, grouped as the bundled fallback faces split them
/// (`pkg/fonts/subs/manifest.json`, cut by `tools/cut-noto-subs.py`): a letter the viewer's face does not
/// map is drawn by those faces (`ass::fonts`), so a face pick changes nothing for a subtitle written in
/// a script the face lacks. The player's Style menu and the subtitle style page say so
/// ([`falls_back`]) rather than leave the pick looking broken.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Letters {
    /// Latin, Greek and Cyrillic: the manifest's `inter` bucket.
    Inter,
    /// The script one bundled Noto face is cut for: its index in [`SCRIPT_LANGUAGES`].
    Script(usize),
    /// Chinese, Japanese and Korean (the manifest's `cjk` bucket): Noto Sans CJK's.
    Cjk,
}

/// The manifest's Noto faces in its order (`faces[].script`), each with the languages (ISO 639-1)
/// written in its script and five of its common letters, what a face is probed with
/// ([`Drawn::of_coverage`]). The manifest's own `sample` is the cut's rarest letters, which a face
/// that draws the script's everyday text can lack (the set's LG Display maps basic Arabic, not
/// U+0620). `letters_match_the_fallback_manifest` holds the names and languages equal to the manifest.
pub const SCRIPT_LANGUAGES: [(&str, &[&str], &str); 22] = [
    ("Thai", &["th"], "กขคงจ"),
    ("Lao", &["lo"], "ກຂຄງຈ"),
    ("Khmer", &["km"], "កខគឃង"),
    ("Myanmar", &["my"], "ကခဂဃင"),
    ("Devanagari", &["hi", "mr", "ne", "sa", "pi", "bh", "ks", "sd"], "कखगघङ"),
    ("Bengali", &["bn", "as"], "কখগঘঙ"),
    ("Gurmukhi", &["pa"], "ਕਖਗਘਙ"),
    ("Gujarati", &["gu"], "કખગઘઙ"),
    ("Tamil", &["ta"], "கஙசஞட"),
    ("Telugu", &["te"], "కఖగఘఙ"),
    ("Kannada", &["kn"], "ಕಖಗಘಙ"),
    ("Malayalam", &["ml"], "കഖഗഘങ"),
    ("Sinhala", &["si"], "කඛගඝඞ"),
    ("Oriya", &["or"], "କଖଗଘଙ"),
    ("Tibetan", &["bo", "dz"], "ཀཁགངཅ"),
    ("Arabic", &["ar", "fa", "ur", "ps", "ug", "ha"], "ابتثج"),
    ("Hebrew", &["he", "yi"], "אבגדה"),
    ("Thaana", &["dv"], "ހށނރބ"),
    ("Georgian", &["ka"], "აბგდე"),
    ("Armenian", &["hy"], "աբգդե"),
    ("Ethiopic", &["am", "ti"], "ሀለሐመሠ"),
    ("CanadianAboriginal", &["iu", "cr", "oj"], "ᐁᐃᐅᐊᐸ"),
];
/// The manifest's `cjk` bucket, by primary subtag, and the line a face is probed with for it.
const CJK_LANGUAGES: [&str; 3] = ["ja", "zh", "ko"];
const CJK_SAMPLE: &str = "字幕はこう見えます자막";
/// The manifest's `uncovered` languages: no bundled face draws their script (or, for Mongolian, the
/// script a subtitle is in cannot be told from the tag), so nothing is said about them.
const UNCOVERED_LANGUAGES: [&str; 3] = ["ii", "ae", "mn"];

/// The letters a subtitle in the language `tag` is written in (a stream's ISO 639-2 `languageCode`,
/// an account's `"pt-BR"`): `None` for an empty, unknown or uncovered language.
pub fn letters_of(tag: &str) -> Option<Letters> {
    let code = plx_data::metadata::two_letter_code(tag)?;
    let code = code.as_str();
    if CJK_LANGUAGES.contains(&code) {
        return Some(Letters::Cjk);
    }
    if let Some(i) = SCRIPT_LANGUAGES.iter().position(|(_, languages, _)| languages.contains(&code)) {
        return Some(Letters::Script(i));
    }
    // every other language of the account catalog is the `inter` bucket's
    let catalogued = plx_plex::plex::languages::LANGUAGES.iter().any(|l| l.code.split('-').next() == Some(code));
    (catalogued && !UNCOVERED_LANGUAGES.contains(&code)).then_some(Letters::Inter)
}

/// What a face maps past Latin, Greek and Cyrillic (which every face draws): one bit per
/// [`SCRIPT_LANGUAGES`] entry, and whether it maps Chinese, Japanese and Korean.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Drawn {
    pub scripts: u32,
    pub cjk: bool,
}

impl Drawn {
    /// A face that maps the scripts named (by their [`SCRIPT_LANGUAGES`] names).
    fn named(scripts: &[&str], cjk: bool) -> Drawn {
        let bits = SCRIPT_LANGUAGES.iter().enumerate().filter(|(_, (name, ..))| scripts.contains(name)).fold(0, |b, (i, _)| b | 1 << i);
        Drawn { scripts: bits, cjk }
    }

    /// What a face with the cmap `cov` maps, each script probed with its common letters.
    pub fn of_coverage(cov: &plx_base::fontcov::Coverage) -> Drawn {
        let covers = |text: &str| text.chars().all(|c| cov.contains(c as u32));
        let bits = SCRIPT_LANGUAGES.iter().enumerate().filter(|(_, (.., sample))| covers(sample)).fold(0, |b, (i, _)| b | 1 << i);
        Drawn { scripts: bits, cjk: covers(CJK_SAMPLE) }
    }

    pub fn draws(self, letters: Letters) -> bool {
        match letters {
            Letters::Inter => true,
            Letters::Script(i) => self.scripts & (1 << i) != 0,
            Letters::Cjk => self.cjk,
        }
    }

    /// The scripts' names, for the boot log.
    fn names(self) -> Vec<&'static str> {
        let mut out: Vec<&str> = SCRIPT_LANGUAGES.iter().enumerate().filter(|(i, _)| self.scripts & (1 << i) != 0).map(|(_, (n, ..))| *n).collect();
        if self.cjk {
            out.push("CJK");
        }
        out
    }
}

/// What the television's own face draws (LG Display, the one [`FaceFiles::System`] face), read from
/// the set's file once at boot ([`read_system_face`]): its file differs by model, firmware and
/// region, so it is never assumed. Unset on a host, before the read and where the file is unreadable.
static SYSTEM_FACE: std::sync::OnceLock<Drawn> = std::sync::OnceLock::new();

/// **Read the television face's cmap**, once, at boot beside `devcaps::probe`: only the `cmap` table is
/// read (`plx_base::fontcov::of_file`, the reader the app's own fonts use), and the file is closed before
/// it is decoded. Logs what it found, e.g. on the OLED55C8 (webOS 4.4.3):
/// `subtitle font: LG Display-Regular draws Thai Arabic Hebrew CJK (read in 4 ms)`.
pub fn read_system_face() {
    for font in SubtitleFont::LADDER {
        let face = FontFace::of(font);
        let FaceFiles::System(path) = face.files else { continue };
        let t0 = std::time::Instant::now();
        match plx_base::fontcov::of_file(std::path::Path::new(path)) {
            Ok(cov) => {
                let drawn = Drawn::of_coverage(&cov);
                let _ = SYSTEM_FACE.set(drawn);
                plx_base::eventlog::log(&format!(
                    "subtitle font: {} draws {} (read in {} ms)",
                    face.family,
                    drawn.names().join(" "),
                    t0.elapsed().as_millis()
                ));
            }
            Err(e) => plx_base::eventlog::log(&format!("subtitle font: {} unreadable at {path} ({e}): nothing said of it", face.family)),
        }
    }
}

/// **What the television's face draws, as read at boot** ([`read_system_face`]): `None` on a host, before
/// the read and where the file is unreadable. A process-global read, so the app's host takes it into the
/// screens' captured inputs (`ScreenInputs::system_face`) and a machine is handed the value; the globals
/// rule of `ci/check-deps.sh` names it.
pub fn system_face_letters() -> Option<Drawn> {
    SYSTEM_FACE.get().copied()
}

impl FontFace {
    /// What this face maps: a shipped face's table ([`Self::drawn`]), and for the television's own the
    /// `system` reading the caller was handed ([`system_face_letters`], `None` before the read or where it failed).
    pub fn letters(&self, system: Option<Drawn>) -> Option<Drawn> {
        match self.files {
            FaceFiles::System(_) => system,
            FaceFiles::Builtin | FaceFiles::Bundled(_) => self.drawn,
        }
    }
}

/// Whether a subtitle in the language `tag` is drawn in the bundled Noto faces rather than in the face
/// of `font`, because that face lacks its letters: what the player's Style menu and the subtitle style
/// page say beside the face. `system` is what the television's own face draws, as the caller was handed it
/// ([`system_face_letters`]). `false` when the face draws them, when the language is unknown, and when
/// what the face draws is not known (the television's face before its read).
pub fn falls_back(font: SubtitleFont, tag: &str, system: Option<Drawn>) -> bool {
    match (letters_of(tag), FontFace::of(font).letters(system)) {
        (Some(letters), Some(drawn)) => !drawn.draws(letters),
        _ => false,
    }
}

/// **The face a pick draws in**: the pick itself, except the television's own face where the set's file was not
/// read (`system` is `None`: a host, a set without the file, an unreadable one), which draws Inter. libass falls back
/// to the family "Inter" for a style naming a face it was handed no file for, so the style names Inter's family,
/// weight and em too, and the captions match a pick of Inter and the style page's sample.
pub fn drawn_font(font: SubtitleFont, system: Option<Drawn>) -> SubtitleFont {
    match FontFace::of(font).files {
        FaceFiles::System(_) if system.is_none() => SubtitleFont::Inter,
        _ => font,
    }
}

/// The viewer picks the synthesized header is a function of.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TextStyle {
    pub size: SubtitleSize,
    pub position: SubtitlePosition,
    /// The viewer's COLOUR pick, normalized by [`header_tone`]: white unless the pick is a colour
    /// rung ([`SubtitleTone::text_rgb8`]), because the greys only dim and are applied as a tint at
    /// draw time, so a change among them must not restyle a track.
    pub tone: SubtitleTone,
    /// The viewer's typeface pick as it draws ([`drawn_font`]): the family the header's styles name
    /// ([`FontFace::of`]).
    pub font: SubtitleFont,
    /// The viewer's edge pick: with [`Self::background`], the header's outline, shadow and box
    /// ([`CaptionEdges::of`]).
    pub edge: SubtitleEdge,
    /// The viewer's background pick: the box behind each cue ([`CaptionEdges::of`]).
    pub background: SubtitleBackground,
}

impl Default for TextStyle {
    fn default() -> Self {
        Self {
            size: SubtitleSize::Medium,
            position: SubtitlePosition::LOW,
            tone: SubtitleTone::White,
            font: SubtitleFont::Inter,
            edge: SubtitleEdge::Outline,
            background: SubtitleBackground::Off,
        }
    }
}

/// The part of a tone pick the synthesized header carries: the pick itself when it is a colour,
/// white otherwise.
pub fn header_tone(tone: SubtitleTone) -> SubtitleTone {
    if tone.text_rgb8().is_some() { tone } else { SubtitleTone::White }
}

/// The width of the thin dark outline, in px of the 1920x1080 canvas: Edge's default, and what every
/// build before the Edge preference drew. Like every width here it does not grow with the size pick.
pub const OUTLINE_PX: f64 = 2.0;
/// The width of the Thick outline.
pub const THICK_OUTLINE_PX: f64 = 4.0;
/// How far the drop shadow falls, down and to the right.
pub const SHADOW_PX: f64 = 3.0;
/// The opacity of the outline and the drop shadow: the outline's `&H26` alpha (`header`), the
/// preview's `scrim_black(0.85)`.
pub const EDGE_OPACITY: f32 = 0.85;
/// The box's padding around the cue's line boxes, over the caption's em, to the whole px (libass rounds
/// the `Shadow` that carries it, `add_background`): it grows with the size pick, so a Huge caption is not
/// boxed tighter than a Small one.
pub const BOX_PAD_EM: f64 = 0.25;
/// The opacity of the Translucent box.
pub const TRANSLUCENT_BOX_OPACITY: f32 = 0.6;

/// The box behind a cue: how far it reaches past the cue's line boxes (its padding, the outline
/// included) and how opaque its black is.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct CaptionBox {
    pub pad: f64,
    pub opacity: f32,
}

/// **What the viewer's Edge and Background picks draw**, the one definition the synthesized header
/// ([`super::text_ass::header`]) and the subtitle style page's preview are both built from.
///
/// libass draws a box only as `BorderStyle=4`: one rectangle per event, the event's line boxes (each a
/// face's win height) grown by the outline and then by `Shadow`, in the style's back colour, and the
/// shadow it would draw is not drawn (`ass_render.c`: `render_text` skips the shadow bitmaps and
/// `add_background` pads by the shadow). So under a box the shadow is the box's padding: Drop shadow
/// draws the box alone and Outline + shadow the outline in the box, as the maintainer agreed (#657).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct CaptionEdges {
    /// The outline's width in canvas px; 0 for none.
    pub outline: f64,
    /// How far the drop shadow falls; 0 for none, and always 0 under a box.
    pub shadow: f64,
    /// The box behind each cue, or none.
    pub boxed: Option<CaptionBox>,
}

impl CaptionEdges {
    pub fn of(edge: SubtitleEdge, background: SubtitleBackground, scale: f32) -> CaptionEdges {
        let (outline, shadow) = match edge {
            SubtitleEdge::None => (0.0, 0.0),
            SubtitleEdge::Outline => (OUTLINE_PX, 0.0),
            SubtitleEdge::ThickOutline => (THICK_OUTLINE_PX, 0.0),
            SubtitleEdge::DropShadow => (0.0, SHADOW_PX),
            SubtitleEdge::OutlineShadow => (OUTLINE_PX, SHADOW_PX),
        };
        let opacity = match background {
            SubtitleBackground::Off => return CaptionEdges { outline, shadow, boxed: None },
            SubtitleBackground::Translucent => TRANSLUCENT_BOX_OPACITY,
            SubtitleBackground::Solid => 1.0,
        };
        let pad = (BOX_PAD_EM * CAPTION_FACE as f64 * scale as f64).round().max(outline);
        CaptionEdges { outline, shadow: 0.0, boxed: Some(CaptionBox { pad, opacity }) }
    }

    /// The style's `Shadow`: the drop shadow's fall, or under a box the box's padding past the outline.
    pub fn style_shadow(&self) -> f64 {
        match self.boxed {
            Some(b) => b.pad - self.outline,
            None => self.shadow,
        }
    }
}


/// The header's `PrimaryColour`/`SecondaryColour` value for `tone` (ASS `&HAABBGGRR`, opaque): white
/// for every tone that is not a colour, so today's header is byte for byte what it was.
pub fn primary_colour(tone: SubtitleTone) -> String {
    let [r, g, b] = tone.text_rgb8().unwrap_or([0xff, 0xff, 0xff]);
    format!("&H00{b:02X}{g:02X}{r:02X}")
}

impl TextStyle {
    /// The picks as the preferences hold them now.
    pub fn current() -> Self {
        Self {
            size: crate::route::subtitle_size(),
            position: crate::route::subtitle_position(),
            tone: header_tone(crate::player::subtitle_tone()),
            font: drawn_font(crate::route::subtitle_font(), system_face_letters()),
            edge: crate::route::subtitle_edge(),
            background: crate::route::subtitle_background(),
        }
    }

    pub fn scale(&self) -> f32 {
        size_scale(self.size)
    }

    /// A number that differs for every distinct set of picks, so a stored copy is stale exactly
    /// when the header it was built for no longer matches.
    pub fn generation(&self) -> u32 {
        ((((self.size.px() as u32 * SubtitlePosition::LADDER.len() as u32 + self.position.index() as u32)
            * SubtitleTone::LADDER.len() as u32
            + self.tone.index() as u32)
            * SubtitleFont::LADDER.len() as u32
            + self.font.index() as u32)
            * SubtitleEdge::LADDER.len() as u32
            + self.edge.index() as u32)
            * SubtitleBackground::LADDER.len() as u32
            + self.background.index() as u32
    }

    /// The outline, shadow and box the header's styles draw (and the style page's preview).
    pub fn edges(&self) -> CaptionEdges {
        CaptionEdges::of(self.edge, self.background, self.scale())
    }

    /// The `MarginV` of the bottom-aligned styles: [`bottom_margin_v`], except that a box never leaves
    /// the screen: at the lowest Positions its padding would reach past the bottom edge, so there the
    /// margin is the padding and the boxed caption stands on its box.
    pub fn bottom_margin_v(&self) -> u32 {
        let margin = bottom_margin_v(self.position);
        match self.edges().boxed {
            Some(b) => margin.max(b.pad.ceil() as u32),
            None => margin,
        }
    }

    /// The rows libass's box covers behind a bottom-aligned cue of `lines` lines with the HUD down, top and
    /// bottom in canvas px, or `None` without a box: the cue's line boxes (`(lines - 1)` pitches and one
    /// face height, `Fontsize`, up from `PlayResY - MarginV`) and the padding above and below
    /// (`ass_render_event`'s event rectangle, grown by `add_background`). Horizontally it reaches the
    /// padding past the widest line's advance on each side. The subtitle style page's preview draws it.
    pub fn box_rows(&self, lines: usize) -> Option<(f32, f32)> {
        let pad = self.edges().boxed?.pad;
        let bottom = SCR_H as f64 - f64::from(self.bottom_margin_v());
        let pitch = CAPTION_LINE_PITCH as f64 * self.scale() as f64;
        let height = lines.saturating_sub(1) as f64 * pitch + font_size_for(self.scale(), self.font);
        Some(((bottom - height - pad) as f32, (bottom + pad) as f32))
    }

    /// How much further than [`HudBand::lift_for`] a bottom-aligned caption rises while the HUD is up:
    /// a box reaches its padding below the last line box, so a boxed caption rises by that padding (less
    /// what [`Self::bottom_margin_v`] already raised it), and its box ends where an unboxed caption's line
    /// box would, clear of the control row. Nothing without a box.
    pub fn box_lift(&self) -> f32 {
        match self.edges().boxed {
            Some(b) => (b.pad - f64::from(self.bottom_margin_v() - bottom_margin_v(self.position))) as f32,
            None => 0.0,
        }
    }
}

/// The generation of the picks as the preferences hold them now (see [`TextStyle::generation`]).
pub fn generation() -> u32 {
    TextStyle::current().generation()
}

/// What `player_hud::caption_geometry_for` computes today: the viewer's scale, the y the caption
/// block's bottom is placed at, and the lowest y the block may reach.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TodayBaseline {
    pub scale: f32,
    pub baseline: f32,
    pub floor: f32,
}

/// Port of `player_hud::caption_geometry_for` (with `hud_up` and a zero-height block) for a given `scale`, `position` and HUD `band`.
pub fn today_baseline(position: SubtitlePosition, scale: f32, hud_up: bool, band: HudBand) -> TodayBaseline {
    let baseline = if hud_up {
        band.rest_limit(position) - band.rise_for(position)
    } else {
        SUB_BASE_Y - position_lift(position)
    };
    // with the HUD down a pick near the bottom edge may reach under the screen margin, down to its
    // own baseline
    let floor = if hud_up { band.ceil_y } else { CAPTION_FLOOR_Y.max(baseline) };
    TodayBaseline { scale, baseline, floor }
}

/// Where today's one-line caption puts the BASELINE of its glyphs (the row just under a flat-bottomed
/// capital such as "H"): `baseline` and `floor` above are the edges of the block, and the text is
/// drawn at `top + CAPTION_TEXT_INSET` with the baseline `ceil(ascender)` rows under that. This is
/// the number the libass look is held to (`ass::tests::synth`), 5 / 9 / 12 / 15 px above
/// [`TodayBaseline::baseline`] at the four sizes. A port of that draw: `draw_caption_block`
/// (appkit) takes its inset from [`CAPTION_TEXT_INSET`], and the ascent is
/// SDL_ttf's `ceil(hhea ascender)` as `gfx::text` documents it, not measured on a television.
pub fn today_ink_baseline(position: SubtitlePosition, scale: f32, hud_up: bool, band: HudBand) -> f32 {
    let lay = today_layout(1, scale, today_baseline(position, scale, hud_up, band).baseline);
    lay.top + CAPTION_TEXT_INSET + (INTER_BOLD_HHEA_ASCENT_EM * lay.face as f32).ceil()
}

/// Where today's caption block of `lines` lines is drawn: the face in px, the line pitch, and the
/// y of the first line's box.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TodayLayout {
    pub face: i32,
    pub pitch: f32,
    pub top: f32,
}

/// Port of `player_hud::caption_layout` for a block that fits (`lines <= CAPTION_ANCHOR_LINES`,
/// the only blocks the removed fit steps never touched): its bottom on `baseline`.
pub fn today_layout(lines: usize, scale: f32, baseline: f32) -> TodayLayout {
    let anchored = lines.min(CAPTION_ANCHOR_LINES) as f32;
    TodayLayout {
        face: (CAPTION_FACE * scale).round() as i32,
        pitch: CAPTION_LINE_PITCH * scale,
        top: baseline - anchored * CAPTION_LINE_PITCH * scale,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn be16(b: &[u8], at: usize) -> u32 {
        u16::from_be_bytes([b[at], b[at + 1]]) as u32
    }

    fn be32(b: &[u8], at: usize) -> usize {
        u32::from_be_bytes([b[at], b[at + 1], b[at + 2], b[at + 3]]) as usize
    }

    /// (unitsPerEm, usWinAscent, usWinDescent) read from an SFNT's `head` and `OS/2` tables.
    fn win_metrics(font: &[u8]) -> (u32, u32, u32) {
        let tables = be16(font, 4) as usize;
        let find = |tag: &[u8; 4]| {
            (0..tables)
                .map(|i| 12 + i * 16)
                .find(|&at| &font[at..at + 4] == tag)
                .map(|at| be32(font, at + 8))
                .unwrap_or_else(|| panic!("table {tag:?} missing"))
        };
        let head = find(b"head");
        let os2 = find(b"OS/2");
        (be16(font, head + 18), be16(font, os2 + 74), be16(font, os2 + 76))
    }

    #[test]
    fn inter_win_ratio() {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../pkg/appfont-bold.ttf");
        let font = std::fs::read(&path).expect("the shipped bold face");
        let hhea = {
            let tables = be16(&font, 4) as usize;
            let at = (0..tables).map(|i| 12 + i * 16).find(|&at| &font[at..at + 4] == b"hhea").expect("hhea");
            be16(&font, be32(&font, at + 8) + 4)
        };
        assert_eq!(hhea, 1984, "Inter Bold's hhea ascender changed");
        assert!((hhea as f32 / 2048.0 - INTER_BOLD_HHEA_ASCENT_EM).abs() < 1e-9);
        let (upem, ascent, descent) = win_metrics(&font);
        assert_eq!((upem, ascent, descent), (2048, 2269, 660), "Inter Bold's metrics changed");
        let ratio = (ascent + descent) as f64 / upem as f64;
        assert!((ratio - INTER_BOLD_WIN_EM).abs() < 1e-9, "{ratio} != {INTER_BOLD_WIN_EM}");
        assert_eq!(INTER_BOLD_WIN_ASCENT_EM, ascent as f64 / upem as f64);
        assert_eq!(INTER_BOLD_WIN_DESCENT_EM, descent as f64 / upem as f64);
    }

    #[test]
    fn font_size_gives_todays_em_and_pitch() {
        for size in SubtitleSize::LADDER {
            let scale = size_scale(size);
            let fs = font_size(scale);
            assert!((fs / INTER_BOLD_WIN_EM - 36.0 * scale as f64).abs() < 1e-6, "em at {scale}");
            assert!((fs + line_spacing(scale) - 48.0 * scale as f64).abs() < 1e-9, "pitch at {scale}");
        }
        assert!((font_size(1.0) - 51.5).abs() < 0.05, "plan §2.2 quotes about 51.5");
        assert!((line_spacing(1.0) + 3.5).abs() < 0.05, "plan §2.2 quotes about -3.5");
    }

    #[test]
    fn scales_and_lifts_are_todays() {
        let scales: Vec<f32> = SubtitleSize::LADDER.iter().map(|s| size_scale(*s)).collect();
        // the named sizes in px over the 36 px face: the old 0.78 and 1.8 to the nearest px
        assert_eq!(scales, [28.0 / 36.0, 1.0, 1.25, 1.5, 65.0 / 36.0]);
        let named = [SubtitlePosition::LOW, SubtitlePosition::MIDDLE, SubtitlePosition::HIGH];
        let lifts: Vec<f32> = named.iter().map(|p| position_lift(*p)).collect();
        assert_eq!(lifts, [0.0, 160.0, 320.0]);
        // The ladder runs from 10 px off the bottom edge (90 px under Low) to the old High.
        assert_eq!(position_lift(SubtitlePosition::LADDER[0]), -90.0);
        assert_eq!(position_lift(*SubtitlePosition::LADDER.last().unwrap()), 320.0);
        assert_eq!(SUB_BASE_Y, 980.0);
        assert_eq!(CAPSULE_BOTTOM_Y, 836.0);
    }

    /// `CLASSIC` is the constructor's value for today's control row, and today's three numbers.
    #[test]
    fn classic_band_is_todays_constants() {
        assert_eq!(HUD_CONTROLS_TOP_Y, 792.0);
        assert_eq!(HudBand::CLASSIC, HudBand::from_controls_top(HUD_CONTROLS_TOP_Y));
        assert_eq!(
            HudBand::CLASSIC,
            HudBand { ceil_y: 780.0, controls_top_y: 792.0, lift: 200.0, rise: [0.0; SubtitlePosition::RUNGS] }
        );
        let band = HudBand::from_controls_top(700.0);
        assert_eq!(band, HudBand { ceil_y: 688.0, controls_top_y: 700.0, lift: 292.0, rise: [0.0; SubtitlePosition::RUNGS] });
        assert_eq!(band.ceil_y, band.controls_top_y - CAPTION_INK_CLEARANCE);
        assert_eq!(band.lift, SUB_BASE_Y - band.ceil_y);
    }

    /// The rise a section asks of each Position: `max(0, P - (S - 12))`, so a Position that already clears
    /// the block takes none, and the safe-area clamp leaves a zero rise at zero.
    #[test]
    fn the_rise_clears_the_block_and_gives_way_by_position() {
        let band = HudBand::CLASSIC;
        // The rise of the three named rungs, Low / Middle / High.
        let rise = |top: f32| {
            let r = band.rise_to_clear(top);
            [SubtitlePosition::LOW, SubtitlePosition::MIDDLE, SubtitlePosition::HIGH].map(|p| r[p.index() as usize])
        };
        assert_eq!(band.rise_to_clear(1080.0), [0.0; SubtitlePosition::RUNGS], "no block");
        assert_eq!(rise(668.0), [124.0, 0.0, 0.0], "built-in Info: only Low is in the way");
        assert_eq!(rise(684.0), [108.0, 0.0, 0.0], "built-in Chapters");
        assert_eq!(rise(600.0), [192.0, 32.0, 0.0], "a taller block reaches Middle too");
        assert_eq!(rise(480.0), [312.0, 152.0, 0.0]);
        assert_eq!(rise(300.0), [492.0, 332.0, 172.0], "…and High");
        assert_eq!(band.with_rise(band.rise_to_clear(668.0)).rise_for(SubtitlePosition::LOW), 124.0);
        // A pick below Low stands at Low's limit, so it takes Low's rise.
        assert_eq!(band.rise_to_clear(668.0)[0], 124.0);
        assert_eq!(HudBand::clear_rise(0.0, 780.0, 1000.0), 0.0, "no rise stays none, whatever the block");
        assert_eq!(HudBand::clear_rise(124.0, 780.0, 144.0), 124.0, "a block that fits keeps its rise");
        assert_eq!(HudBand::clear_rise(592.0, 780.0, 259.2), 780.0 - CAPTION_SAFE_TOP_Y - 259.2, "top stops on the safe area");
        assert_eq!(CAPTION_SAFE_TOP_Y, 54.0);
    }

    #[test]
    fn wrap_margins_centre_the_wrap_width() {
        assert_eq!(side_margin(1.0), 580); // (1920 - 760) / 2
        assert_eq!(side_margin(1.25), 485); // (1920 - 950) / 2
        assert_eq!(side_margin(1.5), 390); // (1920 - 1140) / 2
        assert_eq!(side_margin(0.78), 664); // (1920 - 592.8) / 2 = 663.6
        for size in SubtitleSize::LADDER {
            let s = size_scale(size);
            assert!(wrap_width(s) <= CAPTION_MAX_W);
            assert!((2 * side_margin(s)) as f32 + wrap_width(s) - SCR_W < 1.0);
        }
        // Past 1440 px the cap, not the scale, decides.
        assert_eq!(wrap_width(3.0), CAPTION_MAX_W);
        assert_eq!(side_margin(3.0), 240);
    }

    #[test]
    fn bottom_anchor_follows_position() {
        // BOTTOM_GAP less INK_TRIM, plus the Position lift.
        assert_eq!(bottom_margin_v(SubtitlePosition::LOW), 97);
        assert_eq!(bottom_margin_v(SubtitlePosition::MIDDLE), 257);
        assert_eq!(bottom_margin_v(SubtitlePosition::HIGH), 417);
        assert_eq!(bottom_anchor_y(SubtitlePosition::LOW), SUB_BASE_Y + INK_TRIM);
        assert_eq!(bottom_anchor_y(SubtitlePosition::HIGH), 663.0);
    }

    #[test]
    fn today_baseline_is_the_old_geometry() {
        for position in SubtitlePosition::LADDER {
            let lift = position_lift(position);
            let down = today_baseline(position, 1.0, false, HudBand::CLASSIC);
            assert_eq!((down.baseline, down.floor), (980.0 - lift, 1026.0f32.max(980.0 - lift)));
            let up = today_baseline(position, 1.0, true, HudBand::CLASSIC);
            assert_eq!((up.baseline, up.floor), (780.0 - lift.max(0.0), 780.0));
            // From Low up the HUD moves the baseline by the same 200 px at every position; below
            // Low it moves it further, to the same ceiling Low lifts to.
            assert_eq!(down.baseline - up.baseline, HudBand::CLASSIC.lift_for(position));
            assert!(up.baseline <= HudBand::CLASSIC.ceil_y);
        }
    }

    /// A band that is not classic's moves the lifted baseline, floor and ink by exactly the
    /// band's difference, and leaves the HUD-down placement alone.
    #[test]
    fn a_non_classic_band_moves_the_lifted_caption_by_its_difference() {
        let band = HudBand::from_controls_top(700.0);
        let shift = HudBand::CLASSIC.controls_top_y - band.controls_top_y;
        assert_eq!(shift, 92.0);
        for position in SubtitlePosition::LADDER {
            for size in SubtitleSize::LADDER {
                let scale = size_scale(size);
                let classic_up = today_baseline(position, scale, true, HudBand::CLASSIC);
                let up = today_baseline(position, scale, true, band);
                assert_eq!(classic_up.baseline - up.baseline, shift, "{position:?} {size:?}");
                assert_eq!(classic_up.floor - up.floor, shift, "{position:?} {size:?}");
                // The ink row goes through the block's top, one more f32 subtraction.
                let ink = today_ink_baseline(position, scale, true, HudBand::CLASSIC)
                    - today_ink_baseline(position, scale, true, band);
                assert!((ink - shift).abs() < 1e-3, "{position:?} {size:?}: {ink} vs {shift}");
                assert_eq!(
                    today_baseline(position, scale, false, band),
                    today_baseline(position, scale, false, HudBand::CLASSIC),
                    "the HUD down ignores the band"
                );
            }
        }
        let down = today_baseline(SubtitlePosition::LOW, 1.0, false, band).baseline;
        let up = today_baseline(SubtitlePosition::LOW, 1.0, true, band).baseline;
        assert_eq!(down - up, band.lift);
    }

    #[test]
    fn today_ink_baseline_sits_under_the_block_top() {
        // 36 px face: line top 932, drawn at 936, baseline ceil(34.875) = 35 rows down.
        assert_eq!(today_ink_baseline(SubtitlePosition::LOW, 1.0, false, HudBand::CLASSIC), 971.0);
        assert_eq!(today_ink_baseline(SubtitlePosition::LOW, 1.0, true, HudBand::CLASSIC), 771.0);
        assert_eq!(today_ink_baseline(SubtitlePosition::HIGH, 1.0, false, HudBand::CLASSIC), 651.0);
        // 28 / 45 / 54 px faces, pitch 37.44 / 60 / 72.
        assert!((today_ink_baseline(SubtitlePosition::LOW, 0.78, false, HudBand::CLASSIC) - 974.56).abs() < 1e-3);
        assert_eq!(today_ink_baseline(SubtitlePosition::LOW, 1.25, false, HudBand::CLASSIC), 968.0);
        assert_eq!(today_ink_baseline(SubtitlePosition::LOW, 1.5, false, HudBand::CLASSIC), 965.0);
    }

    #[test]
    fn today_layout_anchors_at_three_lines() {
        let lay = today_layout(1, 1.0, SUB_BASE_Y);
        assert_eq!((lay.face, lay.pitch, lay.top), (36, 48.0, 932.0));
        assert_eq!(today_layout(3, 1.0, SUB_BASE_Y).top, CAPSULE_BOTTOM_Y);
        assert_eq!(today_layout(6, 1.0, SUB_BASE_Y).top, CAPSULE_BOTTOM_Y, "taller blocks keep the 3-line top");
        assert_eq!(today_layout(2, 1.5, SUB_BASE_Y).face, 54);
    }

    /// The header carries a COLOUR pick and nothing else of the tone: the greys dim at draw time,
    /// so switching among them must not restyle (and so re-synthesize) a track, while a colour must.
    #[test]
    fn the_header_tone_is_the_colour_pick_and_white_for_every_grey() {
        assert_eq!(header_tone(SubtitleTone::Yellow), SubtitleTone::Yellow);
        for tone in SubtitleTone::LADDER.into_iter().filter(|t| t.text_rgb8().is_none()) {
            assert_eq!(header_tone(tone), SubtitleTone::White, "{tone:?}");
        }
        assert_eq!(primary_colour(SubtitleTone::White), "&H00FFFFFF");
        assert_eq!(primary_colour(SubtitleTone::Charcoal), "&H00FFFFFF");
        assert_eq!(primary_colour(SubtitleTone::Yellow), "&H001AE6FF");
        let at = |tone| TextStyle { tone: header_tone(tone), ..TextStyle::default() }.generation();
        assert_eq!(at(SubtitleTone::Silver), at(SubtitleTone::White));
        assert_ne!(at(SubtitleTone::Yellow), at(SubtitleTone::White));
    }

    /// `current()` reads the live pick: the next lazy restyle of a text track sees the colour.
    #[test]
    fn current_reads_the_live_colour_pick() {
        let _g = plx_base::testlock::serial();
        let before = crate::player::subtitle_tone();
        crate::player::restore_subtitle_tone(SubtitleTone::Yellow);
        assert_eq!(TextStyle::current().tone, SubtitleTone::Yellow);
        let yellow = generation();
        crate::player::restore_subtitle_tone(SubtitleTone::Grey);
        assert_eq!(TextStyle::current().tone, SubtitleTone::White, "a grey is not the header's business");
        assert_ne!(generation(), yellow, "a stored header built for yellow is stale after the pick moves");
        crate::player::restore_subtitle_tone(before);
    }

    /// **LG Display where the set's file was not read is styled as Inter** (PR #1650 review). libass falls back to
    /// the family "Inter" when a style names a face it was handed no file for, so a header naming LG Display's
    /// family, its regular weight and its em drew Inter Regular about 16% smaller than the Inter Bold a pick of Inter
    /// draws, and than the style page's sample, which draws Inter Bold then.
    #[test]
    fn lg_display_without_the_sets_file_is_styled_as_inter() {
        let _g = plx_base::testlock::serial();
        assert_eq!(system_face_letters(), None, "premise: a host has read no television face");
        let before = crate::route::subtitle_font();
        crate::route::restore_subtitle_font(SubtitleFont::LgDisplay);
        let style = TextStyle::current();
        crate::route::restore_subtitle_font(before);
        assert_eq!(style.font, SubtitleFont::Inter, "the header, the line spacing and the faces handed libass are Inter's");
        let read = Some(Drawn { scripts: 0, cjk: false });
        assert_eq!(drawn_font(SubtitleFont::LgDisplay, read), SubtitleFont::LgDisplay, "read at boot: the set's own face");
        assert_eq!(drawn_font(SubtitleFont::Arimo, None), SubtitleFont::Arimo, "a face the package ships is always there");
    }

    #[test]
    fn generation_tells_every_pair_apart() {
        let mut seen = std::collections::BTreeSet::new();
        for size in SubtitleSize::LADDER {
            for position in SubtitlePosition::LADDER {
                assert!(seen.insert(TextStyle { size, position, ..TextStyle::default() }.generation()), "{size:?} {position:?}");
            }
        }
        assert_eq!(seen.len(), SubtitleSize::LADDER.len() * SubtitlePosition::RUNGS);
        for tone in [SubtitleTone::White, SubtitleTone::Yellow] {
            for size in SubtitleSize::LADDER {
                for position in SubtitlePosition::LADDER {
                    seen.insert(TextStyle { size, position, tone, ..TextStyle::default() }.generation());
                }
            }
        }
        assert_eq!(seen.len(), 2 * SubtitleSize::LADDER.len() * SubtitlePosition::RUNGS, "the colour pick is part of the generation");
        assert_eq!(TextStyle::default().generation(), TextStyle { size: SubtitleSize::Medium, position: SubtitlePosition::LOW, ..TextStyle::default() }.generation());
        let fonts: std::collections::HashSet<u32> = plx_plex::plex::session::SubtitleFont::LADDER
            .into_iter()
            .map(|font| TextStyle { font, ..TextStyle::default() }.generation())
            .collect();
        assert_eq!(fonts.len(), plx_plex::plex::session::SubtitleFont::LADDER.len(), "the font pick is part of the generation");
        let looks: std::collections::HashSet<u32> = SubtitleEdge::LADDER
            .into_iter()
            .flat_map(|edge| SubtitleBackground::LADDER.into_iter().map(move |background| (edge, background)))
            .map(|(edge, background)| TextStyle { edge, background, ..TextStyle::default() }.generation())
            .collect();
        assert_eq!(looks.len(), SubtitleEdge::LADDER.len() * SubtitleBackground::LADDER.len(), "the edge and background picks are part of the generation");
    }

    /// **The Edge and Background table** (#657): each edge's outline and shadow, and under a box the
    /// shadow given up to the box's padding (libass's `BorderStyle=4`), which grows with the size pick
    /// and is never less than the outline.
    #[test]
    fn edges_are_the_pick_table() {
        use SubtitleBackground as B;
        use SubtitleEdge as E;
        let of = |edge, background| CaptionEdges::of(edge, background, 1.0);
        let open = |outline, shadow| CaptionEdges { outline, shadow, boxed: None };
        assert_eq!(of(E::None, B::Off), open(0.0, 0.0));
        assert_eq!(of(E::Outline, B::Off), open(2.0, 0.0), "the default is every earlier build's outline");
        assert_eq!(of(E::ThickOutline, B::Off), open(4.0, 0.0));
        assert_eq!(of(E::DropShadow, B::Off), open(0.0, 3.0));
        assert_eq!(of(E::OutlineShadow, B::Off), open(2.0, 3.0));
        let translucent = CaptionBox { pad: 9.0, opacity: 0.6 };
        for (edge, outline) in [(E::None, 0.0), (E::Outline, 2.0), (E::ThickOutline, 4.0), (E::DropShadow, 0.0), (E::OutlineShadow, 2.0)] {
            let edges = of(edge, B::Translucent);
            assert_eq!(edges, CaptionEdges { outline, shadow: 0.0, boxed: Some(translucent) }, "{edge:?}: the box takes the shadow");
            assert_eq!(edges.style_shadow(), 9.0 - outline, "{edge:?}: libass pads the box by Outline + Shadow");
            assert_eq!(of(edge, B::Solid).boxed, Some(CaptionBox { pad: 9.0, opacity: 1.0 }));
        }
        assert_eq!(of(E::DropShadow, B::Off).style_shadow(), 3.0);
        let huge = CaptionEdges::of(E::Outline, B::Solid, size_scale(SubtitleSize::ExtraLarge));
        assert_eq!(huge.boxed.map(|b| b.pad), Some(14.0), "the padding grows with the size pick, to the whole px (13.5)");
    }

    /// A box never reaches past the bottom edge (at the lowest Positions the margin is its padding), and
    /// with the HUD up a boxed caption rises by the padding the margin left, so the box ends where an
    /// unboxed caption's line box would: the lifted ground of both is the same.
    #[test]
    fn a_box_stays_on_screen_and_rises_clear_of_the_controls() {
        let lowest = SubtitlePosition::LADDER[0];
        for size in SubtitleSize::LADDER {
            for position in [lowest, SubtitlePosition::LOW, SubtitlePosition::HIGH] {
                let open = TextStyle { size, position, ..TextStyle::default() };
                assert_eq!((open.bottom_margin_v(), open.box_lift()), (bottom_margin_v(position), 0.0), "no box changes nothing");
                for background in [SubtitleBackground::Translucent, SubtitleBackground::Solid] {
                    let boxed = TextStyle { background, ..open };
                    let pad = boxed.edges().boxed.expect("a box").pad;
                    let line_bottom = SCR_H as f64 - boxed.bottom_margin_v() as f64;
                    assert!(line_bottom + pad <= SCR_H as f64, "{size:?} {position:?}: the box ends on screen");
                    let lifted_box = line_bottom + pad - (HudBand::CLASSIC.lift_for(position) + boxed.box_lift()) as f64;
                    let lifted_line = bottom_anchor_y(position) as f64 - HudBand::CLASSIC.lift_for(position) as f64;
                    assert!((lifted_box - lifted_line).abs() < 1e-4, "{size:?} {position:?}: {lifted_box} vs {lifted_line}");
                }
            }
        }
        let huge = TextStyle { size: SubtitleSize::ExtraLarge, position: lowest, background: SubtitleBackground::Solid, ..TextStyle::default() };
        assert_eq!((bottom_margin_v(lowest), huge.bottom_margin_v()), (7, 14), "14 px of padding needs a 14 px margin");
        assert_eq!(huge.box_lift(), 14.0 - 7.0);
    }

    /// The box's rows are libass's: one face height per cue plus a pitch per further line, padded, from
    /// the line box's bottom at `PlayResY - MarginV`.
    #[test]
    fn the_box_rows_are_the_line_boxes_and_the_padding() {
        assert_eq!(TextStyle::default().box_rows(2), None);
        let boxed = TextStyle { background: SubtitleBackground::Solid, ..TextStyle::default() };
        let (top, bottom) = boxed.box_rows(1).expect("a box");
        assert_eq!(bottom, 1080.0 - 97.0 + 9.0);
        assert!((top - (983.0 - font_size(1.0) as f32 - 9.0)).abs() < 1e-3, "{top}");
        let (top2, bottom2) = boxed.box_rows(2).expect("a box");
        assert_eq!(bottom2, bottom);
        assert!((top - top2 - CAPTION_LINE_PITCH).abs() < 1e-3, "a second line adds one pitch");
    }

    /// Each face's baseline stands its own win descent above the line box's bottom, as libass sets it:
    /// Inter's is the reference, Arimo's (797/2048 at a larger em) stands about 3 px higher at Medium,
    /// LG Display's (220/1000) about 3.5 px lower, and the difference grows with the size (#657).
    #[test]
    fn each_face_stands_at_its_own_height_in_the_line_box() {
        use plx_plex::plex::session::SubtitleFont;
        assert_eq!(baseline_rise(1.0, SubtitleFont::Inter), 0.0);
        let arimo = baseline_rise(1.0, SubtitleFont::Arimo);
        let lg = baseline_rise(1.0, SubtitleFont::LgDisplay);
        assert!((arimo - 3.2).abs() < 0.1, "Arimo stands higher: {arimo}");
        assert!((lg + 3.5).abs() < 0.1, "LG Display stands lower: {lg}");
        assert!((baseline_rise(1.8, SubtitleFont::Arimo) - 1.8 * arimo).abs() < 1e-3, "it scales with the size");
    }

    /// The metrics each shipped alternative face is sized by are the ones its file carries.
    #[test]
    fn subtitle_face_metrics_match_the_shipped_files() {
        fn u16_at(b: &[u8], at: usize) -> u32 { u32::from(u16::from_be_bytes([b[at], b[at + 1]])) }
        fn table(b: &[u8], tag: &[u8; 4]) -> usize {
            let n = u16_at(b, 4) as usize;
            (0..n).map(|i| 12 + 16 * i).find(|&r| &b[r..r + 4] == tag)
                .map(|r| u32::from_be_bytes([b[r + 8], b[r + 9], b[r + 10], b[r + 11]]) as usize)
                .expect("table")
        }
        let pkg = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../pkg");
        for font in plx_plex::plex::session::SubtitleFont::LADDER {
            let face = FontFace::of(font);
            let FaceFiles::Bundled(files) = face.files else { continue };
            let b = std::fs::read(pkg.join(files[0])).expect("a shipped subtitle face");
            let upm = u16_at(&b, table(&b, b"head") + 18) as f64;
            let os2 = table(&b, b"OS/2");
            let win = (u16_at(&b, os2 + 74) + u16_at(&b, os2 + 76)) as f64 / upm;
            let descent = u16_at(&b, os2 + 76) as f64 / upm;
            assert!((descent - face.win_descent_em).abs() < 1e-9, "{font:?} win descent {descent} vs {}", face.win_descent_em);
            let cap = u16_at(&b, os2 + 88) as f64 / upm;
            assert!((win - face.win_em).abs() < 1e-9, "{font:?} win {win} vs {}", face.win_em);
            assert!((cap - face.cap_em).abs() < 1e-9, "{font:?} cap {cap} vs {}", face.cap_em);
        }
    }

    /// The language groups are the fallback manifest's: its Noto faces in order with their languages,
    /// its `cjk` bucket and its `uncovered` languages, so a face cut for a new script cannot go unsaid.
    #[test]
    fn letters_match_the_fallback_manifest() {
        let manifest: serde_json::Value =
            serde_json::from_str(include_str!("../../../../pkg/fonts/subs/manifest.json")).expect("the manifest parses");
        let strings = |v: &serde_json::Value| -> Vec<String> {
            v.as_array().expect("a list").iter().map(|s| s.as_str().expect("a string").to_string()).collect()
        };
        let faces: Vec<(String, Vec<String>)> = manifest["faces"]
            .as_array()
            .expect("faces")
            .iter()
            .map(|f| (f["script"].as_str().expect("a script").to_string(), strings(&f["languages"])))
            .collect();
        let ours: Vec<(String, Vec<String>)> =
            SCRIPT_LANGUAGES.iter().map(|(s, l, _)| (s.to_string(), l.iter().map(|l| l.to_string()).collect())).collect();
        assert_eq!(ours, faces);
        let mut cjk: Vec<String> = strings(&manifest["buckets"]["cjk"]).iter().map(|c| c.split('-').next().unwrap().to_string()).collect();
        cjk.dedup();
        assert_eq!(cjk, CJK_LANGUAGES);
        let uncovered: Vec<String> = manifest["uncovered"].as_array().unwrap().iter().flat_map(|u| strings(&u["languages"])).collect();
        assert_eq!(uncovered, UNCOVERED_LANGUAGES);
        for code in strings(&manifest["buckets"]["inter"]) {
            assert_eq!(letters_of(&code), Some(Letters::Inter), "{code}");
        }
        // a stream's ISO 639-2 tag, an account's regional one, an unknown one
        let arabic = SCRIPT_LANGUAGES.iter().position(|(s, ..)| *s == "Arabic");
        assert_eq!(letters_of("ara"), arabic.map(Letters::Script));
        assert_eq!(letters_of("jpn"), Some(Letters::Cjk));
        assert_eq!(letters_of("zh-TW"), Some(Letters::Cjk));
        assert_eq!(letters_of("pt-BR"), Some(Letters::Inter));
        assert_eq!((letters_of(""), letters_of("und"), letters_of("ii")), (None, None, None));
    }

    /// What each shipped face draws, read from its file's cmap: every language of the `inter` bucket
    /// by its native name, then the probe the television's face is read with at boot
    /// ([`Drawn::of_coverage`]) gives each shipped face's table. Each script's common letters are
    /// also drawn by its own Noto face, so the probe never calls a script missing that a face cut for
    /// it draws. The television's face is unread on a host, so nothing is said of it.
    #[test]
    fn each_shipped_face_draws_the_letters_its_table_says() {
        use plx_plex::plex::session::SubtitleFont;
        let manifest: serde_json::Value =
            serde_json::from_str(include_str!("../../../../pkg/fonts/subs/manifest.json")).expect("the manifest parses");
        let pkg = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../pkg");
        for font in SubtitleFont::LADDER {
            let face = FontFace::of(font);
            let read;
            let coverage = match face.files {
                FaceFiles::Builtin => plx_base::fontcov::shipped("appfont-bold.ttf").as_ref().expect("Inter Bold"),
                FaceFiles::Bundled(files) => {
                    read = plx_base::fontcov::of_file(&pkg.join(files[0])).expect("a shipped face");
                    &read
                }
                FaceFiles::System(_) => {
                    assert_eq!(face.letters(None), None, "unread: nothing known");
                    let read = Drawn::named(&["Thai"], true);
                    assert_eq!(face.letters(Some(read)), Some(read), "the reading it is handed");
                    continue;
                }
            };
            for code in manifest["buckets"]["inter"].as_array().unwrap().iter().map(|c| c.as_str().unwrap()) {
                let name = plx_plex::plex::languages::label(code);
                assert!(name.chars().all(|c| c.is_whitespace() || coverage.contains(c as u32)), "{font:?} lacks a letter of {code}'s name {name:?}");
            }
            assert_eq!(face.letters(None), Some(Drawn::of_coverage(coverage)), "{font:?}");
        }
        for (i, f) in manifest["faces"].as_array().unwrap().iter().enumerate() {
            let noto = plx_base::fontcov::of_file(&pkg.join("fonts/subs").join(f["file"].as_str().unwrap())).expect("a Noto face");
            assert!(Drawn::of_coverage(&noto).draws(Letters::Script(i)), "{} lacks its own common letters", SCRIPT_LANGUAGES[i].0);
        }
        assert!(falls_back(SubtitleFont::Arimo, "ara", None) && !falls_back(SubtitleFont::Arimo, "heb", None));
        assert!(falls_back(SubtitleFont::Inter, "jpn", None) && !falls_back(SubtitleFont::Inter, "fin", None));
        assert!(!falls_back(SubtitleFont::LgDisplay, "ara", None), "the television's face, unread, is not claimed");
        let thai = Some(Drawn::named(&["Thai"], false));
        assert!(falls_back(SubtitleFont::LgDisplay, "ara", thai) && !falls_back(SubtitleFont::LgDisplay, "tha", thai), "read: what it draws");
        assert!(!falls_back(SubtitleFont::Inter, "", None), "no language, nothing to say");
    }

    /// Every face draws Inter's cap height at a size, and the line pitch is the same for every face.
    #[test]
    fn every_face_keeps_the_cap_height_and_the_pitch() {
        for font in plx_plex::plex::session::SubtitleFont::LADDER {
            let face = FontFace::of(font);
            for scale in [0.78f32, 1.0, 1.8] {
                let fs = font_size_for(scale, font);
                let cap_px = fs / face.win_em * face.cap_em;
                assert!((cap_px - CAPTION_FACE as f64 * scale as f64 * INTER_CAP_EM).abs() < 1e-6, "{font:?} at {scale}");
                assert!((fs + line_spacing_for(scale, font) - CAPTION_LINE_PITCH as f64 * scale as f64).abs() < 1e-9);
            }
        }
        assert_eq!(font_size_for(1.0, plx_plex::plex::session::SubtitleFont::Inter), font_size(1.0), "Inter is unchanged");
    }
}
