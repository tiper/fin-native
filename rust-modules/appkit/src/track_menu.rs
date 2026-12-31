//! In-player modal track menu: audio + subtitle pickers over the video, rendered on the reusable
//! animated `TableView` (Apple-TV "settings" look — a sliding pill selection, section header with
//! a codec accessory, per-row badges, a leading checkmark on the active track). app.rs routes
//! D-pad/OK/BACK here while the menu is open; LEFT/RIGHT switch between the Audio and Subtitles
//! panels on a root (on the Subtitles tab LEFT pops a sub-page and RIGHT on a Nav row enters it;
//! BACK pops a sub-page before it dismisses). The selection commit (native audio switch / server transcode / burn) is unchanged
//! from the previous procedural version — only the presentation moved onto the table.
//!
//! **The Subtitles panel is grouped, not one flat list** (plan `subtitle-menu-capsule` §3,
//! `/tmp/dsplayer/player.html:1104-1162`): Off, Forced only and every single-track "yours"
//! language sit under one "Subtitles" header; a "yours" language with several tracks gets its own
//! section (header = language, `accessory("N tracks")`), ranked full < SDH < forced < commentary;
//! everything else is
//! ONE "Other languages" row (a drill-in to [`TrackPage::OtherLanguages`], one row per language
//! A-Z; a multi-track language there drills in again to [`TrackPage::Language`], its tracks
//! ranked); and a headerless section holds Timing and Style. That
//! grouping is a pure DATA model, `metadata::sub_layout` (host-tested without a
//! `PlaybackSession`/`MetadataView` fixture); `appkit::track_rows` turns it into the
//! page's rows (the same builders Detail's Audio & Subtitles pages use), this module builds the facts of the playback
//! they read and answers focus/OK by the focused row's [`TrackRow`] identity. "Yours" is
//! the pref language (if the play resolved under one), the playing audio's language, and the
//! current subtitle's own language, in that order (`route::cur_sub_pref_lang`, carried in by
//! `screens::player::overlay`).
//!
//! **Both tabs are keyed declarative forms** (`ui::form`, `docs/player-submenus.md`): each row is
//! declared once with its semantic [`TrackRow`] identity, a stable [`RowKey`] (a family base plus
//! the track's index in the playing item's list, which is fixed for the item's lifetime, never the
//! list position), its kind and its [`Row`]. The focus layer's element is the row's key, so a row
//! added above another (a subtitle offered mid-play, the enhancement pair returning) moves no key,
//! and a rebuild restores the viewer's row by id.
//!
//! **Timing** is a single value row that reads out the current offset (no chevron: it is a
//! hand-off, not a page); OK on it does not step anything here — it returns
//! [`TrackOk::OpenTiming`], which `screens::player::overlay`'s `activate` turns into a hand-off: it
//! dismisses this panel and presents the Timing capsule overlay (`OverlayKind::Timing`,
//! `appkit::timing_capsule`) in its place. The row is dim and inert while no subtitle is drawn
//! (Off, or Forced only with no forced track to show; OK there neither opens the capsule nor
//! closes the panel), and Timing together with Style is omitted
//! during an ordinary transcode, which burns captions into the picture where no client-side offset
//! or style can reach. That omission now holds only while no subtitle is on: once the server draws
//! the selected subtitle ([`plx_media::route::subtitle_presenter`] says `ServerBurn`: a remux that
//! cannot carry an embedded track, this app's own audio-enhancement burn, a quality-limited
//! re-encode), both rows stay visible — dim, inert, with a one-line reason (`Row::note`) saying
//! why the server is drawing it — rather than being found simply gone. An external sidecar over a
//! remux is drawn by the app (`ClientOverRemux`), so there both rows are live with no reason.
//!
//! **Forced only is a MODE row, not a track** (FO, `docs/playback-settings.md`). It sits right after Off
//! wherever Off is, whether or not the item carries a forced track, and holds exactly one checkmark
//! with the tracks and Off: while the mode holds, the forced track it draws is NOT also checked on
//! its own row, and Off is not checked. Its value is the language of what it draws (else the playing
//! audio's), bounded (`sub_layout::forced_only_readout`) so a long name never clips the row's own
//! words. OK commits [`TrackCommit::SubtitleForcedOnly`]: the forced track for the audio that plays
//! ([`plx_media::route::forced_only_pick`], with the container's track names) or nothing; for audio
//! that names no language it matches in the language the session fell back to
//! ([`plx_media::route::forced_only_lang`]), as the resolve does. OK on the row that is already the
//! mode recommits what is on screen and writes nothing.
//!
//! **A pick is the show's memory, and the menu says when the route cannot honour it.** An explicit
//! pick in either tab commits its descriptor with the track ([`TrackCommit`]'s `memo`), which the
//! app's `commit_track` hands to `route::commit_audio_pick`, and for the two subtitle arms to
//! `route::commit_subtitle_and_sidecar` / `commit_forced_only_and_sidecar` (the pick commit plus its
//! sidecar select or deselect); the `*_pick` commits write a natively or in-place applied pick to
//! the show's track memory at once, a pick that rides a server rebuild when its claim is accepted
//! (and not when the server refuses it, #1522), and the next episode's plan reads it back. When the memory chose a subtitle for this play and the route can show none of it (a copy
//! remux the app cannot draw), Off is on screen, so the first group closes with one inert
//! reason ([`track_rows::SubtitleRoute::withheld`], `route::cur_subtitle_withheld`), absent everywhere else.
//!
//! **Style is a drill-in, and the Subtitles tab is a page stack** (`docs/player-submenus.md`). The
//! Style row is a [`RowKind::Nav`] onto [`TrackPage::Style`], whose field rows ([`StyleField::ALL`])
//! each read out their current value and push a picker page ([`TrackPage::Picker`]) of
//! [`RowKind::Choice`] rows with the current rung checked: the named sizes, the three named positions,
//! the colours, the fonts, the edges and the backgrounds. A size or position set on Settings' subtitle style page that is none of
//! the named ones is one more rung, its px, checked. Under them the Style editor row (a
//! [`RowKind::Button`], [`TrackOk::OpenStyle`]) hands the viewer to that page, for a value between the
//! rungs and the aspect-ratio previews. A push remembers the opener's id and the
//! scroll ([`page_stack::Saved`]); a pop ([`TrackMenuState::pop`], LEFT or BACK, or a click on the title band,
//! whose pointer-only stop is [`TITLE_KEY`]) restores both, so focus returns to the row that opened
//! the page by id. OK or RIGHT on a Nav row pushes ([`TrackMenuState::on_right`]); LEFT on the root
//! is still the tab switch and BACK on the root dismisses. Every page opens on an explicit id
//! (a [`Page`]'s `initial`, [`TrackCore::build_page`]). A picker pick commits live and leaves the panel and page
//! open ([`TrackOk::Commit`]'s `keep_open`), so a run of picks is felt at once.
//!
//! **What Style can reach depends on the active renderer** ([`SubRenderer`]): only the client's
//! plain-text caption follows every style row but Color, so under an image (PGS/VobSub) or native ASS/SSA
//! subtitle those rows are dim, focusable and inert, with a separate note each. Color stays
//! pickable under every renderer: a gray tints any of them (the bitmap tint,
//! `player_hud::subtitle_tint`); Yellow is the colour of a synthesized text header and of the
//! client's own drawn text, and in an authored ASS/SSA script it replaces the pure-white primary of
//! every style that has one (`plx_media::player::ass_ink`). Whether the pick's colours reach the
//! active subtitle is ONE media fact, `plx_media::player::subtitle_takes_colour` (a picture: never;
//! text: always; ASS/SSA: when the header that reaches libass has a white-primary style), a pure read of
//! the session (the header's half is a value of its readout that the app delivers once a tick,
//! `player::deliver_subtitle_ink`: the menu reads no subtitle registry), taken into
//! [`SubSig`] and [`TrackMenuState::takes_colour`]. Where it is false the Color picker shows the Yellow
//! rung DISABLED (the shared disabled row: dim, focusable, inert; the grays stay live), with the reason
//! as the page's note and on the Style page ("gray only dims"), and a stored Yellow pick stays the
//! checked rung and the saved preference: the menu never rewrites the pick. Size and Position are
//! persisted by `route::select_subtitle_size` / `select_subtitle_position` and Color by
//! `player::set_subtitle_tone`: all three are one call into the one write door (`route::choose`,
//! `How::Optimistic`: live value first, the durable write second, never republished).
//!
//! **A sub-page never outlives the root it was built on.** The root's [`SubSig`] — subs
//! fingerprint, active index, renderer kind, transcoding, presenter and enhancement route — is
//! stored when the root is built and compared on every live poll; a mismatch refreshes the root in
//! place, and a sub-page in place too — it pops straight to the root only when its availability no
//! longer holds (the renderer, or whether Style is shown / locked). The replay canon
//! ([`TrackMenuState::canon`]) carries the tab, the page path with each return key, and the
//! selected key.
//!
//! **The Other languages flow** is data-driven by [`TrackMenuState::other`] (one `OtherLang` per
//! language, from the same `sub_layout` answer as the root), so a page lists exactly what its
//! opener promised. A language is identified by the Plex stream id of its first track in the item's
//! FULL list ([`LangId`], carried by [`TrackRow::OpenLang`] and [`TrackPage::Language`]), never a
//! list position, so tracks leaving or arriving cannot relabel an open page. A track pick on any
//! page commits and dismisses like a root pick. A page whose listing is gone (the language left the
//! offered list) pops to the root ([`TrackMenuState::pages_hold`]); a language page that drops to a
//! single track stays open, and popping it lands on that track's direct row.
use plx_data::metadata;
use plx_data::metadata::sub_layout::{self, LangId, OtherLang, RowTarget, SubModel, SubRow};
use plx_plex::plex::session::{SubtitleBackground, SubtitleEdge, SubtitleFont, SubtitlePosition, SubtitleSize, SubtitleTone};
use plx_ui::a11y::{A11y, A11yPath};
use plx_ui::geom::IndexElem;
use plx_machine::machine::{Canon, GroupId};
use plx_ui::form::{Form, FormId, FormSection, FormTable, RowKey, RowKind};
use plx_ui::menu::{Class, Event, Host, Menu, Motion, Out, Page, Shade, Stack, State};
use crate::track_rows::{self, AudioMark, AudioRoute, Dsp, SubState, SubtitleRoute, TrackCx, TrackPageOf};
use plx_ui::page_stack::{popover_a11y, popover_a11y_elems, TITLE_KEY};
use plx_ui::table::{Badge, Row};
use plx_ui::table_screen::BAND_BASE;
use plx_ui::Rect;
use std::os::raw::c_int;


/// **What a focusable row of either tab IS** — the identity the [`FormTable`] resolves a press, a
/// focus move and a rebuild's landing by, never a position. The Audio tab's track rows, the two Plex
/// Pass DSP toggles and the Subtitles tab's rows (root, Style page and pickers) share one alphabet
/// so one [`FormTable`] serves every page. The non-selectable footnotes under the DSP pair and under
/// Style are inert slots ([`FormSection::note`]) and have no identity at all.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TrackRow {
    /// An Audio-tab track row — the index into the playing item's audio list
    /// ([`plx_data::metadata::PlayingItem::audio`]).
    Audio(usize),
    /// The Boost dialog toggle row (issue #266) — present whenever [`TrackMenuState::enhance_shown`]
    /// is `Some` (offered) OR [`TrackMenuState::enhance_disabled`] is (dim, with a reason),
    /// immediately after the last [`Self::Audio`].
    Boost,
    /// The Normalize loudness toggle row (issue #266), immediately after [`Self::Boost`].
    Loudness,
    /// The Subtitles tab's Off row.
    SubOff,
    /// The Subtitles tab's Forced only row, directly after Off: the third remembered state
    /// (Off, a track, or the forced track in the playing audio's language). It is offered wherever
    /// Off is, with or without a forced track on this item.
    SubForcedOnly,
    /// A Subtitles-tab track row — the index into the playing item's subs list.
    Sub(usize),
    /// The Timing row (hands off to the Timing capsule).
    Timing,
    /// The Style drill-in on the Subtitles root ([`TrackPage::Style`]).
    Style,
    /// The Other languages drill-in on the Subtitles root ([`TrackPage::OtherLanguages`]).
    OpenOther,
    /// Other languages page: a multi-track language's drill-in ([`TrackPage::Language`]). Carries
    /// the language's identity — the stream id of its first track in the item's FULL list
    /// ([`LangId`]) — so it stays that language when tracks leave, arrive or the offered subset
    /// changes; the id's slot only picks the row's focus key.
    OpenLang(LangId),
    /// Style page: the drill-in to one field's picker ([`TrackPage::Picker`]); reads out the
    /// field's current value.
    OpenField(StyleField),
    /// Style page: the Style editor button, under the fields: opens Settings' subtitle style page
    /// ([`TrackOk::OpenStyle`]).
    StyleEditor,
    /// A picker page's choice: the field and the rung's index on that field's ladder
    /// ([`StyleField::rungs`]); one past the last is the current value when it is none of the rungs.
    Choice(StyleField, usize),
    /// The Search for subtitles drill-in on the Subtitles root ([`TrackPage::Search`]). Present only
    /// when the host offers a search ([`TrackMenuState::set_search`]).
    OpenSearch,
    /// The Search page's language row: reads out the language searched, opens
    /// [`TrackPage::SearchLanguage`].
    SearchLang,
    /// The Search page's retry row, present only after a TRANSPORT failure (a refusal is not
    /// retried — a 403 retried is a 403).
    SearchRetry,
    /// A result row: the index into the hits of the generation on screen. **The one place this
    /// alphabet carries a position**: a hit has no identity of its own beyond its index — its key is
    /// ephemeral server state, re-minted per search — and the whole list is replaced at once when the
    /// generation moves, never reordered under the cursor.
    SearchHit(usize),
    /// A language on the search's language page: the index into [`search_languages`].
    LangChoice(usize),
}

impl From<RowTarget> for TrackRow {
    fn from(t: RowTarget) -> Self {
        match t {
            RowTarget::Off => TrackRow::SubOff,
            RowTarget::ForcedOnly => TrackRow::SubForcedOnly,
            RowTarget::Sub(i) => TrackRow::Sub(i),
            RowTarget::Timing => TrackRow::Timing,
            RowTarget::Style => TrackRow::Style,
            RowTarget::Other => TrackRow::OpenOther,
        }
    }
}

/// The seated profile's caption preferences the Style page reads out, as the player screen hands them
/// over ([`TrackMenuState::new_with_preferences`]); the colour is the player's own
/// (`plx_media::player::subtitle_tone`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct StylePrefs {
    pub size: SubtitleSize,
    pub position: SubtitlePosition,
    pub font: SubtitleFont,
    pub edge: SubtitleEdge,
    pub background: SubtitleBackground,
}

/// One caption style field: the Style page lists one drill-in per field, and each opens a picker
/// page of that field's ladder with the current rung checked.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StyleField {
    Size,
    Position,
    Color,
    Font,
    Edge,
    Background,
}

impl StyleField {
    pub const ALL: [StyleField; 6] =
        [StyleField::Size, StyleField::Position, StyleField::Color, StyleField::Font, StyleField::Edge, StyleField::Background];

    fn ordinal(self) -> u32 {
        self as u32
    }

    /// The field's name in the menu's accessibility ids ([`TrackRow::a11y_path`]).
    fn a11y_name(self) -> &'static str {
        match self {
            Self::Size => "size",
            Self::Position => "position",
            Self::Color => "color",
            Self::Font => "font",
            Self::Edge => "edge",
            Self::Background => "background",
        }
    }

    fn label(self) -> &'static str {
        use plx_os::i18n::msg;
        match self {
            Self::Size => msg::widgets_tracks_style_size(),
            Self::Position => msg::widgets_tracks_style_position(),
            Self::Color => msg::widgets_tracks_color(),
            Self::Font => msg::widgets_tracks_style_font(),
            Self::Edge => msg::widgets_tracks_style_edge(),
            Self::Background => msg::widgets_tracks_style_background(),
        }
    }

    /// How many named rungs this field's picker lists: the five named sizes, the three named
    /// positions, and every colour, font, edge and background.
    fn rungs(self) -> usize {
        match self {
            Self::Size => SubtitleSize::LADDER.len(),
            Self::Position => SubtitlePosition::PRESETS.len(),
            Self::Color => SubtitleTone::LADDER.len(),
            Self::Font => SubtitleFont::LADDER.len(),
            Self::Edge => SubtitleEdge::LADDER.len(),
            Self::Background => SubtitleBackground::LADDER.len(),
        }
    }

    /// The localized name of named rung `i` of this field.
    fn rung_label(self, i: usize) -> String {
        match self {
            Self::Size => subtitle_size_label(SubtitleSize::from_index(i as u8)),
            Self::Position => subtitle_position_label(SubtitlePosition::PRESETS.get(i).copied().unwrap_or_default()),
            Self::Color => subtitle_tone_label(SubtitleTone::from_index(i as u8)).into(),
            Self::Font => subtitle_font_label(SubtitleFont::from_index(i as u8)).into(),
            Self::Edge => subtitle_edge_label(SubtitleEdge::from_index(i as u8)).into(),
            Self::Background => subtitle_background_label(SubtitleBackground::from_index(i as u8)).into(),
        }
    }
}

/// **A drill-in page of the Subtitles tab** — the form's `Dest`. The Subtitles root is the empty
/// page stack, not a value of this type (`docs/player-submenus.md`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TrackPage {
    /// Size, Position, Color, Font, Edge and Background, each a drill-in showing its current value, then
    /// the Style editor row ([`TrackRow::StyleEditor`]), which opens Settings' subtitle style page.
    Style,
    /// One field's picker: a checked [`TrackRow::Choice`] per rung.
    Picker(StyleField),
    /// One row per language the viewer has not marked as theirs, A-Z: a single-track language is a
    /// direct pick row, a multi-track one a drill-in to its [`Self::Language`] page.
    OtherLanguages,
    /// One multi-track language's tracks (ranked), a pick row each; the payload is the language's
    /// [`LangId::stream`].
    Language(i64),
    /// Search for subtitles: the language searched, then what the server's agent found.
    Search,
    /// The language list the search can use ([`search_languages`]), the current one checked.
    SearchLanguage,
}

impl TrackPage {
    /// A stable small number for the replay canon. Never reordered: recordings hash it.
    fn code(self) -> u32 {
        match self {
            Self::Style => 1,
            Self::Picker(field) => 0x10 + field.ordinal(),
            Self::OtherLanguages => 0x20,
            Self::Language(stream) => 0x2000_0000 | (stream as u32 & 0x00FF_FFFF),
            Self::Search => 0x30,
            Self::SearchLanguage => 0x31,
        }
    }
}

/// The hand-assigned focus key of each row: a family base per kind of row plus the track's own
/// index, all far below the band. None of these is a position, so a menu whose rows reorder (a
/// track list that sorts differently, the DSP pair appearing) moves no key. Free families for the
/// language pages: `0x0008_0000` the Other languages drill-in, `0x0009_0000 +` the slot a language
/// holds on that page. Search: `0x000A_0000` its drill-in, `0x000B_000x` the language and retry rows,
/// `0x000C_0000 +` a result, `0x000D_0000 +` a language choice.
impl FormId for TrackRow {
    fn key(&self) -> RowKey {
        // a picker's rungs: one 256-wide block per field (a ladder is a handful of rungs)
        let rung = |f: StyleField, i: usize| 0x0007_0000 + f.ordinal() * 0x100 + (i as u32).min(0xFF);
        RowKey(match *self {
            TrackRow::Audio(i) => 0x0001_0000 + i as u32,
            TrackRow::Boost => 0x0002_0000,
            TrackRow::Loudness => 0x0002_0001,
            TrackRow::SubOff => 0x0003_0000,
            TrackRow::SubForcedOnly => 0x0003_0001,
            TrackRow::Sub(i) => 0x0004_0000 + i as u32,
            TrackRow::Timing => 0x0005_0000,
            TrackRow::Style => 0x0005_0001,
            TrackRow::OpenField(f) => 0x0006_0000 + f.ordinal(),
            TrackRow::StyleEditor => 0x0006_0100,
            TrackRow::Choice(f, i) => rung(f, i),
            TrackRow::OpenOther => 0x0008_0000,
            TrackRow::OpenLang(lang) => 0x0009_0000 + (lang.slot as u32).min(0xFFFF),
            TrackRow::OpenSearch => 0x000A_0000,
            TrackRow::SearchLang => 0x000B_0000,
            TrackRow::SearchRetry => 0x000B_0001,
            TrackRow::SearchHit(i) => 0x000C_0000 + (i as u32).min(0xFFFF),
            TrackRow::LangChoice(i) => 0x000D_0000 + (i as u32).min(0xFFFF),
        })
    }
}

impl TrackRow {
    /// **Does a press of this row WRITE to the playing title on the server?** A track pick selects the part's streams on
    /// the PMS (`route`'s `select_streams`, `PUT /library/parts/{id}`: the transcoder encodes the SELECTED audio and burns
    /// the SELECTED subtitle) and a search result installs its subtitle on the item (`PUT /library/metadata/{rk}/subtitles`),
    /// so the overlay screen names the title playing on those rows (the harness's `press ... --rk`). Every other row
    /// opens a page, picks a local setting (Style, Timing, the search language) or reconfigures the live stream (Boost
    /// dialog, Normalize loudness) and writes nothing of the title's. An exhaustive match, so a new row cannot compile
    /// without the decision.
    pub fn writes_title(&self) -> bool {
        match *self {
            TrackRow::Audio(_) | TrackRow::SubOff | TrackRow::SubForcedOnly | TrackRow::Sub(_) | TrackRow::SearchHit(_) => true,
            TrackRow::Boost
            | TrackRow::Loudness
            | TrackRow::Timing
            | TrackRow::Style
            | TrackRow::OpenOther
            | TrackRow::OpenLang(_)
            | TrackRow::OpenField(_)
            | TrackRow::StyleEditor
            | TrackRow::Choice(..)
            | TrackRow::OpenSearch
            | TrackRow::SearchLang
            | TrackRow::SearchRetry
            | TrackRow::LangChoice(_) => false,
        }
    }

    /// **The row's name in the menu's accessibility ids** (`plx_ui::a11y`), relative to the menu:
    /// what the row IS, and the index it already carries when it is one of a list (`audio.<i>`,
    /// `sub.<i>`, `hit.<i>`, `lang.<slot>`, `language.<i>`). A singleton is its word: `boost`,
    /// `loudness`, `off`, `forced`, `timing`, `style`, `other`, `search`, `search_language`, `retry`.
    /// The Style page's drill-ins are `field.<size|position|color|font>`, its editor button
    /// `style_editor`, and a picker's rungs `<field>.<rung>`. A page shows one of these sets at a time, so no two rows of a view share
    /// an id. An exhaustive match, so a new row cannot compile without a name, as it cannot without
    /// a focus key ([`FormId::key`]).
    fn a11y_path(&self) -> A11yPath {
        let path = A11yPath::new();
        match *self {
            TrackRow::Audio(i) => path.name("audio").index(i),
            TrackRow::Boost => path.name("boost"),
            TrackRow::Loudness => path.name("loudness"),
            TrackRow::SubOff => path.name("off"),
            TrackRow::SubForcedOnly => path.name("forced"),
            TrackRow::Sub(i) => path.name("sub").index(i),
            TrackRow::Timing => path.name("timing"),
            TrackRow::Style => path.name("style"),
            TrackRow::OpenField(field) => path.name("field").name(field.a11y_name()),
            TrackRow::StyleEditor => path.name("style_editor"),
            TrackRow::Choice(field, i) => path.name(field.a11y_name()).index(i),
            TrackRow::OpenOther => path.name("other"),
            TrackRow::OpenLang(lang) => path.name("lang").index(lang.slot),
            TrackRow::OpenSearch => path.name("search"),
            TrackRow::SearchLang => path.name("search_language"),
            TrackRow::SearchRetry => path.name("retry"),
            TrackRow::SearchHit(i) => path.name("hit").index(i),
            TrackRow::LangChoice(i) => path.name("language").index(i),
        }
    }
}

/// Both tabs' form: the action type is `()` (the id says what a row does); `Dest` is the page a
/// Nav row opens.
type TrackForm = Form<TrackRow, (), TrackPage>;
type TrackTable = FormTable<TrackRow, (), TrackPage>;

/// [`TrackMenuState::enh_state`]'s answer: the Audio tab's Boost/Loudness offer as displayed, the
/// route it rides, the reason it is disabled, and the live subtitle effect its note names.
type EnhState = (
    Option<plx_plex::plex::AudioEnhancements>,
    Option<plx_media::route::EnhancementRoute>,
    Option<plx_media::route::DisabledReason>,
    plx_media::route::SubtitleEffect,
);

/// **The tallest page this menu shows with app-owned rows** — what decides which SIDE of its opener
/// the panel opens on (`plx_ui::popover::anchor_panel`'s `need_h`), so the side is the same on
/// every page and never flips under a viewer who pushes one. A server-length list (audio dubs,
/// subtitle tracks) may be taller and scrolls inside the panel. Classic's room above its row is
/// 710, which this stays under, so classic always opens upward. `pub(crate)` because the HUD lint
/// places this menu with it (`hud_format::lint_menus`, M2), through [`plx_ui::popover::anchor_panel`].
pub(crate) const NEED_H: f32 = 600.0;

/// The renderer the ACTIVE subtitle is drawn by — what decides whether the caption's Size and
/// Position can reach it. Only the client's plain-text caption draw follows them
/// (`appkit::player_hud::draw_subtitle_message`); an image subtitle keeps its own bitmap geometry and
/// native ASS/SSA its authored layout. The subtitle INK tints all three, so Color is always live.
/// (Whether the pick's COLOUR reaches a styled one is [`plx_media::player::ass_ink`]'s rule.)
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SubRenderer {
    Text,
    Image,
    Styled,
}

impl SubRenderer {
    fn of_codec(codec: &str) -> Self {
        if sub_layout::is_image_sub_codec(codec) {
            Self::Image
        } else if codec.eq_ignore_ascii_case("ass") || codec.eq_ignore_ascii_case("ssa") {
            Self::Styled
        } else {
            Self::Text
        }
    }

    /// The note under the Style rows, when Size and Position cannot reach this renderer. A styled
    /// subtitle says which of its colours the pick reaches: `takes_colour` is the media fact
    /// (`plx_media::player::subtitle_takes_colour`), so its white text follows the pick or none of it does.
    fn note(self, takes_colour: bool) -> Option<&'static str> {
        use plx_os::i18n::msg;
        match self {
            Self::Text => None,
            Self::Image => Some(msg::widgets_tracks_style_image_note()),
            Self::Styled if takes_colour => Some(msg::widgets_tracks_style_styled_note()),
            Self::Styled => Some(msg::widgets_tracks_style_fixed_note()),
        }
    }
}

/// **What the Subtitles root's rows and locks were built from** — the rebuild signature. A live
/// poll compares it to the current answers and rebuilds when any input changed: the subs list
/// (stream ids and whether each is offered on this route), the active index, the renderer kind,
/// whether the route is transcoding, the enhancement route and subtitle effect (what the Style
/// lock and Timing's omission read), and whether the landing left a remembered subtitle unshown
/// (the note under the first group).
#[derive(Clone, Debug, PartialEq)]
struct SubSig {
    subs: Vec<(i64, bool)>,
    active: c_int,
    renderer: SubRenderer,
    /// Whether the Color pick's colours reach the active subtitle
    /// (`plx_media::player::subtitle_takes_colour`): read once here, so the Color picker's dimmed rungs
    /// follow it on a live poll (an ASS sidecar's header arrives after the pick).
    takes_colour: bool,
    transcoding: bool,
    /// who draws the subtitle: what Timing and Style are gated and explained by
    presenter: plx_media::route::SubtitlePresenter,
    enhancement: Option<plx_media::route::EnhancementRoute>,
    effect: plx_media::route::SubtitleEffect,
    /// A subtitle chosen ahead of playback (track memory or Detail pick) is not shown on this
    /// copy remux ([`plx_media::route::cur_subtitle_withheld`]): the root says why.
    withheld: Option<plx_media::route::SubtitleWithheld>,
    /// Video transcoding is disabled on the playing item's server (`cur_video_remux_only`).
    transcoding_off: bool,
    /// Forced only is the mode, with the language its row reads out
    /// ([`sub_layout::forced_only_readout`]); `None` off the mode. The row's check, the single
    /// checkmark and the read-out all follow it, and the language moves with the playing audio.
    forced_only: Option<String>,
    /// The active subtitle's language, its tag and the name the track list reads (`None` with no
    /// subtitle on): the Style page says beside a font that lacks its letters
    /// ([`plx_media::player::text_style::falls_back`]).
    lang: Option<(String, String)>,
}

impl SubSig {
    /// What a pushed Style page's availability was built from: the renderer (Size / Position reach
    /// only text), whether the server draws the subtitle (Style is shown but locked), and whether
    /// a transcode with no subtitle on omits it (the gate [`TrackMenuState::layout`] shows Style
    /// by). A page is popped when this changes and refreshed in place otherwise.
    fn page_availability(&self) -> (SubRenderer, bool, bool) {
        (self.renderer, self.server_burn().is_some(), self.transcoding && self.server_burn().is_none())
    }

    /// Why the server draws the subtitle, when it does.
    fn server_burn(&self) -> Option<plx_media::route::BurnReason> {
        match self.presenter {
            plx_media::route::SubtitlePresenter::ServerBurn(why) => Some(why),
            _ => None,
        }
    }
}

/// The menu's whole state, owned by the container that mounts this panel — the modal PHASE and the
/// appear spring belong to `ui::containers::modal::ModalStack` now, not to this struct. The form, the stack of pages, the
/// card and its motion are the one menu component's ([`plx_ui::menu::Menu`], `Host::Video`: flat over the picture); what
/// stays here is what only this menu knows, the playback read-outs its pages are built from ([`TrackCore`], reached by
/// `Deref`).
pub struct TrackMenuState {
    /// What the pages are built from; apart from the menu so the page builder borrows it while the menu steps.
    core: TrackCore,
    /// The rows of the page showing, the stack of pages and the card's motion: both tabs' rows declared once each as a
    /// [`TrackForm`] and resolved by [`TrackRow`] identity — [`Self::on_ok`] reads back what the focused row IS from its id
    /// rather than from a position (and so cannot disagree with what was drawn, the way a fresh call to [`visible_subs`]
    /// could once a transcode starts). Whichever tab is built owns the table; a tab switch replaces it whole
    /// ([`Self::rebuild`]).
    menu: Menu<TrackPage, TrackRow, ()>,
    /// The owner token of the background queue this menu parked ([`plx_gfx::text::park_prewarm_as_background`]).
    /// [`Drop`] clears the queue only while it is still this menu's: a dismissed menu lives on
    /// through its fade-out (`ModalStack`'s `Closing`), and a Tracks menu reopened inside that
    /// fade has parked its own queue by the time the old one drops.
    background_owner: Option<u64>,
}

impl std::ops::Deref for TrackMenuState {
    type Target = TrackCore;
    fn deref(&self) -> &TrackCore {
        &self.core
    }
}

impl std::ops::DerefMut for TrackMenuState {
    fn deref_mut(&mut self) -> &mut TrackCore {
        &mut self.core
    }
}

/// **What the track menu's pages are built from**: the playback read-outs, the Subtitles model and the search, apart
/// from the menu component's own state so a page builder ([`TrackCore::build`]) borrows it while the menu steps.
pub struct TrackCore {
    tab: c_int, // 0=Audio, 1=Subtitles
    active_audio: c_int, // index into the playing item's audio list
    active_sub: c_int, // -1 = Off, else index into the playing item's subs list
    /// A pick the route has not reported yet: the live poll keeps showing `active_sub` and
    /// `forced_only` until the session agrees, instead of redrawing the pre-pick check.
    awaiting: bool,
    /// Forced only is the mode ([`plx_media::route::cur_sub_mode`]). `active_sub` is then the
    /// forced track it drew (or -1 when none matched) and is NOT what the root checks: the
    /// checkmark sits on the Forced only row alone ([`Self::checked_sub`]).
    forced_only: bool,
    /// The language Forced only falls back to when the audio names none
    /// ([`plx_media::route::forced_only_lang`]) as of the last open or poll. `on_ok` has no
    /// session, so a pick matches and remembers by this copy; its own Forced only pick moves it.
    forced_lang: String,
    /// The timing offset (ms) the Timing row reads out — seeded from the player on open. Kept
    /// locally (rather than re-reading the player's atomic on every draw) so the Timing capsule's
    /// eventual hand-off starts from what THIS panel showed, not from a commit the loop has not
    /// yet performed.
    offset_ms: i64,
    /// The caption tone the Color rows read out and check — seeded from the player on open, same
    /// reasoning as [`Self::offset_ms`]: what this panel last drew must not depend on the global
    /// the loop has not yet written (`TrackCommit::SubtitleTone` is dispatched to the loop, not
    /// applied inline by `on_ok`). The size and position below follow the same rule.
    tone: SubtitleTone,
    /// The caption size the Size rows read out and check.
    size: SubtitleSize,
    /// The caption position the Position rows read out and check.
    position: SubtitlePosition,
    /// The caption typeface the Font rows read out and check.
    font: SubtitleFont,
    /// The edge around the caption's letters the Edge rows read out and check.
    edge: SubtitleEdge,
    /// The box behind the caption the Background rows read out and check.
    background: SubtitleBackground,
    /// What the television's own face draws, as the host captured it
    /// (`plx_media::player::text_style::system_face_letters`): what the font note says of LG Display.
    /// `None` says nothing of that face.
    system_face: Option<plx_media::player::text_style::Drawn>,
    /// The renderer of the ACTIVE subtitle, captured when the root is (re)built — what the Style
    /// page's Size and Position lock reads.
    renderer: SubRenderer,
    /// Whether the Color pick's colours reach the ACTIVE subtitle, captured with [`Self::renderer`]
    /// (the media fact `plx_media::player::subtitle_takes_colour`): the Color picker dims the rungs
    /// that would not.
    takes_colour: bool,
    /// What the Subtitles root was last built from; a live poll rebuilds when it moves.
    sub_sig: Option<SubSig>,
    /// The Other languages page's model — one entry per language, as of the last root build or
    /// live poll. The Other languages and language pages draw from it, so what a page lists and
    /// what its opener promised cannot disagree, and a language whose entry is gone pops its page.
    other: Vec<OtherLang>,
    /// The subtitle indices the Subtitles ROOT lists as track rows, in display order — what the
    /// harness's `track:N` counts first ([`Self::sub_track_for_target`]).
    root_tracks: Vec<usize>,
    /// "Your languages" this play resolved under, in PREFERENCE order — the pref's BCP-47 code (if
    /// the play resolved under one), the playing audio's language, and the current subtitle's own,
    /// exactly as `metadata::sub_layout::sub_sections`' `yours` parameter reads them (compared by
    /// `metadata::lang_key`, never by literal string equality). Owned rather than borrowed, so
    /// a rebuild (tab switch) needs nothing from the caller beyond `ps`/`meta`.
    yours: Vec<String>,
    /// The Audio tab's Plex Pass DSP toggle rows (issue #266) — `None` when they are not offered
    /// at all (Hidden or Disabled), else what they currently read out: "desired while pending,
    /// applied otherwise" (`route::displayed_audio_enhancements`), same reasoning as
    /// [`Self::offset_ms`]/[`Self::tone`] — a run of toggle presses inside one open counts from
    /// what THIS panel last drew, and [`Self::rebuild`] is the only writer, on every (re)build of
    /// the Audio tab (`new`/`focus_tab`).
    enhance_shown: Option<plx_plex::plex::AudioEnhancements>,
    /// The route [`Self::enhance_shown`] would take, kept alongside it (`Some` iff `enhance_shown`
    /// is `Some`) — the Audio tab's consequence note (M7: a burned subtitle, a dropped Dolby Vision
    /// declaration) reads the flavour, not just whether the toggle is on.
    enhance_route: Option<plx_media::route::EnhancementRoute>,
    /// Why the toggle is drawn dim with a reason instead of offered — `Some` only when the owner's
    /// "hidden stays ONLY for no Plex Pass" direction (2026-09-29) applies a plain-language reason
    /// instead of the older silent absence (I1/I2 now covers the Plex-Pass gate alone).
    /// `None` together with [`Self::enhance_shown`]'s `None` means the rows are HIDDEN entirely.
    enhance_disabled: Option<plx_media::route::DisabledReason>,
    /// What is on screen right now (M7) — read alongside [`Self::enhance_route`] purely for the
    /// Audio tab's consequence NOTE, which needs to tell "no subtitle" apart from "an unaffected
    /// sidecar" even though [`enhancement_availability`](plx_media::route::EnhancementAvailability)
    /// folds both into the same [`plx_media::route::EnhancementRoute::Remux`].
    enhance_subtitle_effect: plx_media::route::SubtitleEffect,
    /// The Audio tab's focused row identity, banked across a live rows-VANISH: the enhancement
    /// offer can drop for a poll or two on a route change this menu never asked for (a subtitle
    /// switched on mid-play, a momentary refusal) and return before the viewer presses anything.
    /// [`Self::rebuild_audio`] stashes the focused [`TrackRow::Boost`]/[`TrackRow::Loudness`]
    /// here the moment those rows are about to disappear, and restores it — in preference to
    /// reading `table.sel` back — the moment they reappear. Reading `table.sel` at that point
    /// instead would be wrong: while the rows are gone `table.sel` sits on whatever the fallback
    /// (or the ENGINE's own raw index clamp while the row count was smaller — see
    /// [`Menu::reconcile`]) landed on, which names an unrelated track once the enhancement
    /// rows are back. `None` once consumed, or when nothing needs remembering.
    sticky_audio_target: Option<TrackRow>,
    /// The subtitle search for the playing item, as the host last published it
    /// ([`Self::set_search`]); `None` when the host offers no search, which also hides the root's
    /// Search row. The panel never performs the search: it reads this and answers
    /// [`TrackOk::Search`] for the screen to send.
    search: Option<plx_data::subsearch::SubSearchSnapshot>,
    /// THIS panel watched a download in flight (Sending/Waiting), so an Installed landing is its
    /// own to auto-select. Cleared when handed over ([`Self::take_search_commit`]), so a landing
    /// republished every frame commits once. The store keeps Installed after the panel closes;
    /// a panel opened onto it never saw the flight and must not commit it again — doing so
    /// dismissed every later Subtitles/Audio menu on its first tick (device, 2026-10-04).
    search_watching: bool,
    /// The playing item's external subtitles as of the last open or [`SubSig`] change — what the
    /// Search page checks a hit against ([`Self::hit_on_item`]), because that page is built
    /// without the item in hand. A copy, refreshed wherever the subs list is re-read, so a
    /// subtitle that lands (or is replaced) while the page is up marks its hit at once.
    item_sidecars: Vec<metadata::Stream>,
}

/// **What the track menu DECIDED**, for the loop to perform (spec §2.2).
///
/// The panel owns its rows and its cursor; it does not own the playback, so it may not call
/// `route::commit_audio_pick` / `commit_subtitle_pick` itself — those take the session's
/// `&mut`, and a screen is only ever shown the frame's publication. `None` means the pick changed
/// nothing (audio only: a subtitle OK always commits, so the route republishes, though the panel
/// knows from `active_sub` whether the pick CHANGED the shown subtitle, and only a changed pick
/// carries a `memo`).
///
/// **A track pick also says what to REMEMBER.** `memo` is the descriptor of the row the viewer
/// picked, built here from the exact `metadata::Stream` the row was drawn from
/// (`route::memo_of_audio` / `memo_of_subtitle`, the matchers' own predicates), so the loop can
/// write the show's track memory without ever seeing the item's streams. `None` is a commit that
/// is not the viewer's choice (a harness setup, or a subtitle OK on the row already checked) and
/// remembers nothing; a pick is written when the route applied it, or, for a rebuild, when the server accepted it.
#[derive(Clone, Debug, PartialEq)]
pub enum TrackCommit {
    /// The frozen `CarriedAudio` snapshot for the picked row (issue #266), built via
    /// `CarriedAudio::from_stream` from the exact `metadata::Stream` the row was drawn from.
    Audio { carried: plx_media::route::CarriedAudio, memo: Option<plx_plex::plex::session::prefs::AudioMemo> },
    /// The Audio tab's Boost dialog / Normalize loudness toggle rows (issue #266): the full
    /// preference after the flip, so the loop's `player::request_audio_enhancement` has both
    /// bits regardless of which row was pressed. Built from [`TrackMenuState::enhance_shown`],
    /// never re-derived from `ps` here — the panel owns its own rows, not the playback (see this
    /// enum's own doc).
    AudioEnhancement(plx_plex::plex::AudioEnhancements),
    /// `sidecar_key` is `Some` when the pick is an EXTERNAL text subtitle the client can draw
    /// on direct play (`metadata::Stream::sidecar_renderable`): it has no demuxer ordinal
    /// (`render_ordinal` is -1), so `route::commit_subtitle_and_sidecar` hands it to `player::sidecar`
    /// beside the unchanged route commit. `sidecar_codec` preserves ASS/SSA on download; a key need not have an
    /// extension. `None` — Off, or an embedded track — deselects any sidecar. `memo` is
    /// `SubtitleMemo::Off` for Off and `Track(..)` for every track, an embedded one, a sidecar or
    /// a fresh download alike; `None` for an OK on the row that is already checked (a row that is
    /// checked because the mode is Forced only is NOT: leaving Forced only is a change, so the
    /// track it drew is a memo of its own when picked on its row).
    Subtitle {
        render_ordinal: c_int,
        stream_id: i64,
        sidecar_key: Option<String>,
        sidecar_codec: String,
        memo: Option<plx_plex::plex::session::prefs::SubtitleMemo>,
    },
    /// **Forced only** (FO): the panel matched the forced track in the
    /// playing audio's language (`render_ordinal`/`stream_id`, `-1`/`0` when the item has none),
    /// and the loop commits it, holds the mode and remembers `SubtitleMemo::ForcedOnly { lang }`
    /// (the drawn track's language, else the audio's, else the language the session fell back to).
    /// `changed` is false for OK on the row that is already the mode: the menu closes, the commit
    /// carries what is on screen unchanged (that stream, or `-1`/`0` for nothing) and nothing is
    /// written. `render_ordinal` is -1 for a forced track that is an external file, which the route
    /// finds by its id.
    SubtitleForcedOnly { render_ordinal: c_int, stream_id: i64, lang: String, changed: bool },
    /// The caption's tone. Not a track at all, but it is picked in this panel and it is the
    /// loop that performs it (`player::set_subtitle_tone` saves through the one write door, `route::choose`),
    /// like the two above.
    SubtitleTone(SubtitleTone),
    /// The caption's size, picked on the Style > Size page: the loop publishes it live and
    /// persists it (`route::select_subtitle_size`).
    SubtitleSize(SubtitleSize),
    /// The caption's vertical position, picked on the Style > Position page
    /// (`route::select_subtitle_position`).
    SubtitlePosition(SubtitlePosition),
    /// The caption's typeface, picked on the Style > Font page (`route::select_subtitle_font`).
    SubtitleFont(SubtitleFont),
    /// The edge around the caption's letters, picked on the Style > Edge page (`route::select_subtitle_edge`).
    SubtitleEdge(SubtitleEdge),
    /// The box behind the caption, picked on the Style > Background page (`route::select_subtitle_background`).
    SubtitleBackground(SubtitleBackground),
    /// The caption's timing offset in ms (`player::set_subtitle_offset`) — produced by the Timing
    /// capsule overlay (plan §4), not by this panel: the Timing ROW here only opens that capsule
    /// ([`TrackOk::OpenTiming`]). The variant stays here because `TrackCommit` is the one
    /// player-state-commit type every subtitle control produces, capsule included.
    SubtitleOffset(i64),
}

impl TrackCommit {
    /// Build an un-memorized audio track commit from a Plex stream id on `item`.
    /// Returns `None` when `sid <= 0` or no audio stream on `item` matches `sid`.
    pub fn audio_for_stream_id(item: &metadata::PlayingItem, sid: i64) -> Option<Self> {
        if sid <= 0 {
            return None;
        }
        let idx = item.audio.iter().position(|stream| stream.id == sid)?;
        let ordinal = metadata::audio_ordinal(&item.audio, idx);
        Some(Self::Audio {
            carried: plx_media::route::CarriedAudio::from_stream(&item.audio[idx], ordinal),
            memo: None,
        })
    }

    /// Build an un-memorized subtitle track commit from a Plex stream id on `item`.
    /// `sid == 0` disables subtitles (`render_ordinal: -1`, `stream_id: 0`, no sidecar).
    /// Returns `None` when `sid < 0` or a positive `sid` is absent from `item.subs`.
    pub fn subtitle_for_stream_id(item: &metadata::PlayingItem, sid: i64) -> Option<Self> {
        if sid < 0 {
            return None;
        }
        if sid == 0 {
            return Some(Self::Subtitle {
                render_ordinal: -1,
                stream_id: 0,
                sidecar_key: None,
                sidecar_codec: String::new(),
                memo: None,
            });
        }
        let idx = item.subs.iter().position(|stream| stream.id == sid)?;
        let stream = &item.subs[idx];
        Some(Self::Subtitle {
            render_ordinal: metadata::sub_render_ordinal(&item.subs, idx),
            stream_id: sid,
            sidecar_key: stream.sidecar_renderable().then(|| stream.key.clone()),
            sidecar_codec: stream.codec.clone(),
            memo: None,
        })
    }
}

/// **The whole outcome of OK on the focused row**, one level up from [`TrackCommit`] — what to
/// perform AND whether the panel stays, so the caller reads one value rather than asking twice
/// (once before `on_ok` rebuilt the rows under the cursor). The Timing row hands off to a
/// different overlay (`screens::player::overlay`'s Tracks→Timing transition, plan §4) — a
/// decision this panel can state but not perform, since it does not own the overlay stack.
#[derive(Clone, Debug, PartialEq)]
pub enum TrackOk {
    /// Perform `commit`. `keep_open` is true for a Style pick (the viewer is watching the caption
    /// change, so a run of picks needs no reopen-and-rewalk between them) and for the Audio
    /// toggles; every track pick closes the panel.
    Commit { commit: TrackCommit, keep_open: bool },
    /// A Nav row opened a page ([`TrackMenuState::push`]): the panel stays, its rows replaced.
    Navigated,
    /// Nothing changed (the already-playing audio track): close the panel.
    Dismiss,
    /// Open the Timing capsule overlay: `screens::player::overlay`'s `activate` dismisses the
    /// Tracks panel and asks for `OverlayKind::Timing` in its place.
    OpenTiming,
    /// OK does nothing and must not close the panel either: the dim Timing row while subtitles are
    /// Off, a locked Timing / Style row, a disabled Size / Position row, and a re-pick of the
    /// rung that is already checked.
    Inert,
    /// A subtitle-search command for the screen to send to the store. The panel stays open: a
    /// search or a download is watched, not fired and forgotten.
    Search(plx_data::subsearch::SubSearchCmd),
    /// The Style page's Style editor row: open Settings' subtitle style page, where every caption
    /// setting is set over a sample frame (`screens::player::overlay` closes the panel, pauses and asks
    /// the loop for the page).
    OpenStyle,
    /// LEFT at a root, or RIGHT on a row that opens no page: a key the menu has no meaning for, which this panel
    /// spends on its tab switch ([`TrackMenuState::focus_tab`], the host's: it knows which key it was).
    Edge,
}

impl Drop for TrackMenuState {
    /// A closed menu cannot switch tabs, so its other tab's warm ([`Self::warm_other_tab`]) is
    /// work for nobody.
    fn drop(&mut self) {
        if let Some(owner) = self.background_owner {
            plx_gfx::text::clear_background_prewarm_owned(owner);
        }
    }
}

impl TrackCore {
    /// Was the Subtitles root last built with the server drawing the subtitle (what locks Timing and Style)?
    #[cfg(any(test, feature = "test-support"))]
    pub fn server_burn_built(&self) -> bool {
        self.sub_sig.as_ref().is_some_and(|sig| sig.server_burn().is_some())
    }

    /// index into the playing item's audio list of the chosen audio track
    pub fn active_audio(&self) -> c_int {
        self.active_audio
    }
    /// -1 = subtitles off, else index into the playing item's subs list. Under Forced only, the
    /// forced track it drew (-1 when none matched); [`Self::forced_only`] says which mode it is.
    pub fn active_sub(&self) -> c_int {
        self.active_sub
    }
    /// Is Forced only the subtitle mode (the checkmark is on its row)?
    pub fn forced_only(&self) -> bool {
        self.forced_only
    }
    /// **The subtitle as the pages read it** ([`SubState`]): Forced only while the mode holds (`readout` is its
    /// read-out, `Some` iff it does), else the active track, or Off. The one conversion of the panel's own
    /// `active_sub` / `forced_only` into what [`crate::track_rows`] checks rows by.
    fn sub_state<'a>(&self, readout: Option<&'a str>) -> SubState<'a> {
        let drawn = usize::try_from(self.active_sub).ok();
        match (readout, drawn) {
            (Some(readout), drawn) => SubState::ForcedOnly { readout, drawn },
            (None, Some(i)) => SubState::Track(i),
            (None, None) => SubState::Off,
        }
    }

    /// Forced only's read-out as the last root build made it, for a page pushed over that root (it checks no row
    /// by the words, only by the mode). `None` off the mode.
    fn mode_readout(&self) -> Option<&str> {
        self.forced_only.then(|| self.sub_sig.as_ref().and_then(|sig| sig.forced_only.as_deref()).unwrap_or_default())
    }

    /// **The context every page reads** ([`TrackCx::Playing`]): what is checked, the audio track and the subtitle
    /// (`readout`: Forced only's read-out while it is the mode, see [`Self::sub_state`]). What only the Audio or the
    /// Subtitles page reads is built where that page is ([`Self::audio_page_for`], [`Self::sub_root_page`]).
    fn cx<'a>(&self, readout: Option<&'a str>) -> TrackCx<'a> {
        TrackCx::Playing { audio: usize::try_from(self.active_audio).ok(), sub: self.sub_state(readout) }
    }
    /// Plex stream id of the chosen audio track (for &audioStreamID), or 0
    pub fn audio_stream_id(&self, meta: metadata::MetadataView<'_>) -> i64 {
        let i = self.active_audio();
        tracks(meta)
            .and_then(|t| t.audio.get(i.max(0) as usize))
            .map(|s| s.id)
            .unwrap_or(0)
    }
    /// Plex stream id of the chosen subtitle track (for &subtitleStreamID), or 0 if Off
    pub fn sub_stream_id(&self, meta: metadata::MetadataView<'_>) -> i64 {
        let i = self.active_sub();
        if i < 0 {
            return 0;
        }
        tracks(meta)
            .and_then(|t| t.subs.get(i as usize))
            .map(|s| s.id)
            .unwrap_or(0)
    }

    /// Derive the checked tracks from the PLAYBACK state — the route owns the truth
    /// (CUR_AUDIO_SID/CUR_SUB_SID, set by the start-of-play pick and every commit): the auto-picked
    /// default/smart-DP track is checked on first open, a replayed item resets with the playback,
    /// and a prior pick round-trips by id. When no id is recorded (codec-default play), the file's
    /// flagged default is checked. Free function (no `&self`) so both [`Self::sync_item`] (on
    /// every open) and the live poll below (PR #309 field report) derive the SAME pair the same
    /// way — the desync that report caught was exactly two readers of this answer drifting apart.
    fn derive_active(ps: &plx_media::route::PlaybackSession, meta: metadata::MetadataView<'_>) -> (c_int, c_int) {
        (Self::derive_active_audio(ps, meta), Self::derive_active_sub(ps, meta))
    }

    /// The Audio tab's half of [`Self::derive_active`].
    fn derive_active_audio(ps: &plx_media::route::PlaybackSession, meta: metadata::MetadataView<'_>) -> c_int {
        let Some(t) = tracks(meta) else { return 0 };
        let asid = plx_media::route::cur_audio_sid(ps);
        (asid > 0)
            .then(|| t.audio.iter().position(|s| s.id == asid))
            .flatten()
            .or_else(|| t.audio.iter().position(|s| s.default))
            .unwrap_or(0) as c_int
    }

    /// The Subtitles tab's half of [`Self::derive_active`] — what the live poll scans alone, the
    /// audio half being discarded there.
    fn derive_active_sub(ps: &plx_media::route::PlaybackSession, meta: metadata::MetadataView<'_>) -> c_int {
        let Some(t) = tracks(meta) else { return -1 };
        let ssid = plx_media::route::cur_sub_sid(ps);
        (ssid > 0)
            .then(|| t.subs.iter().position(|s| s.id == ssid))
            .flatten()
            .map(|i| i as c_int)
            .unwrap_or(-1)
    }

    /// [`Self::derive_active`] on every open — the menu can never show a stale or desynced
    /// checkmark at the moment it appears. Deliberately does NOT touch `tab`:
    /// [`TrackMenuState::new`] sets it directly.
    fn sync_item(&mut self, ps: &plx_media::route::PlaybackSession, meta: metadata::MetadataView<'_>) {
        let (audio, sub) = Self::derive_active(ps, meta);
        self.active_audio = audio;
        self.active_sub = sub;
        self.awaiting = false;
        self.forced_only = Self::derive_forced_only(ps);
        self.forced_lang = plx_media::route::forced_only_lang(ps).to_string();
        self.read_item_sidecars(meta);
    }

    /// Is the playback in Forced only? The route owns that fact (`cur_sub_mode`): the drawn forced
    /// track's stream id alone cannot tell it from a pick of that same track.
    fn derive_forced_only(ps: &plx_media::route::PlaybackSession) -> bool {
        plx_media::route::cur_sub_mode(ps) == plx_media::route::SubMode::ForcedOnly
    }

    /// The language the Forced only row reads out while it is the mode: the drawn track's, else the
    /// playing audio's ([`sub_layout::forced_only_readout`]); for audio that names no language, the
    /// one the mode fell back to, named by a track of the item that carries it. `None` off the mode.
    fn forced_readout(
        ps: &plx_media::route::PlaybackSession,
        meta: metadata::MetadataView<'_>,
        active: c_int,
        forced: bool,
    ) -> Option<String> {
        forced.then(|| {
            let item = tracks(meta);
            let drawn = item.and_then(|t| t.subs.get(usize::try_from(active).ok()?));
            let audio = item.and_then(|t| t.audio.get(usize::try_from(Self::derive_active_audio(ps, meta)).ok()?));
            let audio_lang = audio.map_or("", |a| a.lang_code.as_str());
            let language = plx_media::route::forced_only_language(audio_lang, plx_media::route::forced_only_lang(ps));
            // the fallback stood in for audio that names none: no stream of that language need be
            // drawn, so it is named by any track of the item that carries it
            let stand_in = (drawn.is_none() && language != audio_lang)
                .then(|| item.and_then(|t| t.subs.iter().chain(&t.audio).find(|s| metadata::lang_matches(language, &s.lang_code))))
                .flatten();
            sub_layout::forced_only_readout(drawn, stand_in.or(audio))
        })
    }

    /// Re-read the playing item's external subtitles for the Search page ([`Self::item_sidecars`]).
    fn read_item_sidecars(&mut self, meta: metadata::MetadataView<'_>) {
        self.item_sidecars =
            tracks(meta).map(|t| t.subs.iter().filter(|s| s.external).cloned().collect()).unwrap_or_default();
    }

    /// The Subtitles root's rebuild signature for `active`, read fresh off the route and the
    /// item. [`Self::layout`] stores the same value it builds from.
    fn sub_sig_for(
        &self,
        ps: &plx_media::route::PlaybackSession,
        meta: metadata::MetadataView<'_>,
        active: c_int,
        forced_only: Option<String>,
    ) -> SubSig {
        let item = tracks(meta);
        let offered = visible_subs(ps, meta);
        let subs = item
            .map(|t| t.subs.iter().enumerate().map(|(i, s)| (s.id, offered.contains(&i))).collect())
            .unwrap_or_default();
        let active_sub = item.and_then(|t| t.subs.get(usize::try_from(active).ok()?));
        let renderer = active_sub.map_or(SubRenderer::Text, |s| SubRenderer::of_codec(&s.codec));
        let takes_colour = active_sub.map_or(true, |s| plx_media::player::subtitle_takes_colour(ps, &s.codec));
        let (_, enhancement, _, effect) = Self::enh_state(ps);
        SubSig {
            subs,
            active,
            renderer,
            takes_colour,
            transcoding: plx_media::route::is_transcoding(ps),
            presenter: plx_media::route::subtitle_presenter(ps),
            enhancement,
            effect,
            withheld: plx_media::route::cur_subtitle_withheld(ps),
            transcoding_off: plx_media::route::cur_video_remux_only(ps),
            forced_only,
            lang: active_sub.map(|s| (s.lang_code.clone(), s.lang.clone())),
        }
    }

    /// The language entry of the Other languages model that [`LangId::stream`] names.
    fn other_lang(&self, stream: i64) -> Option<&OtherLang> {
        self.other.iter().find(|o| o.id.stream == stream)
    }

    /// The row that stands for a language on the Other languages page NOW: its direct pick row
    /// while it offers one track, its drill-in while it offers several. A language changes shape
    /// under a viewer (a sidecar becomes offered or leaves), and the row they were on must follow
    /// it, not be looked up in a shape that no longer exists. Any other id is returned unchanged.
    fn other_row_for(&self, id: TrackRow) -> TrackRow {
        let lang = match id {
            TrackRow::OpenLang(l) => self.other_lang(l.stream),
            TrackRow::Sub(i) => self.other.iter().find(|o| o.tracks.iter().any(|t| t.i == i)),
            _ => None,
        };
        lang.map_or(id, track_rows::other_lang_row)
    }

    /// Resolve a NAMED Subtitles-tab target to a TRACK, for the `/tmp/plxnative-menupick` trigger:
    /// `"track:N"` is the N-th (0-based) track in PAGE ORDER — the root's track rows first, then the
    /// Other languages page A-Z with a multi-track language expanded into its own ranked page —
    /// never Off, Timing or Style. It answers the track's index in the item's list, not a table
    /// row: a track behind Other languages has no row on the page that is showing, and
    /// [`Self::commit_sub_track`] commits by that index. A hand-written row number drifts every
    /// time the panel gains or loses a row (the `subtitle_text_srt` case picked row 3, which became
    /// the Style row); a position in this order cannot. `None` for an unrecognized name or an N past
    /// the last track.
    pub fn sub_track_for_target(&self, name: &str) -> Option<usize> {
        let n: usize = name.strip_prefix("track:")?.trim().parse().ok()?;
        self.root_tracks.iter().copied().chain(self.other.iter().flat_map(|o| o.tracks.iter().map(|t| t.i))).nth(n)
    }

    /// Commit the subtitle track at `i` in the item's list as the active one, exactly as OK on its
    /// row does ([`Self::on_ok`]): by the track's own index, wherever its row sits (the root, the
    /// Other languages page or a language page), so a caller that names a track never needs the row
    /// to be on the current page.
    pub fn commit_sub_track(&mut self, i: usize, meta: metadata::MetadataView<'_>) -> TrackOk {
        self.commit_sub(i as c_int, meta)
    }

    /// The subtitle commit behind OK on Off (`-1`) or on a track row: records the pick, and answers
    /// the commit. The commit is made whether or not the pick changed anything (the route
    /// republishes), but it carries a memo only when it DID: the panel opens on the checked row, so
    /// an OK there is closing the menu, not choosing, and an automatic pick (the ladder's Off, or
    /// its track) must not become the show's memory.
    fn commit_sub(&mut self, new_sub: c_int, meta: metadata::MetadataView<'_>) -> TrackOk {
        // Leaving Forced only is a change even onto the stream it drew (the forced track's own row)
        // or onto nothing (Off while no forced track matched): the index is the same, the state is
        // not.
        let changed = plx_media::route::subtitle_pick_changed(self.active_sub, new_sub, self.forced_only);
        self.active_sub = new_sub;
        self.forced_only = false;
        self.awaiting = true;
        // the client renderer takes the EMBEDDED-subtitle ordinal (what the demuxer
        // enumerates); an external pick has no demux ordinal — it is drawn by the sidecar
        // renderer on direct play, or burned
        let ridx = tracks(meta)
            .filter(|_| new_sub >= 0)
            .map(|t| metadata::sub_render_ordinal(&t.subs, new_sub as usize))
            .unwrap_or(-1);
        if changed {
            plx_telemetry::diag::event(plx_telemetry::diag::schema::DiagEvent::FeatureUsed {
                feature: plx_telemetry::diag::schema::Feature::SubtitleTrack,
            });
        }
        let sidecar = tracks(meta)
            .filter(|_| new_sub >= 0)
            .and_then(|t| t.subs.get(new_sub as usize))
            .filter(|s| s.sidecar_renderable());
        TrackOk::Commit {
            commit: TrackCommit::Subtitle {
                render_ordinal: ridx,
                stream_id: self.sub_stream_id(meta),
                sidecar_key: sidecar.map(|s| s.key.clone()),
                sidecar_codec: sidecar.map(|s| s.codec.clone()).unwrap_or_default(),
                // Off is a choice of its own, remembered as Off; a track is remembered by what it
                // IS. A row with no stream behind it remembers nothing, and neither does a pick
                // that changed nothing.
                memo: if !changed {
                    None
                } else if new_sub < 0 {
                    Some(plx_plex::plex::session::prefs::SubtitleMemo::Off)
                } else {
                    tracks(meta)
                        .and_then(|t| t.subs.get(new_sub as usize))
                        .map(plx_media::route::memo_of_subtitle)
                },
            },
            keep_open: false,
        }
    }

    /// **OK on Forced only**: match the forced track for the audio that plays, commit it (or
    /// nothing, when the item has none) and hold the mode. The match is the route's own
    /// ([`plx_media::route::forced_only_pick`]) over the container's names, in the language the
    /// resolve would use: the audio's, else the one the session fell back to ([`Self::forced_lang`]).
    /// So the row and the next episode choose by one rule. The language remembered is the drawn
    /// track's, else that same language.
    ///
    /// **A pick of the row that is already the mode is not a choice**: the menu opens on the checked
    /// row, so OK there is how it is dismissed. It recommits what the route shows (that stream, or
    /// nothing), unchanged and with `changed: false`, and matches nothing again: a re-match could
    /// find no track where the resolve drew one (untagged audio drawn through the fallback), and
    /// turn the subtitle off.
    fn commit_forced_only(&mut self, meta: metadata::MetadataView<'_>) -> TrackOk {
        let changed = !self.forced_only;
        let item = tracks(meta);
        let audio = item.and_then(|t| t.audio.get(usize::try_from(self.active_audio).ok()?));
        let audio_lang = audio.map_or("", |a| a.lang_code.as_str());
        let picked = if changed {
            item.and_then(|t| {
                let names = plx_media::player::SHARED.track_names_lenient();
                plx_media::route::forced_only_pick(&t.subs, &names, audio_lang, &self.forced_lang)
            })
        } else {
            usize::try_from(self.active_sub).ok()
        };
        let drawn = item.and_then(|t| {
            let i = picked?;
            Some((i, metadata::sub_render_ordinal(&t.subs, i), t.subs.get(i)?))
        });
        let lang = drawn
            .map_or_else(|| plx_media::route::forced_only_language(audio_lang, &self.forced_lang), |(.., s)| s.lang_code.as_str())
            .to_string();
        self.active_sub = drawn.map_or(-1, |(i, ..)| i as c_int);
        self.forced_only = true;
        self.awaiting = true;
        if changed {
            self.forced_lang = lang.clone();
            plx_telemetry::diag::event(plx_telemetry::diag::schema::DiagEvent::FeatureUsed {
                feature: plx_telemetry::diag::schema::Feature::SubtitleTrack,
            });
        }
        TrackOk::Commit {
            commit: TrackCommit::SubtitleForcedOnly {
                render_ordinal: drawn.map_or(-1, |(_, ordinal, _)| ordinal),
                stream_id: drawn.map_or(0, |(.., s)| s.id),
                lang,
                changed,
            },
            keep_open: false,
        }
    }

    /// The rung of `field` the panel currently reads out and checks: one past the named rungs
    /// ([`StyleField::rungs`]) for a size or position set on Settings' subtitle style page that is
    /// none of them.
    fn current_rung(&self, field: StyleField) -> usize {
        match field {
            StyleField::Size => SubtitleSize::LADDER.iter().position(|s| *s == self.size).unwrap_or(field.rungs()),
            StyleField::Position => SubtitlePosition::PRESETS.iter().position(|p| *p == self.position).unwrap_or(field.rungs()),
            StyleField::Color => self.tone.index() as usize,
            StyleField::Font => self.font.index() as usize,
            StyleField::Edge => self.edge.index() as usize,
            StyleField::Background => self.background.index() as usize,
        }
    }

    /// What the Style page reads out for `field`, and a picker's label for the current value when it
    /// is none of the named rungs: its px.
    fn current_label(&self, field: StyleField) -> String {
        match field {
            StyleField::Size => subtitle_size_label(self.size),
            StyleField::Position => subtitle_position_label(self.position),
            StyleField::Color | StyleField::Font | StyleField::Edge | StyleField::Background => field.rung_label(self.current_rung(field)),
        }
    }

    /// The hits of the search on screen, or none.
    fn search_hits(&self) -> &[plx_data::subsearch::SubHit] {
        self.search.as_ref().map_or(&[], |s| s.hits.as_slice())
    }

    /// The Search page: the language row (and a retry row after a transport failure), then the
    /// results. With nothing to list the results section carries ONE line saying why — searching,
    /// none found, or the failure — so the empty answer and the fault never read alike, and no
    /// failure is ever drawn as an alarm (`ui/src/CLAUDE.md`: failure read-outs are never red).
    fn search_form(&self) -> TrackForm {
        use plx_data::subsearch::{DownloadPhase, SearchFailure, SearchStatus};
        use plx_os::i18n::msg;
        let Some(s) = self.search.as_ref() else { return Form::new() };
        let busy = s.download.busy();
        let lang = if s.lang.is_empty() { String::new() } else { plx_plex::plex::languages::label(&s.lang).to_string() };
        // a language change mid-download is refused by the store, so the row is inert meanwhile
        let mut top = FormSection::new("")
            .item(
                TrackRow::SearchLang,
                RowKind::Nav(TrackPage::SearchLanguage),
                (),
                Row::new(msg::widgets_tracks_search_language()).value(lang),
            )
            .disabled(busy);
        if s.failure == Some(SearchFailure::Transport) {
            top = top.item(TrackRow::SearchRetry, RowKind::Button, (), Row::new(msg::widgets_tracks_search_retry()));
        }
        let mut results = FormSection::new(msg::widgets_tracks_search_results());
        for (i, h) in s.hits.iter().enumerate() {
            let state = match &s.download {
                DownloadPhase::Sending { hit } | DownloadPhase::Waiting { hit, .. } if *hit == i => {
                    Some(msg::widgets_tracks_search_adding())
                }
                DownloadPhase::Installed { hit, .. } if *hit == i => Some(msg::widgets_tracks_search_added()),
                DownloadPhase::Unconfirmed { hit } if *hit == i => Some(msg::widgets_tracks_search_requested()),
                DownloadPhase::Failed { hit, .. } if *hit == i => Some(msg::widgets_tracks_search_add_failed()),
                // not this session's install, but the item already lists it: read it the same way
                _ if self.hit_on_item(h) => Some(msg::widgets_tracks_search_added()),
                _ => None,
            };
            let title = if h.title.is_empty() { h.language.clone() } else { h.title.clone() };
            let detail: Vec<&str> =
                [h.provider.as_str(), h.language.as_str()].into_iter().filter(|p| !p.is_empty()).collect();
            let mut row = Row::new(title).server_label();
            if !detail.is_empty() {
                row = row.detail(detail.join(" \u{b7} ")).server_detail();
            }
            if h.hearing_impaired {
                row = row.badge(Badge::Sdh);
            }
            if h.forced {
                row = row.badge(Badge::Forced);
            }
            if let Some(state) = state {
                row = row.value(state);
            }
            results = results.item(TrackRow::SearchHit(i), RowKind::Button, (), row).disabled(busy);
        }
        let status = match (s.status, s.failure) {
            (SearchStatus::Idle | SearchStatus::Searching, _) => Some(msg::widgets_tracks_search_searching()),
            (SearchStatus::Ready, _) if s.hits.is_empty() => Some(msg::widgets_tracks_search_none()),
            (SearchStatus::Failed, Some(SearchFailure::Denied)) => Some(msg::widgets_tracks_search_denied()),
            (SearchStatus::Failed, Some(SearchFailure::Missing)) => Some(msg::widgets_tracks_search_missing()),
            (SearchStatus::Failed, Some(SearchFailure::BadLanguage)) => {
                Some(msg::widgets_tracks_search_bad_language())
            }
            (SearchStatus::Failed, _) => Some(msg::widgets_tracks_search_failed()),
            _ => None,
        };
        if let Some(status) = status {
            results = results.note(status);
        }
        if matches!(s.download, DownloadPhase::Failed { .. }) {
            results = results.note(msg::widgets_tracks_search_add_failed_note());
        }
        Form::new().section(top).section(results)
    }

    /// The language page: every language the search can use, the one being searched checked.
    fn search_language_form(&self) -> TrackForm {
        let langs = search_languages();
        let lang = self.search.as_ref().map_or("", |s| s.lang.as_str());
        let current = langs.iter().position(|l| l.code == lang).map(TrackRow::LangChoice);
        let sec = langs.iter().enumerate().fold(FormSection::new(""), |sec, (i, l)| {
            sec.choice(TrackRow::LangChoice(i), (), Row::new(l.name), |id| Some(*id) == current)
        });
        Form::new().section(sec)
    }

    /// OK on a result: ask the store to install it, quoting the generation on screen so a press
    /// against a replaced result set (whose keys are dead) is refused there rather than sent.
    /// Inert while a download is busy, and on the row already installed or requested — or already
    /// on the item ([`Self::hit_on_item`]), which would list the subtitle twice.
    fn search_download(&self, i: usize) -> TrackOk {
        use plx_data::subsearch::DownloadPhase;
        let Some(s) = self.search.as_ref() else { return TrackOk::Inert };
        if s.download.busy() || i >= s.hits.len() || self.hit_on_item(&s.hits[i]) {
            return TrackOk::Inert;
        }
        if let DownloadPhase::Installed { hit, .. } | DownloadPhase::Unconfirmed { hit } = &s.download {
            if *hit == i {
                return TrackOk::Inert;
            }
        }
        TrackOk::Search(plx_data::subsearch::SubSearchCmd::Download { gen: s.gen, hit: i })
    }

    /// Does the playing item already carry this hit as a sidecar — the same release name and
    /// language, as [`metadata::Stream::is_sidecar_release`] reads them? Adding it again would list
    /// one subtitle twice, so such a row reads Added and is inert.
    fn hit_on_item(&self, h: &plx_data::subsearch::SubHit) -> bool {
        self.item_sidecars.iter().any(|s| s.is_sidecar_release(&h.title, &h.language_code))
    }

    /// **The auto-select**, once, by the panel that watched the download in flight: the subtitle as the playing item should list
    /// it, and the commit that makes it the active one — the SAME `TrackCommit::Subtitle` a pick on
    /// its row would produce, so it runs the existing chain (client-drawn sidecar on direct play, a
    /// server burn while transcoding) rather than a parallel one. The server has already selected
    /// it on its side (`docs/pms-api.md` §8); this is what makes OUR renderer draw it.
    pub fn take_search_commit(&mut self) -> Option<(metadata::Stream, TrackCommit)> {
        let s = self.search.as_ref()?;
        let plx_data::subsearch::DownloadPhase::Installed { hit, stream } = &s.download else { return None };
        if !std::mem::take(&mut self.search_watching) {
            return None;
        }
        let picked = s.hits.get(*hit);
        let sub = metadata::Stream {
            id: stream.id,
            key: stream.key.clone(),
            codec: stream.codec.clone(),
            lang: picked.map(|h| h.language.clone()).unwrap_or_default(),
            lang_code: stream.language_code.clone(),
            title: picked.map(|h| h.title.clone()).unwrap_or_default(),
            // the hit's own badges, so the row reads the same here as on the Search page
            sdh: picked.is_some_and(|h| h.hearing_impaired),
            forced: picked.is_some_and(|h| h.forced),
            external: true,
            ..Default::default()
        };
        let sidecar = sub.sidecar_renderable();
        let commit = TrackCommit::Subtitle {
            render_ordinal: -1,
            stream_id: stream.id,
            sidecar_key: sidecar.then(|| stream.key.clone()),
            sidecar_codec: if sidecar { stream.codec.clone() } else { String::new() },
            // A subtitle the viewer fetched is the viewer's pick too: remembered by what it is.
            memo: Some(plx_media::route::memo_of_subtitle(&sub)),
        };
        Some((sub, commit))
    }

    /// The search snapshot the panel holds — for the screen's auto-select step.
    pub fn search(&self) -> Option<&plx_data::subsearch::SubSearchSnapshot> {
        self.search.as_ref()
    }

    /// The Style page: one drill-in per field, each reading out its current value, then the Style editor
    /// row. Under an image or styled subtitle Size, Position, Edge, Background and Font are disabled (dim,
    /// focusable, inert) and one note names why: they are the synthesized text style's. Color stays pickable under every renderer: a gray tints any of them
    /// (`player_hud::subtitle_tint`); Yellow reaches a synthesized text track and the pure-white
    /// primaries of an authored ASS/SSA script (`plx_media::player::ass_ink`), never a picture. Where the
    /// media fact `takes_colour` says it cannot reach, [`Self::picker_form`] disables the Yellow rung and
    /// the note on this page says why.
    fn style_form(&self) -> TrackForm {
        let field_row = |field: StyleField| Row::new(field.label()).value(self.current_label(field));
        let reaches = self.renderer == SubRenderer::Text;
        let mut sec = FormSection::new("")
            .item(
                TrackRow::OpenField(StyleField::Size),
                RowKind::Nav(TrackPage::Picker(StyleField::Size)),
                (),
                field_row(StyleField::Size),
            )
            .disabled(!reaches)
            .item(
                TrackRow::OpenField(StyleField::Position),
                RowKind::Nav(TrackPage::Picker(StyleField::Position)),
                (),
                field_row(StyleField::Position),
            )
            .disabled(!reaches)
            .item(
                TrackRow::OpenField(StyleField::Color),
                RowKind::Nav(TrackPage::Picker(StyleField::Color)),
                (),
                field_row(StyleField::Color),
            )
            .item(
                TrackRow::OpenField(StyleField::Font),
                RowKind::Nav(TrackPage::Picker(StyleField::Font)),
                (),
                field_row(StyleField::Font),
            )
            .disabled(!reaches);
        // The picked face lacks the subtitle's letters: said right under the Font row as a wrapped
        // note, not a sub-line the row's value would cut, and not left to look broken. Only a
        // plain-text subtitle reaches the face, and its renderer has no note of its own.
        if let Some(language) = self.fallback_language(self.font).filter(|_| reaches) {
            sec = sec.note(plx_os::i18n::msg::widgets_tracks_style_font_fallback_note(language));
        }
        sec = sec
            .item(
                TrackRow::OpenField(StyleField::Edge),
                RowKind::Nav(TrackPage::Picker(StyleField::Edge)),
                (),
                field_row(StyleField::Edge),
            )
            .disabled(!reaches)
            .item(
                TrackRow::OpenField(StyleField::Background),
                RowKind::Nav(TrackPage::Picker(StyleField::Background)),
                (),
                field_row(StyleField::Background),
            )
            .disabled(!reaches);
        if let Some(note) = self.renderer.note(self.takes_colour) {
            sec = sec.note(note);
        }
        // The page where every setting is set over a still, a value between the rungs included: under
        // every renderer, since its Color reaches them all.
        let editor = FormSection::new("").item(TrackRow::StyleEditor, RowKind::Button, (), Row::new(plx_os::i18n::msg::settings_subtitle_style_editor()));
        Form::new().section(sec).section(editor)
    }

    /// A picker page: one choice per rung of `field`'s ladder, the current one checked.
    ///
    /// The Color picker under a subtitle the pick's colours cannot reach (`takes_colour` is false: a
    /// picture, or an ASS/SSA script with no pure-white style) shows those rungs DISABLED (the shared
    /// disabled-row state: dim, focusable, inert) with the reason as the page's note. The grays stay live
    /// (they tint any renderer), and the stored pick stays the checked rung and the saved preference: the
    /// page says the pick does not reach this subtitle, it never rewrites it.
    fn picker_form(&self, field: StyleField) -> TrackForm {
        let current = TrackRow::Choice(field, self.current_rung(field));
        let unreachable = |rung: usize| {
            field == StyleField::Color
                && !self.takes_colour
                && SubtitleTone::from_index(rung as u8).text_rgb8().is_some()
        };
        let mut sec = (0..field.rungs()).fold(FormSection::new(""), |sec, rung| {
            let row = Row::new(field.rung_label(rung));
            // a face that lacks the subtitle's letters says so on its own row
            let note = (field == StyleField::Font)
                .then(|| self.fallback_language(SubtitleFont::from_index(rung as u8)))
                .flatten()
                .map(plx_os::i18n::msg::widgets_tracks_style_font_fallback);
            let row = match note {
                Some(note) => row.detail(note),
                None => row,
            };
            sec.choice(TrackRow::Choice(field, rung), (), row, |id| *id == current).disabled(unreachable(rung))
        });
        // A size or position from Settings' subtitle style page that is none of the named rungs: its
        // px, checked, last.
        if self.current_rung(field) == field.rungs() {
            sec = sec.choice(current.clone(), (), Row::new(self.current_label(field)), |_| true);
        }
        if field == StyleField::Color && !self.takes_colour {
            if let Some(note) = self.renderer.note(false) {
                sec = sec.note(note);
            }
        }
        Form::new().section(sec)
    }

    /// The language of the subtitle on screen, named as the track list names it, when `font` lacks
    /// its letters, so libass draws them in the bundled Noto faces and the pick changes nothing for
    /// them (`None` when the face draws them, when nothing is known of the face, or with no subtitle on).
    fn fallback_language(&self, font: SubtitleFont) -> Option<&str> {
        let (tag, name) = self.sub_sig.as_ref()?.lang.as_ref()?;
        plx_media::player::text_style::falls_back(font, tag, self.system_face).then_some(if name.is_empty() { tag } else { name })
    }

    /// The plain-language reason a `Disabled` pair is drawn dim (owner direction, 2026-09-29): every
    /// gate but "no Plex Pass" now says why instead of vanishing.
    fn enh_reason_text(reason: plx_media::route::DisabledReason) -> String {
        use plx_media::route::DisabledReason;
        match reason {
            DisabledReason::NotAnalyzed => plx_os::i18n::msg::widgets_tracks_enh_reason_not_analyzed(),
            DisabledReason::DolbyVisionUnusable => plx_os::i18n::msg::widgets_tracks_enh_reason_dv_unusable(),
            DisabledReason::DolbyVisionSubtitle => plx_os::i18n::msg::widgets_tracks_enh_reason_dv_subtitle(),
            DisabledReason::NotOriginalQuality => plx_os::i18n::msg::widgets_tracks_enh_reason_quality(),
            DisabledReason::ForcedDirectPlay => plx_os::i18n::msg::widgets_tracks_enh_reason_forced(),
            DisabledReason::ServerConverting => plx_os::i18n::msg::widgets_tracks_enh_reason_converting(),
            DisabledReason::NotCopyable => plx_os::i18n::msg::widgets_tracks_enh_reason_not_copyable(),
            DisabledReason::ServerRefused => plx_os::i18n::msg::widgets_tracks_enh_reason_refused(),
        }
        .to_string()
    }

    /// The plain-language consequence note an `Offered` pair carries (M7) — `None` for the
    /// ordinary case (no subtitle on screen), since there is nothing to say.
    fn enh_note_text(
        route: plx_media::route::EnhancementRoute,
        subtitle_effect: plx_media::route::SubtitleEffect,
    ) -> Option<String> {
        use plx_media::route::{EnhancementRoute, SubtitleEffect};
        match route {
            EnhancementRoute::Burn => Some(plx_os::i18n::msg::widgets_tracks_enh_note_burn().to_string()),
            EnhancementRoute::Remux if subtitle_effect == SubtitleEffect::Sidecar => {
                Some(plx_os::i18n::msg::widgets_tracks_enh_note_sidecar().to_string())
            }
            EnhancementRoute::Remux => None,
        }
    }

    /// The Audio tab as a page ([`track_rows::audio_page`]): the track list, plus — whenever
    /// [`Self::enhance_shown`] is `Some` OR [`Self::enhance_disabled`] is `Some` (every gate but no Plex Pass is now a
    /// visible reason, owner direction 2026-09-29) — the Plex Pass DSP pair (enabled, or dim with their reason) and
    /// its optional consequence note. Mirrors [`Self::layout`] for the Subtitles tab.
    fn audio_page(&self, ps: &plx_media::route::PlaybackSession, meta: metadata::MetadataView<'_>) -> TrackPageOf {
        self.audio_page_for(
            ps,
            meta,
            (self.enhance_shown, self.enhance_route, self.enhance_disabled, self.enhance_subtitle_effect),
        )
    }

    /// [`Self::audio_page`] against an explicit enhancement answer ([`Self::enh_state`]'s shape),
    /// so the Audio root can be built while the menu shows Subtitles and has not stored one.
    fn audio_page_for(&self, ps: &plx_media::route::PlaybackSession, meta: metadata::MetadataView<'_>, enh: EnhState) -> TrackPageOf {
        let (enhance_shown, enhance_route, enhance_disabled, enhance_subtitle_effect) = enh;
        let item = tracks(meta);
        let audio: &[metadata::Stream] = item.map_or(&[], |t| t.audio.as_slice());
        // an item with no tracks lists no DSP pair either
        let dsp = match (item, enhance_shown, enhance_disabled) {
            (None, ..) | (_, None, None) => Dsp::Hidden,
            (_, Some(shown), _) => Dsp::Offered {
                shown,
                note: enhance_route.and_then(|route| Self::enh_note_text(route, enhance_subtitle_effect)),
            },
            (_, None, Some(reason)) => Dsp::Disabled { reason: Self::enh_reason_text(reason) },
        };
        let marks: Vec<AudioMark> = audio.iter().map(|s| audio_mark(ps, s)).collect();
        let names = plx_media::player::SHARED.track_names_lenient();
        track_rows::audio_page(&self.cx(self.mode_readout()), audio, &names, Some(&AudioRoute { dsp, marks: &marks }))
    }

    /// Build the Subtitles root from the CURRENT state — the one place the model
    /// (`metadata::sub_layout::sub_sections`) is asked, so what a row IS can never disagree with
    /// what was drawn. Also stores the [`SubSig`] and renderer the root is built from, for the
    /// poll and the Style page's locks.
    fn layout(&mut self, ps: &plx_media::route::PlaybackSession, meta: metadata::MetadataView<'_>) -> TrackPageOf {
        // M7 follow-up: while the live route is actually burning a subtitle in, Timing and Style
        // stay drawn (dim, with a reason) instead of being omitted the way an ordinary
        // non-enhancement transcode omits both — a viewer who turned the enhancement on must still
        // see why the control they had is gone, not just find it missing.
        // The Forced only read-out is made once: the signature keeps it and the page shows it.
        let forced_readout = Self::forced_readout(ps, meta, self.active_sub, self.forced_only);
        let sig = self.sub_sig_for(ps, meta, self.active_sub, forced_readout);
        self.renderer = sig.renderer;
        self.takes_colour = sig.takes_colour;
        self.sub_sig = Some(sig);
        let (page, model) = self.sub_root_page(
            ps, meta, self.sub_sig.as_ref().and_then(|sig| sig.forced_only.as_deref()),
        );
        self.root_tracks = model
            .sections
            .iter()
            .flat_map(|sec| &sec.rows)
            .filter_map(|row| match row {
                SubRow::Flat(t) | SubRow::InLanguage(t) => Some(t.i),
                _ => None,
            })
            .collect();
        self.other = model.other;
        page
    }

    /// The Subtitles root's page ([`track_rows::subtitles_page`], and the Search row after it) and the model it was
    /// built from, storing nothing: [`Self::layout`] keeps what it needs from the model, [`Self::warm_other_tab`]
    /// only draws the page.
    fn sub_root_page(
        &self, ps: &plx_media::route::PlaybackSession, meta: metadata::MetadataView<'_>, forced: Option<&str>,
    ) -> (TrackPageOf, SubModel) {
        let presenter = plx_media::route::subtitle_presenter(ps);
        let burn = match presenter {
            plx_media::route::SubtitlePresenter::ServerBurn(why) => Some(why),
            _ => None,
        };
        // Timing/Style apply to a subtitle the app draws (direct play, or over a remux) and are
        // shown dimmed with the reason when the server burns it; a transcode with none selected
        // omits them.
        let show_timing = !plx_media::route::is_transcoding(ps)
            || presenter != plx_media::route::SubtitlePresenter::None;
        let model = self.sub_model(ps, meta, show_timing);
        let route = SubtitleRoute {
            offset_ms: self.offset_ms,
            burn,
            withheld: plx_media::route::cur_subtitle_withheld(ps),
            transcoding_off: plx_media::route::cur_video_remux_only(ps),
        };
        let mut page = track_rows::subtitles_page(&self.cx(forced), &model, Some(&route));
        if self.search.is_some() {
            // offered on direct play AND during a transcode: a downloaded sidecar is drawn by the
            // client on one and burned by the server on the other, so it reaches the picture either way
            page.form = page.form.section(FormSection::new("").item(
                TrackRow::OpenSearch,
                RowKind::Nav(TrackPage::Search),
                (),
                Row::new(plx_os::i18n::msg::widgets_tracks_search_open()),
            ));
        }
        (page, model)
    }

    /// The Subtitles model for the current item and route — the one place the root and the pages
    /// behind it are asked for, so what the root's Other languages row promises and what its page
    /// lists come from the same answer.
    fn sub_model(&self, ps: &plx_media::route::PlaybackSession, meta: metadata::MetadataView<'_>, show_timing: bool) -> SubModel {
        let subs: &[metadata::Stream] = tracks(meta).map(|t| t.subs.as_slice()).unwrap_or(&[]);
        let offered = visible_subs(ps, meta);
        let names = plx_media::player::SHARED.track_names_lenient();
        sub_layout::sub_sections(subs, &offered, &names, &self.yours, show_timing)
    }

    /// The [`TrackRow::Boost`]/[`TrackRow::Loudness`] pair's three inputs, read fresh
    /// off the live route in one place — [`Self::rebuild`] and [`Self::update`] both need exactly
    /// this triple, and computing it once here keeps them from independently re-deriving it (and
    /// risking disagreement).
    fn enh_state(ps: &plx_media::route::PlaybackSession) -> EnhState {
        use plx_media::route::EnhancementAvailability;
        let subtitle_effect = plx_media::route::live_subtitle_effect(ps);
        match plx_media::route::menu_enhancement_availability(ps) {
            EnhancementAvailability::Hidden => (None, None, None, subtitle_effect),
            EnhancementAvailability::Offered(route) => (
                Some(plx_media::route::displayed_audio_enhancements(ps)),
                Some(route),
                None,
                subtitle_effect,
            ),
            EnhancementAvailability::Disabled(reason) => (None, None, Some(reason), subtitle_effect),
        }
    }
}

impl TrackMenuState {
    /// Build the menu focused on `tab` (0=Audio, 1=Subtitles) — the on-screen audio/subs icons
    /// pick a specific tab this way; the plain open path passes 0. `yours` is "your languages" in
    /// preference order (pref, playing audio, current subtitle) — see [`Self::yours`].
    pub fn new(
        ps: &plx_media::route::PlaybackSession,
        meta: metadata::MetadataView<'_>,
        tab: c_int,
        yours: Vec<String>,
    ) -> Self {
        Self::new_with(ps, meta, tab, yours, false)
    }

    /// [`Self::new`], with the Subtitles root offering *Search subtitles* from its FIRST build when
    /// `offer_search` — the host can run the search. Offering it later, from a tick, would rebuild
    /// the root under a live panel; a closing panel's refresh is what kept a fading Tracks surface
    /// alive past its hand-off (`tracks_to_timing_hands_off_without_stacking_a_second_surface`).
    pub fn new_with(
        ps: &plx_media::route::PlaybackSession,
        meta: metadata::MetadataView<'_>,
        tab: c_int,
        yours: Vec<String>,
        offer_search: bool,
    ) -> Self {
        Self::new_with_preferences(ps, meta, tab, yours, offer_search, StylePrefs::default(), None,
            crate::player_hud::classic::ctrl_row_hit_rect())
    }

    /// [`Self::new_with`] with the caption preferences the Style page reads out, and the rect `anchor` of the control
    /// (widened to the end of its segment) the menu hangs from, as the player screen hands it over: the openers of one
    /// segment share the panel's edge. The anchor is the host's for the menu's whole life ([`Host::Video`]); the plain
    /// opens hang from the HUD's own control row, whose right edge is `CTRL_RIGHT`.
    pub fn new_with_preferences(
        ps: &plx_media::route::PlaybackSession,
        meta: metadata::MetadataView<'_>,
        tab: c_int,
        yours: Vec<String>,
        offer_search: bool,
        prefs: StylePrefs,
        system_face: Option<plx_media::player::text_style::Drawn>,
        anchor: Rect,
    ) -> Self {
        let StylePrefs { size, position, font, edge, background } = prefs;
        let core = TrackCore {
            tab,
            active_audio: 0,
            active_sub: -1,
            awaiting: false,
            forced_only: false,
            forced_lang: String::new(),
            offset_ms: plx_media::player::subtitle_offset_ms(),
            tone: plx_media::player::subtitle_tone(),
            size,
            position,
            font,
            edge,
            background,
            system_face,
            renderer: SubRenderer::Text,
            takes_colour: true,
            sub_sig: None,
            other: Vec::new(),
            root_tracks: Vec::new(),
            yours,
            enhance_shown: None,
            enhance_route: None,
            enhance_disabled: None,
            enhance_subtitle_effect: plx_media::route::SubtitleEffect::None,
            sticky_audio_target: None,
            search: offer_search.then(|| plx_data::subsearch::SubSearchSnapshot::idle(0)),
            search_watching: false,
            item_sidecars: Vec::new(),
        };
        // both tabs' pages are choices with sub-lines: a picker (HEADLINE rows)
        let menu = Menu::new(host(anchor), Class::Picker, BAND_BASE);
        let mut s = TrackMenuState { core, menu, background_owner: None };
        s.sync_item(ps, meta);
        s.rebuild(ps, meta, tab);
        s
    }

    /// **The one menu component** this panel is: the form, the stack of pages, the card and its motion
    /// ([`plx_ui::menu::Menu`]), for the host to draw, to prewarm and to ask for focus.
    pub fn menu(&self) -> &Menu<TrackPage, TrackRow, ()> {
        &self.menu
    }

    /// Enable the shared morph animation from the player HUD button `opener`.
    pub fn set_morph_opener(&mut self, opener: Rect, fill: Option<[f32; 4]>) {
        self.menu.set_video_morph(opener, fill);
    }

    /// Track the live drawn rect of the HUD button this menu morphed from (`Screen::opener_rect`).
    pub fn track_opener(&mut self, drawn: Rect) {
        self.menu.track_opener(drawn);
    }

    /// The highlighted row, for the focus probe (`crate::focusprobe`) — a READ of the cursor the
    /// key ladder moves, and the reason it exists: `app.rs`'s UP/DOWN arm for this panel changes
    /// nothing else, so without this the fingerprint records the panel opening and closing and
    /// nothing between.
    pub fn sel(&self) -> i32 {
        self.menu.form().table.sel
    }

    /// **The replay canon** of this panel: the tab, the page path (each pushed page and the row
    /// that opened it) and the selected row's [`RowKey`] — not its index, which moves when a row
    /// is added above it. `screens::player::overlay` writes this in place of the bare row index, so
    /// a replay tells Subtitles from Audio, the root from a Style page, and two return stacks
    /// apart.
    pub fn canon(&self, c: &mut Canon) {
        c.u32(self.tab as u32);
        self.menu.stack_canon(c, TrackPage::code, |r| r.key().0);
        let form = self.menu.form();
        c.u32(form.key_at(form.table.sel.max(0) as usize).map_or(u32::MAX, |k| k.0));
    }

    /// What the `submenuosc` trigger needs to choose its next key: the tab (0 Audio, 1 Subtitles),
    /// how many pages are pushed above the root, and whether the root offers Other languages.
    pub fn osc_probe(&self) -> (c_int, usize, bool) {
        (self.tab, self.menu.depth(), self.menu.form().index_of(&TrackRow::OpenOther).is_some())
    }

    /// The pages pushed above the Subtitles root, outermost first, for tests and probes.
    #[cfg(any(test, feature = "test-support"))]
    pub fn page_path(&self) -> Vec<TrackPage> {
        self.menu.pages().map(|s| s.page).collect()
    }

    /// The highlighted row's id (`None` on a note or an empty list).
    #[cfg(any(test, feature = "test-support"))]
    pub fn selected_id(&self) -> Option<TrackRow> {
        self.menu.form().selected_id().copied()
    }

    /// The focusable rows at the current tab, in drawn order, by identity — for a test that needs
    /// to name a row without duplicating this layout by hand (`screens::player::overlay_tests`'s
    /// Timing hand-off test).
    #[cfg(any(test, feature = "test-support"))]
    pub fn ids(&self) -> Vec<TrackRow> {
        let form = self.menu.form();
        (0..form.table.n_rows() as usize).filter_map(|i| form.id_at(i).copied()).collect()
    }

    /// Every focusable row's focus element, in drawn order.
    #[cfg(any(test, feature = "test-support"))]
    pub fn keys(&self) -> Vec<u32> {
        self.ids().iter().map(|id| id.key().0).collect()
    }

    /// The focus element (a row's [`RowKey`] number) of the row `id` names, if this tab has it.
    #[cfg(any(test, feature = "test-support"))]
    pub fn key_of(&self, id: TrackRow) -> Option<u32> {
        self.menu.form().index_of(&id).map(|_| id.key().0)
    }

    /// Move focus onto the row `id` names (a test's, or the `submenuosc` trigger's, way of
    /// pressing DOWN to it); `false` when this tab has no such row.
    pub fn focus_id(&mut self, id: TrackRow) -> bool {
        self.step_pages(Event::Focused(id.key().0));
        self.menu.form().selected_id() == Some(&id)
    }

    /// The Subtitles tab's half of the live poll `Self::update` runs every tick, mirroring the
    /// Audio tab's own `enh_state` poll just above it. Issue #309's field report: a subtitle pick
    /// that reroutes the play to (or away from) the enhancement's own Burn lands `active_sub`
    /// at once (`Self::on_ok`'s own optimistic write), but the server-burn lock (`server_burn_built`) can only become true
    /// once the Burn's `/decision` round trip actually answers (`route::decision::request_retranscode`
    /// on a `route::flight` worker, a real network call) — seconds later. A panel that stays open across that window (the
    /// diagnostic `screens::player::overlay::pick_track_row` trigger deliberately does, "so a
    /// capture can show the picked track") was built and never touched again, so its drawn
    /// checkmark and its Style/Timing dim state both kept whatever `Self::layout` baked at open,
    /// disagreeing with the route by the time a capture actually looked at it. `rebuild`'s own
    /// subtitle arm always re-homes the cursor onto the checked row — correct for an open or a tab
    /// switch, wrong for a background poll that must not steal focus from wherever the viewer's
    /// cursor actually is (the exact focus-desync class `refresh_audio`'s doc names)
    /// — so this refreshes the form, which restores the current row by [`TrackRow`] in the
    /// freshly built list instead of snapping to the active track, the same fix `refresh_audio` applies for the Audio
    /// tab's own poll.
    ///
    /// A pick the route has not reported yet ([`TrackCore::awaiting`]) stands in for the session's
    /// answer until the two agree, so the check never snaps back to the pre-pick row.
    ///
    /// **It rebuilds on a [`SubSig`] change**, not on the two values it once compared: the subs
    /// list, the active index, the renderer kind, transcoding, and the enhancement route and
    /// subtitle effect. On the root that is a refresh in place. ON A SUB-PAGE the page is refreshed in
    /// place too (focus kept by id) and popped to the root only when its availability no longer
    /// holds ([`SubSig::page_availability`]: the renderer, or whether Style is shown / locked), so a
    /// Style page never outlives the renderer or the lock its Size and Position rows were built for
    /// while a track list or enhancement change it does not read leaves it alone.
    fn poll_subtitle_state(&mut self, ps: &plx_media::route::PlaybackSession, meta: metadata::MetadataView<'_>) {
        let live = (TrackCore::derive_active_sub(ps, meta), TrackCore::derive_forced_only(ps));
        self.awaiting &= live != (self.active_sub, self.forced_only);
        let (live_sub, live_forced) = if self.awaiting { (self.active_sub, self.forced_only) } else { live };
        let live_lang = plx_media::route::forced_only_lang(ps);
        if self.forced_lang != live_lang {
            self.forced_lang = live_lang.to_string();
        }
        let sig = self.sub_sig_for(ps, meta, live_sub, TrackCore::forced_readout(ps, meta, live_sub, live_forced));
        if self.sub_sig.as_ref() == Some(&sig) {
            return;
        }
        self.active_sub = live_sub;
        self.forced_only = live_forced;
        self.read_item_sidecars(meta);
        if self.menu.depth() == 0 {
            // a refresh in place: not the viewer's row any more (its track left the offered list), the checked row
            // (the root's `initial`, [`TrackCore::build`])
            self.step_full(ps, meta, Event::Refresh { keep: None }, RootCtx::default());
            return;
        }
        // the pages' own data is read BEFORE judging them: a language whose entry is gone is as
        // unavailable as a changed renderer
        self.other = self.sub_model(ps, meta, true).other;
        let availability_moved =
            self.sub_sig.as_ref().is_some_and(|built| built.page_availability() != sig.page_availability());
        if availability_moved || !self.pages_hold() {
            // The page was opened on a root that no longer holds (the renderer changed under
            // Size/Position, a burn landed or left, the language it lists left the offered list):
            // pop to the root with no slide, restoring the opener and scroll the stack saved at its first push (a
            // refresh that can build no page above the root, [`Event::Refresh`])
            self.step_full(ps, meta, Event::Refresh { keep: None }, RootCtx { drop_pages: true, ..RootCtx::default() });
        } else {
            // The page still holds: remember what the root is now built from (the pop back
            // rebuilds it) and refresh this page in place, focus kept by id. The media fact the Color
            // rungs are dimmed by (an ASS header arriving after the page opened) moves without
            // changing the page's availability, so it is taken here.
            self.takes_colour = sig.takes_colour;
            self.sub_sig = Some(sig);
            if let Some(page) = self.menu.top() {
                // a language can change shape under the viewer (one track <-> several): the row
                // they were on follows it to its new one
                let prefer = (page == TrackPage::OtherLanguages)
                    .then(|| self.menu.form().selected_id().map(|id| self.other_row_for(*id)))
                    .flatten();
                self.step_pages(Event::Refresh { keep: prefer });
            }
        }
    }

    /// Does every pushed page still have what it lists? An Other languages page needs a language
    /// to list; a language page needs ITS language (the same [`LangId`], whatever its tracks'
    /// positions are now) still offered, with however many tracks it has left.
    fn pages_hold(&self) -> bool {
        self.menu.pages().all(|saved| match saved.page {
            TrackPage::OtherLanguages => !self.other.is_empty(),
            TrackPage::Language(stream) => self.other_lang(stream).is_some(),
            TrackPage::Style | TrackPage::Picker(_) => true,
            // its listing is the search's, not the item's: the download's own stream landing must
            // not pop the page the viewer is watching it on
            TrackPage::Search | TrackPage::SearchLanguage => self.search.is_some(),
        })
    }

    /// Focus an ABSOLUTE table row — the /tmp/plxnative-menupick trigger's contract ("row N"), the
    /// one dev-only entry that speaks positions (the named targets below do not). The interactive
    /// path always moves relatively; this exists because the initial focus is the ACTIVE row
    /// (derived from playback state), so a relative walk from it would land elsewhere.
    pub fn focus_row(&mut self, row: c_int) {
        if let Some(key) = usize::try_from(row).ok().and_then(|i| self.menu.form().key_at(i)) {
            self.step_pages(Event::Focused(key.0));
        }
    }

    /// Resolve a NAMED Audio-tab target (`"boost"`/`"loudness"`) to its absolute table row, for
    /// the `/tmp/plxnative-menupick` trigger's named form — an alternative to a row number hand-
    /// derived from the item's track count, which is exactly the issue #266 PR4 bug: this harness
    /// once hardcoded the Normalize Loudness row from a WRONG assumed track count. Reading it back
    /// through the form, the same identities [`Self::on_ok`] dispatches on, means the name
    /// is correct however many tracks the item actually has. `None` when `name` is unrecognized,
    /// or recognized but not currently built (the DSP toggle rows are not offered right now).
    pub fn row_for_audio_target(&self, name: &str) -> Option<c_int> {
        let target = match name {
            "boost" => TrackRow::Boost,
            "loudness" => TrackRow::Loudness,
            _ => return None,
        };
        self.menu.form().index_of(&target).map(|i| i as c_int)
    }

    /// Show `tab` (0=Audio, 1=Subtitles) on a menu that is ALREADY open — the second disc pressed
    /// while the first one's tab is showing. Same body as the LEFT/RIGHT arm below, which is why
    /// that arm calls this rather than repeating it.
    pub fn focus_tab(&mut self, ps: &plx_media::route::PlaybackSession, meta: metadata::MetadataView<'_>, tab: c_int) {
        if tab != self.tab {
            self.tab = tab;
            self.rebuild(ps, meta, tab); // swap the whole list → snap the pill, no long glide
        }
    }

    /// **The one entry of a key, a click or a focus move** ([`Event`]): the screen feeds the panel what the viewer did
    /// and acts on the answer. OK (or a click) on the row `key` commits it as the active track for its tab, opens its
    /// page or says what the screen is to do ([`TrackOk`]); BACK and LEFT pop a page, RIGHT enters a Nav row, and a key
    /// the menu has no meaning for is [`TrackOk::Edge`], which the screen spends on the tab switch
    /// ([`Self::focus_tab`]). The title band's key pops. Dismissing the panel afterward is the container's job, not
    /// this method's; the answer says whether it should.
    pub fn step(
        &mut self,
        ps: &plx_media::route::PlaybackSession,
        meta: metadata::MetadataView<'_>,
        ev: Event<'_, TrackRow>,
    ) -> TrackOk {
        let out = match ev {
            Event::Ok(key) if key != TITLE_KEY => return self.ok(key, ps, meta),
            // lifecycle / focus events ask for no page, so they need no session
            Event::Opening | Event::Closing | Event::Focused(_) => self.step_pages(ev),
            ev => self.step_full(ps, meta, ev, RootCtx::default()),
        };
        match out {
            Out::Moved => TrackOk::Navigated,
            Out::Dismiss => TrackOk::Dismiss,
            Out::Edge => TrackOk::Edge,
            Out::Stay | Out::Picked(()) | Out::Stepped(..) => TrackOk::Inert,
        }
    }

    /// OK on the row `key`. The row is read back by its [`TrackRow`] (never by position), and a row the form declared
    /// DISABLED (the dim Timing/Style under a live burn, a Size/Position row the renderer cannot reach) is inert at the
    /// form layer.
    fn ok(&mut self, key: u32, ps: &plx_media::route::PlaybackSession, meta: metadata::MetadataView<'_>) -> TrackOk {
        let tab = self.tab;
        let cursor = Some(key);
        let focused = self.menu.id_of(key).copied();
        if tab == 0 {
            // The two Plex Pass DSP rows (issue #266), after the audio tracks — see
            // `track_rows::audio_page`, which declares them beside the tracks, so a track pick below is
            // never mistaken for one of these by position arithmetic.
            return match focused {
                // A `Disabled` pair is drawn dim, reading Off, and OK on it is a no-op — same
                // "focusable but inert" shape `TrackRow::Timing` already uses while subtitles are
                // Off. (The footnote under the pair is an inert slot: no key, never focused.)
                Some(TrackRow::Boost | TrackRow::Loudness) if self.enhance_disabled.is_some() => {
                    TrackOk::Inert
                }
                target @ (Some(TrackRow::Boost) | Some(TrackRow::Loudness)) => {
                    let mut a = self.enhance_shown.unwrap_or(plx_plex::plex::AudioEnhancements::NONE);
                    if target == Some(TrackRow::Boost) {
                        a.boost_dialog = !a.boost_dialog;
                    } else {
                        a.normalize_loudness = !a.normalize_loudness;
                    }
                    self.enhance_shown = Some(a);
                    // the switch reads its new state at once, before the route settles it: the page is built again from
                    // it, the cursor kept on the row
                    self.step_full(ps, meta, Event::Refresh { keep: target }, RootCtx { audio_keep: target, ..RootCtx::default() });
                    plx_telemetry::diag::event(plx_telemetry::diag::schema::DiagEvent::FeatureUsed {
                        feature: plx_telemetry::diag::schema::Feature::AudioEnhancement,
                    });
                    TrackOk::Commit { commit: TrackCommit::AudioEnhancement(a), keep_open: true }
                }
                Some(TrackRow::Audio(i)) => {
                    let pick = i as c_int;
                    let changed = self.active_audio != pick;
                    self.active_audio = pick;
                    if changed {
                        // the menu only reports the pick — native-switch vs re-transcode is
                        // route's policy. The demuxer-facing index is the CONTAINER ordinal
                        // (audio_ordinal), not the row.
                        if let Some(s) = tracks(meta).and_then(|t| t.audio.get(i)) {
                            let ord = tracks(meta)
                                .map(|t| metadata::audio_ordinal(&t.audio, i))
                                .unwrap_or(pick);
                            plx_telemetry::diag::event(plx_telemetry::diag::schema::DiagEvent::FeatureUsed {
                                feature: plx_telemetry::diag::schema::Feature::AudioTrack,
                            });
                            return TrackOk::Commit {
                                commit: TrackCommit::Audio {
                                    carried: plx_media::route::CarriedAudio::from_stream(s, ord),
                                    memo: tracks(meta).and_then(|t| plx_media::route::memo_of_audio(&t.audio, i)),
                                },
                                keep_open: false,
                            };
                        }
                    }
                    TrackOk::Dismiss
                }
                _ => TrackOk::Dismiss,
            };
        }

        let (Some(id), Some(key)) = (focused, cursor) else { return TrackOk::Inert };
        match self.step_pages(Event::Ok(key)) {
            // M7 follow-up: while the live route is actually burning a subtitle into the picture,
            // Timing and Style are declared disabled (`Self::layout`) — the text is already in
            // the pixels — and so are Size/Position under an image or styled subtitle: OK on any
            // of them is a no-op, and so is OK on a row with no action.
            Out::Stay | Out::Dismiss | Out::Edge | Out::Stepped(..) => return TrackOk::Inert,
            // a Nav row opened its page
            Out::Moved => return TrackOk::Navigated,
            Out::Picked(()) => {}
        }
        match id {
            TrackRow::Choice(field, rung) => self.pick_style(field, rung),
            TrackRow::StyleEditor => TrackOk::OpenStyle,
            // Read LIVE, not from the form: a pick in this same open (`active_sub` written below,
            // no rebuild) must make the next OK on Timing open the capsule.
            TrackRow::Timing if self.active_sub >= 0 => TrackOk::OpenTiming,
            TrackRow::Timing => TrackOk::Inert, // dim and inert while subtitles are Off
            TrackRow::SubOff => self.commit_sub(-1, meta),
            TrackRow::SubForcedOnly => self.commit_forced_only(meta),
            TrackRow::Sub(i) => self.commit_sub(i as c_int, meta),
            TrackRow::SearchHit(i) => self.search_download(i),
            TrackRow::SearchRetry => TrackOk::Search(plx_data::subsearch::SubSearchCmd::Retry),
            TrackRow::LangChoice(i) => self.pick_search_language(i),
            _ => TrackOk::Inert,
        }
    }

    /// A Style picker's pick: the field's new rung, committed live, the panel and page staying so a
    /// run of picks is felt at once. The page's checkmark moves by refreshing it in place (scroll
    /// and focus kept). The already-checked rung is inert: nothing changes, nothing is written.
    fn pick_style(&mut self, field: StyleField, rung: usize) -> TrackOk {
        let commit = match field {
            StyleField::Size => {
                // past the named rungs is the current value itself (a style-page size): nothing to write
                let Some(size) = SubtitleSize::LADDER.get(rung).copied().filter(|s| *s != self.size) else {
                    return TrackOk::Inert;
                };
                self.size = size;
                TrackCommit::SubtitleSize(size)
            }
            StyleField::Position => {
                let Some(position) = SubtitlePosition::PRESETS.get(rung).copied().filter(|p| *p != self.position) else {
                    return TrackOk::Inert;
                };
                self.position = position;
                TrackCommit::SubtitlePosition(position)
            }
            StyleField::Font => {
                let font = SubtitleFont::from_index(rung as u8);
                if font == self.font {
                    return TrackOk::Inert;
                }
                self.font = font;
                TrackCommit::SubtitleFont(font)
            }
            StyleField::Edge => {
                let edge = SubtitleEdge::from_index(rung as u8);
                if edge == self.edge {
                    return TrackOk::Inert;
                }
                self.edge = edge;
                TrackCommit::SubtitleEdge(edge)
            }
            StyleField::Background => {
                let background = SubtitleBackground::from_index(rung as u8);
                if background == self.background {
                    return TrackOk::Inert;
                }
                self.background = background;
                TrackCommit::SubtitleBackground(background)
            }
            StyleField::Color => {
                let tone = SubtitleTone::from_index(rung as u8);
                if tone == self.tone {
                    return TrackOk::Inert;
                }
                self.tone = tone;
                TrackCommit::SubtitleTone(tone)
            }
        };
        // the page's checkmark moves: refreshed in place, scroll and focus kept
        if self.menu.top().is_some() {
            self.step_pages(Event::Refresh { keep: None });
        }
        TrackOk::Commit { commit, keep_open: true }
    }

    /// OK on a language: back to the Search page, searching in it. The panel's copy of the search
    /// reads "searching" at once, so the old language's results never sit under the new one's name
    /// while the store is still asking.
    fn pick_search_language(&mut self, i: usize) -> TrackOk {
        let Some(lang) = search_languages().get(i).map(|l| l.code) else { return TrackOk::Inert };
        let Some(s) = self.search.as_mut() else { return TrackOk::Inert };
        if s.lang == lang {
            return TrackOk::Inert;
        }
        s.lang = lang.to_string();
        s.hits.clear();
        s.failure = None;
        s.status = plx_data::subsearch::SearchStatus::Searching;
        self.pop_to_page();
        TrackOk::Search(plx_data::subsearch::SubSearchCmd::SetLanguage(lang.to_string()))
    }

    /// Pop the top page onto the PAGE beneath it (never onto the root, which needs the session to
    /// rebuild). `false`, leaving the stack as it was, when the root is beneath.
    fn pop_to_page(&mut self) -> bool {
        match self.menu.depth() {
            0 | 1 => false,
            n => matches!(self.step_pages(Event::PopTo(n - 1)), Out::Moved),
        }
    }

    /// **Publish the subtitle search to the panel**, from the screen, once a frame. Whether the
    /// search is OFFERED is fixed when the panel is built ([`Self::new_with`]); a panel built
    /// without the offer ignores this, so the root is never rebuilt under a live — or closing —
    /// panel. A change refreshes the Search or language page in place, focus kept by id, so a
    /// landing never moves the row the viewer is on.
    pub fn set_search(&mut self, search: plx_data::subsearch::SubSearchSnapshot) {
        if self.search.is_none() || self.search.as_ref() == Some(&search) {
            return;
        }
        if search.download.busy() {
            self.search_watching = true;
        }
        self.search = Some(search);
        // refreshed in place, focus kept by id (else the page's own initial row)
        if let Some(TrackPage::Search | TrackPage::SearchLanguage) = self.menu.top() {
            self.step_pages(Event::Refresh { keep: None });
        }
    }

    /// Is the viewer on the Search pages? The screen opens the search only then, so merely opening
    /// the menu never puts a query to the server's subtitle agent.
    pub fn wants_search(&self) -> bool {
        self.menu.pages().any(|saved| matches!(saved.page, TrackPage::Search | TrackPage::SearchLanguage))
    }

    /// One step of the menu machine for an event that never asks for the ROOT's rows (a push, a refresh of a pushed
    /// page, a pop onto a page): the pages are built from the panel's own read-outs, no session in hand.
    fn step_pages(&mut self, ev: Event<'_, TrackRow>) -> Out<()> {
        let core = &mut self.core;
        self.menu.step(ev, &mut |page| page.map(|page| core.build_page(page)))
    }

    /// One step of the menu machine, the root built from the session and the item.
    fn step_full(
        &mut self,
        ps: &plx_media::route::PlaybackSession,
        meta: metadata::MetadataView<'_>,
        ev: Event<'_, TrackRow>,
        ctx: RootCtx,
    ) -> Out<()> {
        let core = &mut self.core;
        self.menu.step(ev, &mut |page| match page {
            Some(_) if ctx.drop_pages => None,
            Some(page) => Some(core.build_page(page)),
            None => Some(core.build_root(ps, meta, ctx.audio_keep)),
        })
    }

    /// **An open or a tab switch**: the tab's root replaces the page showing and the stack is cleared; the card resizes to
    /// it, the content just stops sliding ([`Event::ReplaceRoot`] with no slide).
    fn rebuild(&mut self, ps: &plx_media::route::PlaybackSession, meta: metadata::MetadataView<'_>, tab: c_int) {
        if tab == 0 {
            let (shown, route, disabled, subtitle_effect) = TrackCore::enh_state(ps);
            self.rebuild_audio(ps, shown, route, disabled, subtitle_effect, meta, true);
        } else {
            // the root lands on the checked row ([`TrackCore::build_root`])
            self.step_full(ps, meta, Event::ReplaceRoot { slide: None }, RootCtx::default());
        }
    }

    /// The Audio tab's half of [`Self::rebuild`], taking the offer/displayed answer rather than
    /// recomputing it — `update`'s per-frame poll already has it fresh, and handing it here keeps
    /// [`TrackCore::enh_state`] to exactly one call per rebuild instead of two. `replace` is an open or a tab switch (the
    /// root is replaced); else it is the live poll's refresh in place.
    ///
    /// **Preserves the focused row by its [`TrackRow`] identity** rather than always
    /// snapping to the checked track — the fix for a reported focus desync: `update`'s live poll
    /// calls this every time the route's enhancement answer changes (the server settling an
    /// optimistic Boost/Loudness flip, or a mid-play route change), and that used to re-home
    /// the table's cursor (and the drawn pill) onto the active-audio row unconditionally. The
    /// ENGINE's own cursor only ever moves in response to a `FocusMoved`
    /// (`screens::player::overlay::PlayerOverlayScreen::step`'s write via [`Self::focus_key`]), and
    /// a poll-driven rebuild fires no such event — so the highlight jumped to the checked language
    /// row while the engine's focus stayed on the toggle row the viewer was actually on, and the
    /// next UP/DOWN/OK acted on a row nothing showed as selected. Looking the previous row up by
    /// its [`TrackRow`] and reusing its NEW position keeps the table's cursor exactly where the
    /// engine still thinks it is whenever that row still exists (the common case: toggling a
    /// bit does not remove or reorder rows). A tab switch/open always reaches here too, but the
    /// form then holds the OTHER tab's rows (or none), so the lookup misses and the fallback
    /// below — landing on the checked track — is exactly the existing open/switch behaviour.
    fn rebuild_audio(
        &mut self,
        ps: &plx_media::route::PlaybackSession,
        enhance_shown: Option<plx_plex::plex::AudioEnhancements>,
        enhance_route: Option<plx_media::route::EnhancementRoute>,
        enhance_disabled: Option<plx_media::route::DisabledReason>,
        enhance_subtitle_effect: plx_media::route::SubtitleEffect,
        meta: metadata::MetadataView<'_>,
        replace: bool,
    ) {
        let prev_target = self.menu.form().selected_id().copied();
        // The offer is about to VANISH (Some -> None): bank the toggle row identity before the
        // rebuild drops it, so a later return restores it instead of reading the table's cursor
        // back — see `Self::sticky_audio_target`'s own doc for why that would be wrong.
        if self.enhance_shown.is_some() && enhance_shown.is_none() {
            if let Some(t @ (TrackRow::Boost | TrackRow::Loudness)) = prev_target {
                self.sticky_audio_target = Some(t);
            }
        }
        self.enhance_shown = enhance_shown;
        self.enhance_route = enhance_route;
        self.enhance_disabled = enhance_disabled;
        self.enhance_subtitle_effect = enhance_subtitle_effect;
        let form = self.audio_page(ps, meta).form;
        // The offer is back: prefer the banked identity over `prev_target` (which names whatever
        // row the cursor happened to sit on while the rows were gone) whenever it still exists.
        let restored = if enhance_shown.is_some() { self.sticky_audio_target.take() } else { None };
        let keep = restored
            .or(prev_target)
            .filter(|t| form.contains(t))
            .unwrap_or(TrackRow::Audio(self.active_audio().max(0) as usize));
        let ctx = RootCtx { audio_keep: Some(keep), ..RootCtx::default() };
        if replace {
            self.step_full(ps, meta, Event::ReplaceRoot { slide: None }, ctx);
        } else {
            self.step_full(ps, meta, Event::Refresh { keep: Some(keep) }, ctx);
        }
    }

    /// `ps`/`meta` are read only for the Audio tab, and only to notice a LIVE change: a request
    /// this menu itself fired settles asynchronously (the server's `EnhancementOutcome`, or a
    /// mid-play route change moving the family in or out of `Remux`), and the two rows must
    /// track that the moment it lands rather than freeze at whatever `on_ok`/`rebuild` last drew
    /// — otherwise a refusal leaves a row reading "On" for a preference the route already gave up
    /// on. `rebuild`'s own recomputation of `enhance_shown` is the single source of truth here
    /// too, so this only ever asks "did that answer change since last frame", never rebuilds it a
    /// second, divergent way.
    pub fn update(
        &mut self,
        dt: f32,
        measure: &dyn plx_machine::machine::Measure,
        ps: &plx_media::route::PlaybackSession,
        meta: metadata::MetadataView<'_>,
    ) {
        if self.tab == 0 {
            let (shown, route, disabled, subtitle_effect) = TrackCore::enh_state(ps);
            if shown != self.enhance_shown
                || route != self.enhance_route
                || disabled != self.enhance_disabled
                || subtitle_effect != self.enhance_subtitle_effect
            {
                self.rebuild_audio(ps, shown, route, disabled, subtitle_effect, meta, false);
            }
        } else {
            self.poll_subtitle_state(ps, meta);
        }
        // the cursor is this panel's own: it is not read back from the focus engine here (`Menu::reconcile`)
        self.menu.step(Event::Tick { dt, measure, focus: None }, &mut |_| None);
        self.warm_other_tab(ps, meta, measure);
    }

    /// **Queue the OTHER tab's root strings once the panel is idle**, so a tab switch does not
    /// meet them cold. The live page's prewarm cannot cover a switch: the key rebuilds the table
    /// after this frame's `update`, so its draw rasterised the new tab's strings itself, on the
    /// TV `textx8:9.5` inside a 24.8–29.0 ms frame on the first switch to Audio (2026-10-01).
    /// Done once per menu, on a frame with no page slide, no resize and an empty queue, so it
    /// neither competes with the live page's own strings nor adds to the open frame. The work is
    /// only building the form and recording it; the presenting side's drain uploads it, in
    /// the remainder of each frame's time budget after the live queue, at least one string
    /// ([`PanelMotion::prewarm_background_text`]).
    /// Nothing waits on that queue, so a sub-page walked meanwhile only delays it; a closed menu
    /// drops it ([`Drop`]).
    fn warm_other_tab(
        &mut self,
        ps: &plx_media::route::PlaybackSession,
        meta: metadata::MetadataView<'_>,
        measure: &dyn plx_machine::machine::Measure,
    ) {
        let idle = State { stack: Stack::Root, motion: Motion::Rest };
        if self.background_owner.is_some() || self.menu.state() != idle || plx_gfx::text::prewarm_pending() {
            return;
        }
        // The whole recording part is speculative to the recorder (spec §5): the form's layout
        // asks the measure about a page no frame draws, and a replay must answer 0.0 for a key
        // its recording lacks instead of refusing on it.
        let owner = plx_ui::rec::speculative(|| {
            let form = if self.tab == 0 {
                let forced = TrackCore::forced_readout(ps, meta, self.active_sub, self.forced_only);
                self.sub_root_page(ps, meta, forced.as_deref()).0.form
            } else {
                self.audio_page_for(ps, meta, TrackCore::enh_state(ps)).form
            };
            self.menu.prewarm_aside(form, measure)
        });
        self.background_owner = Some(owner);
    }
}

#[cfg(test)]
impl TrackMenuState {
    /// Open `page` above the page showing, the focused row its opener (the slide runs): the way a test reaches a page
    /// without walking the rows to it.
    fn push(&mut self, page: TrackPage) {
        let Some(opener) = self.menu.form().selected_id().copied() else { return };
        let core = &mut self.core;
        self.menu.open_page(page, opener, &mut |p| p.map(|p| core.build_page(p)));
    }

    /// OK on the row the cursor is on, as the screen feeds it ([`Self::step`]) with no session in hand: a test whose
    /// answer rebuilds a root names its own ([`Self::ok_with`]).
    fn on_ok(&mut self, meta: metadata::MetadataView<'_>) -> TrackOk {
        self.ok_with(&plx_media::route::PlaybackSession::IDLE, meta)
    }

    fn ok_with(&mut self, ps: &plx_media::route::PlaybackSession, meta: metadata::MetadataView<'_>) -> TrackOk {
        match self.menu.form().selected_key() {
            Some(key) => self.step(ps, meta, Event::Ok(key.0)),
            None => TrackOk::Inert,
        }
    }

    /// The focus engine moved to the row `key` ([`Event::Focused`]).
    fn focus_key(&mut self, key: u32) {
        self.step_pages(Event::Focused(key));
    }

    /// LEFT: pops a page; `false` at a root, where it is the tab switch's ([`Self::on_left`]).
    fn pop(&mut self, ps: &plx_media::route::PlaybackSession, meta: metadata::MetadataView<'_>) -> bool {
        matches!(self.step(ps, meta, Event::Left), TrackOk::Navigated)
    }

    /// LEFT as the screen spends it: a page pops, a root switches to Audio.
    fn on_left(&mut self, ps: &plx_media::route::PlaybackSession, meta: metadata::MetadataView<'_>) {
        if self.step(ps, meta, Event::Left) == TrackOk::Edge {
            self.focus_tab(ps, meta, 0);
        }
    }

    /// RIGHT as the screen spends it: a Nav row opens, any other answer switches to Subtitles.
    fn on_right(&mut self, ps: &plx_media::route::PlaybackSession, meta: metadata::MetadataView<'_>) {
        let key = self.menu.form().selected_key().map(|k| k.0);
        if self.step(ps, meta, Event::Right(key)) == TrackOk::Edge {
            self.focus_tab(ps, meta, 1);
        }
    }
}

/// **What a root build is asked for** ([`TrackMenuState::step_full`]): the row the Audio root lands on, and a refresh that
/// can build no page above the root.
#[derive(Default)]
struct RootCtx {
    /// The Audio root's row to land on ([`TrackMenuState::rebuild_audio`]'s keep); `None`: the checked track.
    audio_keep: Option<TrackRow>,
    /// Every page above the root is unavailable: the refresh drops the whole stack with no slide.
    drop_pages: bool,
}

impl TrackCore {
    /// **A pushed page**, from the panel's own read-outs: its rows, its title band and where focus opens
    /// ([`plx_ui::menu::Page`]; the page builder of the one menu component). Other languages and a language page
    /// are [`crate::track_rows`]'s (the same pages Detail shows); Style, its pickers and the search are this
    /// menu's own.
    fn build_page(&self, page: TrackPage) -> TrackPageOf {
        use plx_os::i18n::msg;
        let cx = self.cx(self.mode_readout());
        match page {
            TrackPage::OtherLanguages => track_rows::other_languages_page(&cx, &self.other),
            TrackPage::Language(stream) => track_rows::language_page(&cx, &self.other, stream),
            TrackPage::Style => {
                Page::new(self.style_form(), msg::widgets_tracks_style()).initial(Some(TrackRow::OpenField(StyleField::Size)))
            }
            TrackPage::Picker(field) => Page::new(self.picker_form(field), field.label())
                .initial(Some(TrackRow::Choice(field, self.current_rung(field)))),
            TrackPage::Search => Page::new(self.search_form(), msg::widgets_tracks_search_open()).initial(Some(
                if self.search_hits().is_empty() { TrackRow::SearchLang } else { TrackRow::SearchHit(0) },
            )),
            TrackPage::SearchLanguage => {
                let lang = self.search.as_ref().map_or("", |s| s.lang.as_str());
                Page::new(self.search_language_form(), msg::widgets_tracks_search_language()).initial(Some(
                    TrackRow::LangChoice(search_languages().iter().position(|l| l.code == lang).unwrap_or(0)),
                ))
            }
        }
    }

    /// **The active tab's root**, built from the session and the item, landing on the checked row: the Subtitles root's
    /// ([`Self::layout`]), or the Audio root's `keep` (the focused row's identity carried across a live rebuild, else the
    /// checked track).
    fn build_root(&mut self, ps: &plx_media::route::PlaybackSession, meta: metadata::MetadataView<'_>, audio_keep: Option<TrackRow>) -> TrackPageOf {
        if self.tab == 0 {
            let mut page = self.audio_page(ps, meta);
            page.initial = audio_keep.or(page.initial);
            page
        } else {
            self.layout(ps, meta)
        }
    }
}

/// **The Tracks menu's card over the video plane**: flat, hung from the control row by the player's placement, at the
/// player's dim weight. The anchor is the rect the host names, the segment's ([`TrackMenuState::new_with_preferences`]).
fn host(anchor: Rect) -> Host {
    Host::Video {
        anchor: [anchor.x, anchor.y, anchor.w, anchor.h].map(f32::to_bits),
        placement: plx_ui::popover::Placement::PLAYER_MENU,
        shade: Shade::Player,
        // every page of the menu opens on the side the tallest one holds
        need_h: Some(NEED_H),
    }
}

impl TrackMenuState {
    /// **Does a press of the row `key` write to the playing title** ([`TrackRow::writes_title`]), read off the form's
    /// binding. The overlay screen asks it to name the title playing on those rows.
    pub fn writes_title_at<E: IndexElem>(&self, key: &E) -> bool {
        let form = self.menu.form();
        key.index()
            .and_then(|index| form.index_of_key(RowKey(index)))
            .and_then(|at| form.binding_at(at))
            .is_some_and(|binding| binding.id.writes_title())
    }

    /// A row is its [`TrackRow::a11y_path`], relative to the menu (the overlay screen that hosts the menu places it under
    /// its own namespace). The inverse is the default walk: a page of a popover is a list a viewer reads, not a library.
    pub fn a11y<E: IndexElem>(&self, key: &E) -> Option<A11y<'static>> {
        popover_a11y(self.menu.form(), key, TrackRow::a11y_path)
    }

    /// Every row of the page showing, for the `a11y_elems` walk.
    pub fn a11y_elems<E: IndexElem>(&self, g: GroupId, group: GroupId, out: &mut Vec<E>) {
        popover_a11y_elems(self.menu.form(), g, group, out)
    }
}

/// The PLAYING item's track lists — the menu's ONLY data source. `metadata::current()` is the
/// detail page's item, which is the SHOW during an episode play (its lists are episode 1's) and
/// can be a different item entirely when playing straight from Home.
fn tracks<'a>(meta: metadata::MetadataView<'a>) -> Option<&'a metadata::PlayingItem> {
    meta.playing()
}

fn n_audio(meta: metadata::MetadataView<'_>) -> c_int {
    tracks(meta).map(|t| t.audio.len()).unwrap_or(0) as c_int
}
/// Subtitle rows offered on this route: text sidecars can be drawn on direct play;
/// all sidecars are offered during transcoding, when the server burns them.
fn visible_subs(ps: &plx_media::route::PlaybackSession, meta: metadata::MetadataView<'_>) -> Vec<usize> {
    tracks(meta)
        .map(|t| {
            t.subs
                .iter()
                .enumerate()
                .filter(|(_, s)| {
                    !s.external || s.sidecar_renderable() || plx_media::route::is_transcoding(ps)
                })
                .map(|(i, _)| i)
                .collect()
        })
        .unwrap_or_default()
}

/// Resolve the typed tone at the UI boundary; persisted values and technical logs stay stable.
pub fn subtitle_tone_label(tone: SubtitleTone) -> &'static str {
    match tone {
        SubtitleTone::White => plx_os::i18n::msg::widgets_tracks_tone_white(),
        SubtitleTone::Yellow => plx_os::i18n::msg::widgets_tracks_tone_yellow(),
        SubtitleTone::Silver => plx_os::i18n::msg::widgets_tracks_tone_silver(),
        SubtitleTone::LightGrey => plx_os::i18n::msg::widgets_tracks_tone_light_grey(),
        SubtitleTone::Grey => plx_os::i18n::msg::widgets_tracks_tone_grey(),
        SubtitleTone::DarkGrey => plx_os::i18n::msg::widgets_tracks_tone_dark_grey(),
        SubtitleTone::Charcoal => plx_os::i18n::msg::widgets_tracks_tone_charcoal(),
    }
}

/// The localized name of a named caption size, or its px for a size set on Settings' subtitle
/// style page ([`subtitle_size_px_label`]): what the player's Style page reads out.
pub fn subtitle_size_label(size: SubtitleSize) -> String {
    use plx_os::i18n::msg;
    match size {
        SubtitleSize::Small => msg::settings_playback_subtitle_size_small().into(),
        SubtitleSize::Medium => msg::settings_playback_subtitle_size_medium().into(),
        SubtitleSize::Large => msg::settings_playback_subtitle_size_large().into(),
        SubtitleSize::ExtraLarge => msg::settings_playback_subtitle_size_extra_large().into(),
        SubtitleSize::Huge => msg::settings_playback_subtitle_size_huge().into(),
        _ => subtitle_size_px_label(size),
    }
}

/// The localized name of a named caption position, or its px gap ([`subtitle_gap_label`]) for one
/// set on Settings' subtitle style page, shared like [`subtitle_size_label`].
pub fn subtitle_position_label(position: SubtitlePosition) -> String {
    use plx_os::i18n::msg;
    match position {
        SubtitlePosition::LOW => msg::settings_playback_subtitle_position_low().into(),
        SubtitlePosition::MIDDLE => msg::settings_playback_subtitle_position_middle().into(),
        SubtitlePosition::HIGH => msg::settings_playback_subtitle_position_high().into(),
        _ => subtitle_gap_label(position),
    }
}

/// A caption size as Settings' subtitle style page prints it: "36 px", the face's em on the
/// 1920x1080 canvas.
pub fn subtitle_size_px_label(size: SubtitleSize) -> String {
    format!("{} px", size.px())
}

/// A caption position as Settings' subtitle style page prints it: "180 px", the gap above the
/// screen's bottom edge.
pub fn subtitle_gap_label(position: SubtitlePosition) -> String {
    format!("{} px", position.gap_px())
}

/// The name of a subtitle typeface, shared like [`subtitle_tone_label`].
pub fn subtitle_font_label(font: SubtitleFont) -> &'static str {
    use plx_os::i18n::msg;
    match font {
        SubtitleFont::Inter => msg::settings_subtitle_style_font_inter(),
        SubtitleFont::LgDisplay => msg::settings_subtitle_style_font_lg_display(),
        SubtitleFont::Arimo => msg::settings_subtitle_style_font_arimo(),
    }
}

/// The name of a subtitle edge, shared like [`subtitle_tone_label`].
pub fn subtitle_edge_label(edge: SubtitleEdge) -> &'static str {
    use plx_os::i18n::msg;
    match edge {
        SubtitleEdge::None => msg::settings_subtitle_style_edge_none(),
        SubtitleEdge::Outline => msg::settings_subtitle_style_edge_outline(),
        SubtitleEdge::ThickOutline => msg::settings_subtitle_style_edge_thick_outline(),
        SubtitleEdge::DropShadow => msg::settings_subtitle_style_edge_drop_shadow(),
        SubtitleEdge::OutlineShadow => msg::settings_subtitle_style_edge_outline_shadow(),
    }
}

/// The name of a subtitle background, shared like [`subtitle_tone_label`].
pub fn subtitle_background_label(background: SubtitleBackground) -> &'static str {
    use plx_os::i18n::msg;
    match background {
        SubtitleBackground::Off => msg::settings_subtitle_style_background_off(),
        SubtitleBackground::Translucent => msg::settings_subtitle_style_background_translucent(),
        SubtitleBackground::Solid => msg::settings_subtitle_style_background_solid(),
    }
}

/// An offset as localized signed seconds to the tenth (`appkit::timing_capsule::offset_seconds_in`,
/// the one offset formatter).
pub(crate) fn format_offset(ms: i64) -> String {
    crate::timing_capsule::offset_seconds_in(ms, true, plx_os::i18n::current())
}

// ---- the route's marks on an audio row ----

/// What the route does to an audio track, for its sub-line ([`track_rows::audio_line`] words it): a track the TV
/// cannot decode ("AAC 7.1" here) plays through the server's remux with only its audio converted,
/// and the menu names that on the track it concerns rather than leaving the viewer to learn it
/// from a log. Whether a track is converted is the planner's capability answer for THIS playback's
/// attempt (`route::audio_converted_by_server`, which reads `ps`). A surround track the APP decodes
/// (`route::audio_decoded_in_app`: a codec the recovery put in force as its very last rung, or the
/// `appdecodelossy` debug trigger; never Force Direct Play, which refuses a surround track the set
/// cannot decode instead of mixing it down) plays in stereo; the server mark outranks it. Always ONE line: the
/// longest label is graded against the panel by `converted_audio_sub_lines_fit_the_panel_in_every_language`.
fn audio_mark(ps: &plx_media::route::PlaybackSession, s: &metadata::Stream) -> AudioMark {
    let converted = plx_media::route::audio_converted_by_server_ext(
        ps,
        &s.codec,
        s.channels,
        s.sampling_rate,
        s.has_dts_extension(),
    );
    let in_app = plx_os::devcaps::app_decode_mixes_down(s.channels)
        && plx_media::route::audio_decoded_in_app(ps, &s.codec, s.channels, s.sampling_rate);
    AudioMark::of(converted, in_app)
}

/// An audio row's sub-line for the facts given — the pure choice ([`track_rows::audio_line`]), for the tests.
#[cfg(test)]
fn audio_sub_line_for(sub: String, converted: bool, decoded_in_app: bool) -> String {
    track_rows::audio_line(sub, AudioMark::of(converted, decoded_in_app))
}

/// An audio row's sub-line on `ps`'s route (what the Audio tab draws under the track), for the tests.
#[cfg(test)]
fn audio_sub_line(ps: &plx_media::route::PlaybackSession, sub: String, s: &metadata::Stream) -> String {
    track_rows::audio_line(sub, audio_mark(ps, s))
}

// ---- Subtitles-tab sections (the model is `metadata::sub_layout`, plan §3) ------------------

/// The languages a subtitle search can be asked in: the account picker's list (`plex::languages`)
/// narrowed to plain TWO-letter codes, the only form PMS accepts (`docs/pms-api.md` §8) — a region
/// variant (`en-GB`) folds onto the same search and would only repeat a row.
pub fn search_languages() -> Vec<&'static plx_plex::plex::languages::Language> {
    plx_plex::plex::languages::picker().filter(|l| l.code.len() == 2).collect()
}

/// The panel at its WIDEST ([`plx_ui::table::MENU_MAX_W`], the shared cap — either tab may hug
/// up to it) and TALLEST, for the overscan audit ([`plx_ui::consts::SAFE`]) — placed by the
/// same placer as the live panel, beside the anchor of the compiled classic (`player_hud::audit_geometry`), with the height of the whole room (the
/// measured height comes from a `TableView` no host test can measure).
#[cfg(any(test, feature = "test-support"))]
pub fn overscan_rects(out: &mut Vec<(&'static str, Rect)>) {
    let pw = plx_ui::table::MENU_MAX_W;
    let placed = plx_ui::popover::anchor_panel(
        crate::player_hud::audit_geometry().row,
        (pw, plx_ui::consts::SCR_H),
        NEED_H,
        plx_ui::popover::Placement::PLAYER_MENU,
    );
    out.push(("track menu panel (widest)", placed.rect));
}

#[cfg(test)]
mod tests {
    use super::*;
    use plx_media::player::TrackNames;
    use plx_ui::table::{Section, TableView};

    /// The focus element of the `i`-th Audio row — a test names a row by its identity, never by
    /// where it happens to sit.
    fn audio_key(i: usize) -> u32 {
        TrackRow::Audio(i).key().0
    }

    /// The model and its drawing in one call — what the panel shows for these inputs.
    #[allow(clippy::too_many_arguments)]
    fn sub_layout(
        subs: &[metadata::Stream],
        offered: &[usize],
        names: &TrackNames,
        yours: &[&str],
        active_sub: c_int,
        show_timing: bool,
        offset_ms: i64,
    ) -> (Vec<Section>, Vec<Option<TrackRow>>) {
        let yours: Vec<String> = yours.iter().map(|y| y.to_string()).collect();
        let model = sub_layout::sub_sections(subs, offered, names, &yours, show_timing);
        let mut built = FormTable::new(plx_ui::table_screen::BAND_BASE);
        let cx = TrackCx::Playing {
            audio: None,
            sub: if active_sub < 0 { SubState::Off } else { SubState::Track(active_sub as usize) },
        };
        let route = SubtitleRoute { offset_ms, burn: None, withheld: None, transcoding_off: false };
        built.set(track_rows::subtitles_page(&cx, &model, Some(&route)).form, None);
        let ids = (0..built.table.n_rows() as usize).map(|i| built.id_at(i).copied()).collect();
        (std::mem::take(&mut built.table.sections), ids)
    }

    /// A store with `subs` installed as the playing item's subtitle list. `pub(super)`:
    /// `enhancement_menu_tests` below reuses it for the Subtitles tab under a live Burn (M7).
    pub(super) fn store_with(subs: Vec<metadata::Stream>) -> plx_data::stores::metadata::MetadataStore {
        let mut store = plx_data::stores::metadata::MetadataStore::default();
        assert!(store.run(plx_data::stores::metadata::MetadataCmd::InstallPlaying(Some(
            metadata::PlayingItem::with_subs(subs)
        ))));
        store
    }

    /// A store with `audio` installed as the playing item's audio list — the audio-tab
    /// counterpart to [`store_with`]. `pub(super)`: `enhancement_menu_tests` below builds the
    /// same fixture shape for the Audio tab's DSP toggle rows (issue #266 PR 4).
    pub(super) fn store_with_audio(audio: Vec<metadata::Stream>) -> plx_data::stores::metadata::MetadataStore {
        let mut store = plx_data::stores::metadata::MetadataStore::default();
        let mut item = metadata::PlayingItem::with_subs(Vec::new());
        item.audio = audio;
        assert!(store.run(plx_data::stores::metadata::MetadataCmd::InstallPlaying(Some(item))));
        store
    }

    pub(super) fn stream(id: i64, index: i64, lang: &str, lang_code: &str, title: &str) -> metadata::Stream {
        metadata::Stream {
            id,
            index,
            lang: lang.into(),
            lang_code: lang_code.into(),
            codec: "srt".into(),
            title: title.into(),
            ..Default::default()
        }
    }

    // ---- sub_layout: a single "yours" language is flat under "Subtitles" ----------------------

    #[test]
    fn a_single_track_yours_language_is_a_flat_row_under_subtitles() {
        let subs = vec![stream(1, 0, "Spanish", "spa", "")];
        let names = TrackNames::new();
        let (sections, targets) = sub_layout(&subs, &[0], &names, &["spa"], -1, true, 0);
        assert_eq!(sections[0].header, "Subtitles");
        assert_eq!(sections[0].rows.len(), 3, "Off + Forced only + the one track");
        assert_eq!(sections[0].rows[2].label, "Spanish");
        assert_eq!(targets[2], Some(TrackRow::Sub(0)));
    }

    // ---- sub_layout: a nameless track reads as its kind, with no badge ------------------------

    #[test]
    fn a_nameless_track_in_a_multitrack_group_is_labelled_by_its_kind_with_no_badge() {
        let subs = vec![
            stream(1, 0, "Russian", "rus", ""), // full — keeps the bucket multi-track
            stream(2, 1, "Russian", "rus", "Форс."), // forced, nameless
        ];
        let offered: Vec<usize> = (0..subs.len()).collect();
        let names = TrackNames::new();
        let (sections, _targets) =
            sub_layout(&subs, &offered, &names, &["rus"], -1, true, 0);
        let forced_row = sections[1]
            .rows
            .iter()
            .find(|r| r.label == "Forced")
            .expect("a nameless forced track reads as its kind word");
        assert!(
            forced_row.badges.is_empty(),
            "the kind word already says Forced; the badge is dropped"
        );
    }

    // ---- sub_layout: identical tracks get "Track N" --------------------------------------------

    #[test]
    fn identical_tracks_in_one_group_are_told_apart_by_an_ordinal() {
        let subs = vec![
            stream(1, 0, "Russian", "rus", "iTunes"),
            stream(2, 1, "Russian", "rus", "iTunes"),
        ];
        let offered: Vec<usize> = (0..subs.len()).collect();
        let names = TrackNames::new();
        let (sections, _targets) =
            sub_layout(&subs, &offered, &names, &["rus"], -1, true, 0);
        let labels: Vec<&str> = sections[1].rows.iter().map(|r| r.label.as_str()).collect();
        assert_eq!(labels, ["iTunes \u{b7} Track 1", "iTunes \u{b7} Track 2"]);
    }

    // ---- sub_layout: one badge per row, by priority --------------------------------------------

    #[test]
    fn one_kind_badge_per_row_by_priority_forced_over_sdh_over_external_and_an_image_codec_always_adds_its_own() {
        let mk = |sdh: bool, external: bool, codec: &str| metadata::Stream {
            sdh,
            external,
            lang: "English".into(),
            lang_code: "eng".into(),
            codec: codec.into(),
            ..Default::default()
        };
        let names = TrackNames::new();

        let subs = vec![mk(true, false, "srt")];
        let (sections, _) = sub_layout(&subs, &[0], &names, &["eng"], -1, true, 0);
        assert!(matches!(sections[0].rows[2].badges.as_slice(), [Badge::Sdh]));

        let subs = vec![mk(false, true, "srt")];
        let (sections, _) = sub_layout(&subs, &[0], &names, &["eng"], -1, true, 0);
        assert!(matches!(sections[0].rows[2].badges.as_slice(), [Badge::Text(t)] if t == "EXTERNAL"));

        let subs = vec![mk(true, true, "srt")];
        let (sections, _) = sub_layout(&subs, &[0], &names, &["eng"], -1, true, 0);
        assert!(
            matches!(sections[0].rows[2].badges.as_slice(), [Badge::Sdh]),
            "SDH beats EXTERNAL"
        );

        let subs = vec![mk(false, false, "pgs")];
        let (sections, _) = sub_layout(&subs, &[0], &names, &["eng"], -1, true, 0);
        assert!(matches!(sections[0].rows[2].badges.as_slice(), [Badge::Text(t)] if t == "PGS"));

        // an image subtitle keeps its format whatever else it is: the codec chip follows the kind
        let subs = vec![mk(true, false, "pgs")];
        let (sections, _) = sub_layout(&subs, &[0], &names, &["eng"], -1, true, 0);
        assert!(
            matches!(sections[0].rows[2].badges.as_slice(), [Badge::Sdh, Badge::Text(t)] if t == "PGS"),
            "SDH + PGS"
        );
        // a text subtitle never shows a format, external or not
        let subs = vec![mk(false, true, "ass")];
        let (sections, _) = sub_layout(&subs, &[0], &names, &["eng"], -1, true, 0);
        assert!(matches!(sections[0].rows[2].badges.as_slice(), [Badge::Text(t)] if t == "EXTERNAL"));
    }

    // ---- sub_layout: "Other languages" is ONE drill-in row on the root -------------------------

    #[test]
    fn other_languages_are_one_chevron_row_reading_the_language_count() {
        let subs = vec![
            stream(1, 0, "German", "deu", ""),
            stream(2, 1, "Arabic", "ara", ""),
            stream(3, 2, "Arabic", "ara", "SDH"),
        ];
        let offered: Vec<usize> = (0..subs.len()).collect();
        let (sections, ids) = sub_layout(&subs, &offered, &TrackNames::new(), &[], -1, true, 0);
        assert_eq!(
            ids,
            [Some(TrackRow::SubOff), Some(TrackRow::SubForcedOnly), Some(TrackRow::OpenOther), Some(TrackRow::Timing), Some(TrackRow::Style)]
        );
        let row = &sections[1].rows[0];
        assert_eq!((row.label.as_str(), row.value.as_deref()), ("Other languages", Some("2")), "two languages, three tracks");
        assert!(!row.checked, "no active track behind it");
    }

    /// **Every Subtitles-panel row fits the panel in every shipped language** — the grouped
    /// layout's section words, the kind fallbacks, the "Track N" ordinal and a region name beside
    /// each badge, against [`MENU_MAX_W`](plx_ui::table::MENU_MAX_W), measured with the device's whole-pixel advances. (A source is
    /// server text and may elide; the fixture's sources are short so only app text is judged.)
    #[test]
    fn every_subtitles_row_fits_the_panel_in_every_language() {
        use plx_os::i18n::{language_on_this_thread_for_test, SHIPPED};
        let mut subs = vec![
            stream(1, 0, "Russian", "rus", "forced, DVD R5"),
            stream(2, 1, "Russian", "rus", "Netflix"),
            stream(3, 2, "Russian", "rus", ""),
            stream(4, 3, "Russian", "rus", ""),
            stream(5, 4, "Russian", "rus", "SDH"),
            stream(6, 5, "Russian", "rus", "Commentary"),
            stream(7, 6, "Spanish", "spa", ""),
            stream(8, 7, "Portuguese", "por", "Full SDH"),
        ];
        subs[6].language_tag = "es-419".into();
        subs[7].external = true;
        let offered: Vec<usize> = (0..subs.len()).collect();
        let names = TrackNames::new();
        let mut out = Vec::new();
        for language in SHIPPED {
            let _guard = language_on_this_thread_for_test(language);
            let (sections, _) =
                sub_layout(&subs, &offered, &names, &["rus"], 1, true, -60_000);
            let mut table = TableView::new();
            table.set_sections(sections, 0, false);
            out.extend(table.menu_cap_failure(&plx_base::fontcov::advances::ShippedMeasure, language.tag()));
            out.extend(table.app_fit_failures(plx_ui::table::MENU_MAX_W, language.tag()));
            out.extend(table.app_fit_failures_hugged(language.tag()));
        }
        plx_ui::table::assert_no_fit_failures(&out);
    }

    /// **The pseudo-locale sweep of the grouped Subtitles panel**: every header, accessory, label,
    /// detail, value and badge it builds is catalog text (the pseudo-locale's `[!!` marker or its
    /// accented vowels), the fixture's own server values, or letter-free.
    #[test]
    fn every_app_owned_subtitles_string_comes_from_the_catalog() {
        let _pseudo = plx_os::i18n::pseudo_on_this_thread_for_test();
        // a title's own "Commentary" stays its source (the mock strips no commentary word), so it
        // is server text here like the rest
        let server = ["Russian", "Spanish", "Portuguese", "Netflix", "DVD R5", "Commentary"];
        let mut subs = vec![
            stream(1, 0, "Russian", "rus", "Netflix"),
            stream(2, 1, "Russian", "rus", ""),
            stream(3, 2, "Russian", "rus", ""),
            stream(4, 3, "Russian", "rus", "forced"),
            stream(5, 4, "Russian", "rus", "SDH"),
            stream(6, 5, "Russian", "rus", "Commentary"),
            stream(7, 6, "Spanish", "spa", ""),
            stream(8, 7, "Portuguese", "por", "DVD R5"),
            stream(9, 8, "", "", ""),
        ];
        subs[6].language_tag = "es-419".into();
        subs[7].external = true;
        let offered: Vec<usize> = (0..subs.len()).collect();
        let (sections, _) =
            sub_layout(&subs, &offered, &TrackNames::new(), &["rus"], 1, true, 300);
        let mut runs: Vec<String> = Vec::new();
        for sec in &sections {
            runs.push(sec.header.clone());
            runs.push(sec.accessory.clone());
            for row in &sec.rows {
                runs.push(row.label.clone());
                runs.push(row.detail.clone());
                runs.extend(row.value.clone());
                runs.extend(row.badges.iter().map(|b| b.text().to_string()));
            }
        }
        let pseudo = |run: &str| run.contains("[!!") || run.contains(['á', 'ë', 'ï', 'ö', 'ü']);
        let stray: Vec<&String> = runs
            .iter()
            .filter(|run| !pseudo(run))
            .filter(|run| {
                let mut rest = run.replace('\u{b7}', " ");
                for value in server {
                    rest = rest.replace(value, "");
                }
                rest.chars().any(char::is_alphabetic)
            })
            .collect();
        assert!(stray.is_empty(), "text drawn without the catalog: {stray:?}");
    }

    // ---- sub_layout: Timing absent under transcode, dim while Off -----------------------------

    #[test]
    fn timing_is_omitted_under_transcode_and_dim_while_subtitles_are_off() {
        let subs = vec![stream(1, 0, "English", "eng", "")];
        let names = TrackNames::new();

        let (sections, _) = sub_layout(&subs, &[0], &names, &[], -1, false, 0);
        assert!(
            sections.iter().flat_map(|s| &s.rows).all(|r| r.label != "Timing"),
            "a transcode burns captions; no client offset can reach them"
        );

        let (sections, _) = sub_layout(&subs, &[0], &names, &[], -1, true, 0);
        let timing = sections
            .iter()
            .flat_map(|s| &s.rows)
            .find(|r| r.label == "Timing")
            .expect("Timing row");
        assert!(timing.dim, "subtitles are Off");

        let (sections, _) = sub_layout(&subs, &[0], &names, &[], 0, true, 0);
        let timing = sections
            .iter()
            .flat_map(|s| &s.rows)
            .find(|r| r.label == "Timing")
            .expect("Timing row");
        assert!(!timing.dim);
    }

    // ---- track_menu: the targets mapping -------------------------------------------------------

    #[test]
    fn targets_map_flat_rows_to_off_sub_timing_and_style_in_drawn_order() {
        let _g = plx_base::testlock::serial();
        plx_media::player::sidecar::reset();
        plx_media::player::set_subtitle_offset(0);
        let ps = plx_media::route::PlaybackSession::IDLE;
        let store = store_with(vec![plx_data::metadata::Stream {
            id: 1,
            index: 0,
            lang: "English".into(),
            lang_code: "eng".into(),
            codec: "srt".into(),
            ..Default::default()
        }]);
        let menu = TrackMenuState::new(&ps, store.view(), 1, vec!["eng".into()]);
        assert_eq!(
            menu.ids(),
            vec![TrackRow::SubOff, TrackRow::SubForcedOnly, TrackRow::Sub(0), TrackRow::Timing, TrackRow::Style]
        );
    }

    // ---- track_menu: a rebuild lands on the checked sub inside a group -------------------------

    #[test]
    fn a_rebuild_lands_on_the_checked_sub_inside_a_multitrack_group() {
        let _g = plx_base::testlock::serial();
        plx_media::player::sidecar::reset();
        let ps = plx_media::route::PlaybackSession::IDLE;
        let store = store_with(vec![
            plx_data::metadata::Stream {
                id: 1,
                index: 0,
                lang: "Russian".into(),
                lang_code: "rus".into(),
                codec: "srt".into(),
                title: "iTunes".into(),
                ..Default::default()
            },
            plx_data::metadata::Stream {
                id: 2,
                index: 1,
                lang: "Russian".into(),
                lang_code: "rus".into(),
                codec: "srt".into(),
                title: "Netflix".into(),
                ..Default::default()
            },
        ]);
        let mut menu = TrackMenuState::new(&ps, store.view(), 1, vec!["rus".into()]);
        menu.active_sub = 1; // the second track is the checked one
        menu.rebuild(&ps, store.view(), 1);
        assert_eq!(menu.menu.form().selected_id().copied(), Some(TrackRow::Sub(1)));
    }

    /// `sub_track_for_target("track:N")` names the N-th TRACK, never Off/Timing/Style: the
    /// `subtitle_text_srt` manifest case once hard-coded row 3, which stopped being a track when
    /// the panel's layout changed (it resolved to Style and committed nothing).
    #[test]
    fn sub_track_for_target_finds_tracks_and_skips_off_timing_and_color() {
        let _g = plx_base::testlock::serial();
        plx_media::player::sidecar::reset();
        let ps = plx_media::route::PlaybackSession::IDLE;
        let store = store_with(vec![
            stream(1, 0, "English", "eng", "A"),
            stream(2, 1, "French", "fra", "B"),
        ]);
        let menu = TrackMenuState::new(&ps, store.view(), 1, vec!["eng".into(), "fra".into()]);
        assert_eq!(menu.sub_track_for_target("track:0"), Some(0));
        assert_eq!(menu.sub_track_for_target("track:1"), Some(1));
        assert_eq!(menu.sub_track_for_target("track:2"), None, "past the last track");
        assert_eq!(menu.sub_track_for_target("boost"), None);
        assert_eq!(menu.sub_track_for_target("track:x"), None);
    }

    // ---- track_menu: sidecar, tone and Timing rows dispatch to their own outcomes -------------

    /// **A Subtitles-panel row is a track, Style, or Timing, never ambiguous — and the split is
    /// by `targets[sel]`.** Off + an embedded English track + an external French sidecar (both
    /// "yours", so both land flat under "Subtitles"), then the headerless Timing/Style section.
    #[test]
    fn sidecar_and_settings_rows_map_to_their_own_commits_in_one_menu() {
        let _g = plx_base::testlock::serial();
        plx_media::player::sidecar::reset();
        plx_media::player::set_subtitle_offset(0);
        plx_media::player::restore_subtitle_tone(SubtitleTone::White);
        let ps = plx_media::route::PlaybackSession::IDLE;
        let store = store_with(vec![
            plx_data::metadata::Stream {
                id: 41,
                index: 0,
                lang: "English".into(),
                lang_code: "eng".into(),
                codec: "srt".into(),
                ..Default::default()
            },
            plx_data::metadata::Stream {
                id: 42,
                index: 1,
                lang: "French".into(),
                lang_code: "fre".into(),
                codec: "srt".into(),
                external: true,
                key: "/library/streams/42.srt".into(),
                ..Default::default()
            },
        ]);
        let mut menu = TrackMenuState::new(&ps, store.view(), 1, vec!["eng".into(), "fre".into()]);
        // Off(0), Forced only(1), English(2), French sidecar(3), then the headerless Timing(4) /
        // Style(5) section
        assert_eq!(
            menu.ids(),
            vec![
                TrackRow::SubOff,
                TrackRow::SubForcedOnly,
                TrackRow::Sub(0),
                TrackRow::Sub(1),
                TrackRow::Timing,
                TrackRow::Style,
            ]
        );

        menu.focus_row(3);
        assert_eq!(
            menu.on_ok(store.view()),
            TrackOk::Commit {
                commit: TrackCommit::Subtitle {
                    render_ordinal: -1,
                    stream_id: 42,
                    sidecar_key: Some("/library/streams/42.srt".into()),
                    sidecar_codec: "srt".into(),
                    memo: Some(plx_plex::plex::session::prefs::SubtitleMemo::Track(
                        plx_plex::plex::session::prefs::SubtitleTrackMemo {
                            lang: "fre".into(),
                            kind: "text".into(),
                            external: true,
                            ..Default::default()
                        }
                    )),
                },
                keep_open: false,
            }
        );

        menu.focus_row(4);
        assert_eq!(
            menu.on_ok(store.view()),
            TrackOk::OpenTiming,
            "the sidecar is now the active subtitle, so Timing is no longer inert"
        );

        // Style -> Color -> the second tone: a Nav row pushes, a choice commits and the panel stays
        menu.focus_row(5);
        assert_eq!(menu.on_ok(store.view()), TrackOk::Navigated);
        assert_eq!(menu.on_ok(store.view()), TrackOk::Navigated, "Size is first and live for a text subtitle");
        assert_eq!(menu.page_path(), [TrackPage::Style, TrackPage::Picker(StyleField::Size)]);
        assert!(menu.pop(&ps, store.view()));
        menu.focus_key(TrackRow::OpenField(StyleField::Color).key().0);
        assert_eq!(menu.on_ok(store.view()), TrackOk::Navigated);
        menu.focus_key(TrackRow::Choice(StyleField::Color, 1).key().0);
        assert_eq!(
            menu.on_ok(store.view()),
            TrackOk::Commit { commit: TrackCommit::SubtitleTone(SubtitleTone::LADDER[1]), keep_open: true }
        );
    }

    // ---- track_menu: Timing returns OpenTiming, and is inert while Off ------------------------

    #[test]
    fn timing_returns_open_timing_once_a_subtitle_is_active_and_is_inert_while_off() {
        let _g = plx_base::testlock::serial();
        plx_media::player::sidecar::reset();
        plx_media::player::set_subtitle_offset(0);
        let ps = plx_media::route::PlaybackSession::IDLE;
        let store = store_with(vec![plx_data::metadata::Stream {
            id: 1,
            index: 0,
            lang: "English".into(),
            lang_code: "eng".into(),
            codec: "srt".into(),
            ..Default::default()
        }]);
        let mut menu = TrackMenuState::new(&ps, store.view(), 1, vec!["eng".into()]);
        let timing_row = menu
            .menu
            .form()
            .index_of(&TrackRow::Timing)
            .expect("Timing row");

        menu.focus_row(timing_row as c_int);
        assert_eq!(menu.on_ok(store.view()), TrackOk::Inert, "subtitles are Off: inert");

        let sub_row = menu
            .ids()
            .iter()
            .position(|t| matches!(t, TrackRow::Sub(_)))
            .expect("a track row");
        menu.focus_row(sub_row as c_int);
        menu.on_ok(store.view());

        menu.focus_row(timing_row as c_int);
        assert_eq!(menu.on_ok(store.view()), TrackOk::OpenTiming);
    }

    // ---- format_offset ---------------------------------------------------------------------------

    #[test]
    fn an_offset_reads_as_signed_seconds_to_the_tenth() {
        assert_eq!(format_offset(0), "0.0 s");
        assert_eq!(format_offset(100), "+0.1 s");
        assert_eq!(format_offset(-100), "-0.1 s");
        assert_eq!(format_offset(1_300), "+1.3 s");
        assert_eq!(format_offset(-60_000), "-60.0 s");
    }

    /// **Position is the join, so an unnamed track must occupy a slot rather than be skipped.**
    /// `TrackNames` is dense by contract; this pins the reader's half of it — the N-th entry, an
    /// out-of-range index and the `-1` that `sub_render_ordinal` answers for an external sidecar
    /// all resolve without panicking, and the sidecar gets no name rather than its neighbour's.
    #[test]
    fn a_track_index_resolves_by_position_and_an_absent_one_is_empty_not_a_neighbour() {
        let n = TrackNames {
            audio: vec!["Дубляж".into(), String::new(), "Original".into()],
            subs: vec!["Forced".into(), "Full".into()],
        };
        assert_eq!(n.audio(0), "Дубляж");
        assert_eq!(n.audio(1), "", "an untagged track holds its slot");
        assert_eq!(
            n.audio(2),
            "Original",
            "…so the one after it is still its own"
        );
        assert_eq!(n.sub(1), "Full");
        assert_eq!(
            n.sub(-1),
            "",
            "an external sidecar is not in the container at all"
        );
        assert_eq!(n.sub(9), "", "past the end is empty, not a panic");
        // the empty store — every read before a demuxer has opened, and every read on the host
        assert_eq!(TrackNames::new().sub(0), "");
    }

    // ---- track_menu: audio OK commits a frozen CarriedAudio (issue #266) ----------------------

    /// Picking a different audio row must commit the exact `CarriedAudio` snapshot
    /// `CarriedAudio::from_stream` builds from the row's own `metadata::Stream` — not a bare
    /// stream id, which is what the pre-refactor `TrackCommit::Audio(i32, String, i64, i64)`
    /// forced every caller to reassemble by hand.
    #[test]
    fn audio_commit_carries_carried_audio() {
        let ps = plx_media::route::PlaybackSession::IDLE;
        let store = store_with_audio(vec![
            plx_data::metadata::Stream {
                id: 10,
                index: 0,
                codec: "aac".into(),
                channels: 2,
                default: true,
                ..Default::default()
            },
            plx_data::metadata::Stream {
                id: 20,
                index: 1,
                codec: "eac3".into(),
                channels: 8,
                profile: "dolby digital plus + dolby atmos".into(),
                can_normalize_loudness: true,
                ..Default::default()
            },
        ]);
        let mut menu = TrackMenuState::new(&ps, store.view(), 0, Vec::new());
        assert_eq!(menu.active_audio(), 0, "the default track opens checked");

        menu.focus_row(1);
        let outcome = menu.on_ok(store.view());
        assert_eq!(
            outcome,
            TrackOk::Commit {
                commit: TrackCommit::Audio {
                    carried: plx_media::route::CarriedAudio {
                        sid: 20,
                        ordinal: 1,
                        codec: "eac3".into(),
                        channels: 8,
                        can_normalize_loudness: true,
                        immersive: true,
                        sample_rate: 0,
                        bit_depth: 0,
                        dts_extension: false,
                    },
                    memo: Some(plx_plex::plex::session::prefs::AudioMemo {
                        codec: "eac3".into(),
                        channels: 8,
                        ..Default::default()
                    }),
                },
                keep_open: false,
            }
        );
    }

    /// **A subtitle pick says what to remember.** Off commits `SubtitleMemo::Off` (stream 0); a track
    /// commits its descriptor as the MENU reads it, so a track whose NAME says forced is remembered
    /// forced although its flag is unset; and the audio pick commits the picked row's descriptor,
    /// commentary-ness and all.
    #[test]
    fn a_pick_commits_the_descriptor_to_remember() {
        use plx_plex::plex::session::prefs::SubtitleMemo;
        let ps = plx_media::route::PlaybackSession::IDLE;
        let store = store_with(vec![
            plx_data::metadata::Stream { id: 41, index: 0, lang: "English".into(), lang_code: "eng".into(), codec: "srt".into(), ..Default::default() },
            plx_data::metadata::Stream {
                id: 42,
                index: 1,
                lang: "Spanish".into(),
                lang_code: "spa".into(),
                codec: "srt".into(),
                title: "Forced".into(),
                ..Default::default()
            },
        ]);
        let mut menu = TrackMenuState::new(&ps, store.view(), 1, vec!["eng".into(), "spa".into()]);
        let commit_of = |menu: &mut TrackMenuState, row: i32| {
            menu.focus_row(row);
            match menu.on_ok(store.view()) {
                TrackOk::Commit { commit: TrackCommit::Subtitle { stream_id, memo, .. }, .. } => (stream_id, memo),
                other => panic!("row {row} did not commit a subtitle: {other:?}"),
            }
        };
        let (stream_id, memo) = commit_of(&mut menu, 3);
        assert_eq!(stream_id, 42);
        let Some(SubtitleMemo::Track(track)) = memo else { panic!("a track is remembered as a Track: {memo:?}") };
        assert_eq!((track.lang.as_str(), track.kind.as_str(), track.title.as_str()), ("spa", "text", "Forced"));
        assert!(track.forced, "its name says forced, so the menu badges it FORCED and the memo says forced");
        assert!(!track.external && !track.sdh);
        // the picked track is now the checked one, so Off is a change
        assert_eq!(commit_of(&mut menu, 0), (0, Some(SubtitleMemo::Off)), "Off is remembered as Off");
    }

    /// **An OK that changes nothing remembers nothing.** A subtitle OK always commits (the route
    /// republishes), but the descriptor to remember rides only a CHANGED pick, as on the Audio tab:
    /// the panel opens with the focus on the checked row, so a press to close it on an Off the
    /// ladder chose, or on a track the ladder chose, is not the viewer's choice and must not become
    /// the show's absolute memory. The commit itself is still made (the republish stays); a change
    /// after it is written as before.
    #[test]
    fn an_ok_that_changes_no_subtitle_commits_without_a_memo() {
        use plx_plex::plex::session::prefs::SubtitleMemo;
        let ps = plx_media::route::PlaybackSession::IDLE;
        let store = store_with(vec![
            plx_data::metadata::Stream { id: 41, index: 0, lang: "English".into(), lang_code: "eng".into(), codec: "srt".into(), ..Default::default() },
            plx_data::metadata::Stream { id: 42, index: 1, lang: "Spanish".into(), lang_code: "spa".into(), codec: "srt".into(), ..Default::default() },
        ]);
        let mut menu = TrackMenuState::new(&ps, store.view(), 1, vec!["eng".into(), "spa".into()]);
        let commit_of = |menu: &mut TrackMenuState, row: i32| {
            menu.focus_row(row);
            match menu.on_ok(store.view()) {
                TrackOk::Commit { commit: TrackCommit::Subtitle { stream_id, memo, .. }, .. } => (stream_id, memo),
                other => panic!("row {row} did not commit a subtitle: {other:?}"),
            }
        };
        assert_eq!(commit_of(&mut menu, 0), (0, None), "Off is what the route shows: OK on it commits, remembers nothing");
        let (stream_id, memo) = commit_of(&mut menu, 3);
        assert_eq!((stream_id, memo.is_some()), (42, true), "control: a changed pick carries its memo");
        assert_eq!(commit_of(&mut menu, 3), (42, None), "OK on the track that is already checked remembers nothing");
        assert_eq!(commit_of(&mut menu, 0), (0, Some(SubtitleMemo::Off)), "Off after a track is a change, remembered as Off");
        assert_eq!(commit_of(&mut menu, 0), (0, None), "and OK on that Off again is not");
    }

    /// Re-picking the already-active row is not a change: no commit, same as the pre-refactor
    /// behaviour this test protects against a regression in.
    #[test]
    fn audio_reselecting_the_active_row_dismisses_without_a_commit() {
        let ps = plx_media::route::PlaybackSession::IDLE;
        let store = store_with_audio(vec![plx_data::metadata::Stream {
            id: 10,
            index: 0,
            codec: "aac".into(),
            channels: 2,
            default: true,
            ..Default::default()
        }]);
        let mut menu = TrackMenuState::new(&ps, store.view(), 0, Vec::new());
        menu.focus_row(0);
        assert_eq!(menu.on_ok(store.view()), TrackOk::Dismiss);
    }

    /// [`TrackRow`]'s Audio-tab identities, with no enhancement offered: one [`TrackRow::Audio`]
    /// per audio track, in the same order they were drawn, and nothing else — varying the track
    /// count to prove the map tracks the list rather than assuming a fixed length.
    #[test]
    fn audio_targets_map_one_row_per_track_with_no_enhancement() {
        for n in [0usize, 1, 3] {
            let ps = plx_media::route::PlaybackSession::IDLE;
            let audio = (0..n)
                .map(|i| plx_data::metadata::Stream {
                    id: 10 + i as i64,
                    index: i as i64,
                    codec: "aac".into(),
                    channels: 2,
                    default: i == 0,
                    ..Default::default()
                })
                .collect();
            let store = store_with_audio(audio);
            let menu = TrackMenuState::new(&ps, store.view(), 0, Vec::new());
            let want: Vec<TrackRow> = (0..n).map(TrackRow::Audio).collect();
            assert_eq!(menu.ids(), want, "n={n}");
        }
    }
}

/// Issue #266 PR 4: the Audio tab's Boost dialog / Normalize loudness toggle rows. The offer/
/// refusal gating (I1-I7) is graded once, pure, over `route::plan::enhancements_offered` by PR
/// 2/3's own suites; these tests instead pin the MENU's own contract on top of that predicate:
/// the rows are ABSENT (never greyed — I1/I2) exactly when the live route does not offer them,
/// PRESENT with the right labels/toggle-state when it does, and a press flips the right bit and
/// keeps the panel open.
#[cfg(test)]
mod enhancement_menu_tests {
    use super::*;
    use super::tests::store_with_audio;
    use plx_media::route::{enhancement_test_session, reset_player_control_for_test, EnhTestFixture};

    /// One playing audio track — enough for `tracks(meta)` to be `Some` so `build_audio` does not
    /// take its "no playing item" early return. The enhancement offer itself is driven entirely by
    /// the `PlaybackSession` (`EnhTestFixture`), never by this store.
    fn one_track_store() -> plx_data::stores::metadata::MetadataStore {
        store_with_audio(vec![plx_data::metadata::Stream {
            id: 501,
            index: 0,
            codec: "ac3".into(),
            channels: 2,
            default: true,
            ..Default::default()
        }])
    }

    /// Build the Audio tab against `route`. Caller holds `testlock::serial()` — `EnhTestFixture`
    /// touches the process-global server registry and (when `in_flight`) `PLAYER_CONTROL`.
    fn audio_tab(route: EnhTestFixture) -> (TrackMenuState, plx_media::route::PlaybackSession) {
        let (ps, _sid) = enhancement_test_session(route);
        let store = one_track_store();
        let menu = TrackMenuState::new(&ps, store.view(), 0, Vec::new());
        (menu, ps)
    }

    fn teardown(ps: &plx_media::route::PlaybackSession) {
        reset_player_control_for_test(ps);
        plx_media::route::restore_quality(plx_media::route::Quality::Original);
        plx_plex::plex::reset_servers_for_test();
    }

    /// **The other tab's warm is speculative to the recorder** (spec §5): its form build and
    /// layout ask the measure about a page no frame draws, so a replay lacking those keys answers
    /// 0.0 instead of refusing.
    #[test]
    fn the_background_warm_is_not_charged_against_a_strict_replay() {
        use plx_ui::rec::{Measurements, TableMeasure};
        let _g = plx_base::testlock::serial();
        plx_gfx::text::reset_prewarm_for_test();
        let (mut menu, ps) = audio_tab(EnhTestFixture::default());
        let store = one_track_store();
        let replay = Measurements::Replay(TableMeasure::new(std::collections::HashMap::new()));
        menu.warm_other_tab(&ps, store.view(), &replay);
        assert!(menu.background_owner.is_some(), "premise: the warm ran");
        assert_eq!(replay.drain(), Ok(Vec::new()), "the warm's queries are not strict replay queries");
        plx_gfx::text::reset_prewarm_for_test();
        teardown(&ps);
    }

    /// **A closing menu's drop leaves a newer menu's background queue alone**: `ModalStack` keeps
    /// a dismissed surface alive through its fade-out, so the old menu drops after the reopened
    /// one has parked its own warm.
    #[test]
    fn a_closing_menus_drop_keeps_the_newer_menus_background_queue() {
        use plx_ui::fixture::FixtureMeasure as M;
        let _g = plx_base::testlock::serial();
        plx_gfx::text::reset_prewarm_for_test();
        let (mut old, ps) = audio_tab(EnhTestFixture::default());
        let store = one_track_store();
        old.warm_other_tab(&ps, store.view(), &M);
        assert!(plx_gfx::text::background_prewarm_pending(), "premise: the old menu parked a warm");
        let mut new = TrackMenuState::new(&ps, store.view(), 0, Vec::new());
        new.warm_other_tab(&ps, store.view(), &M);
        drop(old);
        assert!(plx_gfx::text::background_prewarm_pending(), "the old menu's drop wiped the new menu's queue");
        drop(new);
        assert!(!plx_gfx::text::background_prewarm_pending(), "the current owner clears on drop");
        plx_gfx::text::reset_prewarm_for_test();
        teardown(&ps);
    }

    // ---- absent: I1-I7 ---------------------------------------------------------------------

    #[test]
    fn enh_rows_absent_no_pass() {
        let _g = plx_base::testlock::serial();
        let (menu, ps) =
            audio_tab(EnhTestFixture { pass: plx_plex::plex::serverinfo::Subscription::No, ..Default::default() });
        assert_eq!(menu.enhance_shown, None);
        assert_eq!(menu.menu.form().table.sections.len(), 1, "track list only — no second section at all");
        teardown(&ps);
    }

    #[test]
    fn enh_rows_absent_unknown_subscription() {
        let _g = plx_base::testlock::serial();
        let (menu, ps) = audio_tab(EnhTestFixture {
            pass: plx_plex::plex::serverinfo::Subscription::Unknown,
            ..Default::default()
        });
        assert_eq!(menu.enhance_shown, None);
        teardown(&ps);
    }

    /// M7: a known-but-not-yet-analyzed (or definitively incapable) carried track reads the same to
    /// a viewer either way — Disabled(NotAnalyzed), not Hidden (owner direction, 2026-09-29).
    #[test]
    fn enh_rows_disabled_incapable_track() {
        let _g = plx_base::testlock::serial();
        let (menu, ps) = audio_tab(EnhTestFixture { carried_capable: Some(false), ..Default::default() });
        assert_eq!(menu.enhance_disabled, Some(plx_media::route::DisabledReason::NotAnalyzed));
        let note = menu.menu.form().table.sections[1].rows.last().unwrap();
        assert_eq!(note.label, plx_os::i18n::msg::widgets_tracks_enh_reason_not_analyzed());
        teardown(&ps);
    }

    /// M7: a usable-base-layer Dolby Vision source is offered the plain remux, with no
    /// Dolby-Vision-off note: whether the copied remux keeps DV is settled by its `/decision`
    /// (`copied_video_dv`), and a copy keeps it.
    #[test]
    fn enh_rows_offered_dv_is_plain_remux() {
        let _g = plx_base::testlock::serial();
        let (menu, ps) = audio_tab(EnhTestFixture { dv_declared: true, ..Default::default() });
        assert_eq!(menu.enhance_route, Some(plx_media::route::EnhancementRoute::Remux));
        assert!(menu.enhance_shown.is_some());
        let last = menu.menu.form().table.sections[1].rows.last().unwrap();
        assert_ne!(last.label, plx_os::i18n::msg::widgets_tracks_enh_note_burn());
        assert_ne!(last.label, plx_os::i18n::msg::widgets_tracks_enh_note_sidecar());
        assert_eq!(menu.menu.form().table.sections[1].rows.len(), 2, "the two DSP toggles and no note row");
        teardown(&ps);
    }

    /// P5 (or a dual layer without a cross-compatible base layer): no copy of the base layer is
    /// ever correct, so there is nothing the enhancement's remux could decorate — Disabled, not
    /// Hidden (owner direction, 2026-09-29).
    #[test]
    fn enh_rows_disabled_dv_unusable_base() {
        let _g = plx_base::testlock::serial();
        let (menu, ps) = audio_tab(EnhTestFixture { dv_base_unusable: true, ..Default::default() });
        assert_eq!(menu.enhance_disabled, Some(plx_media::route::DisabledReason::DolbyVisionUnusable));
        assert_eq!(menu.enhance_shown, None);
        let note = menu.menu.form().table.sections[1].rows.last().unwrap();
        assert_eq!(note.label, plx_os::i18n::msg::widgets_tracks_enh_reason_dv_unusable());
        teardown(&ps);
    }

    /// A declared DV source with an embedded subtitle on screen: PMS measured copying the video
    /// regardless of a burn request and silently dropping the subtitle — Disabled, telling the
    /// viewer to turn subtitles off to use it.
    #[test]
    fn enh_rows_disabled_dv_with_embedded_subtitle() {
        let _g = plx_base::testlock::serial();
        let (menu, ps) = audio_tab(EnhTestFixture {
            dv_declared: true,
            subtitle_effect: plx_media::route::SubtitleEffect::Embedded,
            ..Default::default()
        });
        assert_eq!(menu.enhance_disabled, Some(plx_media::route::DisabledReason::DolbyVisionSubtitle));
        let note = menu.menu.form().table.sections[1].rows.last().unwrap();
        assert_eq!(note.label, plx_os::i18n::msg::widgets_tracks_enh_reason_dv_subtitle());
        teardown(&ps);
    }

    /// M7: an embedded subtitle no longer withdraws the offer (I6) — it routes to a forced re-
    /// encode that burns it in, and the toggle stays enabled with a plain-language note.
    #[test]
    fn enh_rows_offered_embedded_subtitle_burns() {
        let _g = plx_base::testlock::serial();
        let (menu, ps) = audio_tab(EnhTestFixture {
            subtitle_effect: plx_media::route::SubtitleEffect::Embedded,
            ..Default::default()
        });
        assert_eq!(menu.enhance_route, Some(plx_media::route::EnhancementRoute::Burn));
        assert!(menu.enhance_shown.is_some());
        let note = menu.menu.form().table.sections[1].rows.last().unwrap();
        assert_eq!(note.label, plx_os::i18n::msg::widgets_tracks_enh_note_burn());
        teardown(&ps);
    }

    /// An external (sidecar) subtitle the client draws itself is unaffected by the enhancement —
    /// still an ordinary remux, with a reassuring note.
    #[test]
    fn enh_rows_offered_sidecar_subtitle_unaffected() {
        let _g = plx_base::testlock::serial();
        let (menu, ps) = audio_tab(EnhTestFixture {
            subtitle_effect: plx_media::route::SubtitleEffect::Sidecar,
            ..Default::default()
        });
        assert_eq!(menu.enhance_route, Some(plx_media::route::EnhancementRoute::Remux));
        assert!(menu.enhance_shown.is_some());
        let note = menu.menu.form().table.sections[1].rows.last().unwrap();
        assert_eq!(note.label, plx_os::i18n::msg::widgets_tracks_enh_note_sidecar());
        teardown(&ps);
    }

    /// A quality that is NOT Original in force (Auto on HLS, a fixed rung) is the one case that
    /// may say "only at Original quality"; M7: visible-and-dim, not hidden.
    #[test]
    fn enh_rows_disabled_hls_under_auto_blames_quality() {
        let _g = plx_base::testlock::serial();
        let (menu, ps) = audio_tab(EnhTestFixture {
            remux: Some(false),
            quality: plx_media::route::Quality::Auto,
            ..Default::default()
        });
        assert_eq!(menu.enhance_disabled, Some(plx_media::route::DisabledReason::NotOriginalQuality));
        let note = menu.menu.form().table.sections[1].rows.last().unwrap();
        assert_eq!(note.label, plx_os::i18n::msg::widgets_tracks_enh_reason_quality());
        teardown(&ps);
    }

    #[test]
    fn enh_rows_disabled_fixed_rung_blames_quality() {
        let _g = plx_base::testlock::serial();
        let (menu, ps) = audio_tab(EnhTestFixture {
            remux: Some(false),
            base_present: false,
            quality: plx_media::route::Quality::P720,
            ..Default::default()
        });
        assert_eq!(menu.enhance_disabled, Some(plx_media::route::DisabledReason::NotOriginalQuality));
        teardown(&ps);
    }

    /// The owner's report: the note said "only at Original quality" while the Quality row read
    /// Original. A non-copy route under Original must never blame the quality.
    #[test]
    fn enh_rows_disabled_under_original_never_blames_quality() {
        let _g = plx_base::testlock::serial();
        for fixture in [
            EnhTestFixture {
                base_present: false,
                declined: Some(plx_media::route::OriginalDeclined::Relay),
                ..Default::default()
            },
            EnhTestFixture {
                base_present: false,
                declined: Some(plx_media::route::OriginalDeclined::VideoNeedsConverting),
                ..Default::default()
            },
            EnhTestFixture {
                base_present: false,
                declined: Some(plx_media::route::OriginalDeclined::TrackPickDropped),
                ..Default::default()
            },
            EnhTestFixture { base_present: false, ..Default::default() },
        ] {
            let (menu, ps) = audio_tab(fixture);
            assert_eq!(menu.enhance_disabled, Some(plx_media::route::DisabledReason::NotCopyable));
            let note = menu.menu.form().table.sections[1].rows.last().unwrap();
            assert_eq!(note.label, plx_os::i18n::msg::widgets_tracks_enh_reason_not_copyable());
            assert_ne!(note.label, plx_os::i18n::msg::widgets_tracks_enh_reason_quality());
            teardown(&ps);
        }
    }

    /// A track pick the Original route could not follow dropped the candidate; under Auto (on HLS)
    /// the quality in force is the honest reason.
    #[test]
    fn enh_rows_disabled_after_a_dropped_pick_under_auto_blames_quality() {
        let _g = plx_base::testlock::serial();
        let (menu, ps) = audio_tab(EnhTestFixture {
            remux: Some(false),
            base_present: false,
            quality: plx_media::route::Quality::Auto,
            declined: Some(plx_media::route::OriginalDeclined::TrackPickDropped),
            ..Default::default()
        });
        assert_eq!(menu.enhance_disabled, Some(plx_media::route::DisabledReason::NotOriginalQuality));
        teardown(&ps);
    }

    /// A burn re-encodes the picture, so the Quality row says "Converted"; the Audio tab explains
    /// its own state there (the burn note) rather than a converting reason.
    #[test]
    fn enh_rows_under_a_burn_explain_the_burn_not_a_conversion() {
        let _g = plx_base::testlock::serial();
        for fixture in [
            EnhTestFixture {
                subtitle_effect: plx_media::route::SubtitleEffect::Embedded,
                applied: plx_plex::plex::AudioEnhancements { boost_dialog: true, normalize_loudness: false },
                applied_burn: true,
                ..Default::default()
            },
            EnhTestFixture {
                subtitle_effect: plx_media::route::SubtitleEffect::Embedded,
                remux: Some(false),
                ..Default::default()
            },
        ] {
            let (menu, ps) = audio_tab(fixture);
            assert!(plx_media::route::original_is_converted(&ps), "the picture is re-encoded");
            assert_eq!(menu.enhance_route, Some(plx_media::route::EnhancementRoute::Burn));
            assert_eq!(menu.enhance_disabled, None);
            let note = menu.menu.form().table.sections[1].rows.last().unwrap();
            assert_eq!(note.label, plx_os::i18n::msg::widgets_tracks_enh_note_burn());
            teardown(&ps);
        }
    }

    /// Original picked and the server converting the video: the Quality row reads
    /// "Original · Converted" and the note agrees (one fact).
    #[test]
    fn enh_rows_disabled_while_the_server_converts() {
        let _g = plx_base::testlock::serial();
        let (menu, ps) = audio_tab(EnhTestFixture { remux: Some(false), ..Default::default() });
        assert_eq!(menu.enhance_disabled, Some(plx_media::route::DisabledReason::ServerConverting));
        assert!(plx_media::route::original_is_converted(&ps));
        let note = menu.menu.form().table.sections[1].rows.last().unwrap();
        assert_eq!(note.label, plx_os::i18n::msg::widgets_tracks_enh_reason_converting());
        teardown(&ps);
    }

    /// Force Direct Play never computes an `auto_original` candidate; the note names the setting.
    #[test]
    fn enh_rows_disabled_forced() {
        let _g = plx_base::testlock::serial();
        let (menu, ps) = audio_tab(EnhTestFixture {
            base_present: false,
            quality: plx_media::route::Quality::Auto,
            declined: Some(plx_media::route::OriginalDeclined::ForcedDirectPlay),
            ..Default::default()
        });
        assert_eq!(menu.enhance_disabled, Some(plx_media::route::DisabledReason::ForcedDirectPlay));
        let note = menu.menu.form().table.sections[1].rows.last().unwrap();
        assert_eq!(note.label, plx_os::i18n::msg::widgets_tracks_enh_reason_forced());
        teardown(&ps);
    }

    #[test]
    fn enh_rows_disabled_refused() {
        let _g = plx_base::testlock::serial();
        let (menu, ps) = audio_tab(EnhTestFixture { refused: true, ..Default::default() });
        assert_eq!(menu.enhance_disabled, Some(plx_media::route::DisabledReason::ServerRefused));
        let note = menu.menu.form().table.sections[1].rows.last().unwrap();
        assert_eq!(note.label, plx_os::i18n::msg::widgets_tracks_enh_reason_refused());
        teardown(&ps);
    }

    #[test]
    fn enh_rows_disabled_server_default_audio() {
        let _g = plx_base::testlock::serial();
        let (menu, ps) = audio_tab(EnhTestFixture { carried_capable: None, ..Default::default() });
        assert_eq!(menu.enhance_disabled, Some(plx_media::route::DisabledReason::NotAnalyzed));
        teardown(&ps);
    }

    // ---- present -----------------------------------------------------------------------------

    #[test]
    fn enh_rows_present_pass_capable_direct() {
        let _g = plx_base::testlock::serial();
        let (menu, ps) = audio_tab(EnhTestFixture { remux: None, ..Default::default() });
        assert!(menu.enhance_shown.is_some());
        assert_eq!(menu.menu.form().table.sections.len(), 2, "track list + the headerless enhancement section");
        let enh = &menu.menu.form().table.sections[1];
        assert_eq!(enh.header, "");
        assert_eq!(enh.rows.len(), 2);
        assert_eq!(enh.rows[0].label, plx_os::i18n::msg::widgets_tracks_boost_dialog());
        assert_eq!(enh.rows[1].label, plx_os::i18n::msg::widgets_tracks_normalize_loudness());
        teardown(&ps);
    }

    /// `TrackMenuState::row_for_audio_target` is the `/tmp/plxnative-menupick` named-target
    /// resolver: `"boost"`/`"loudness"` map to the two toggle rows AFTER the one track, and any
    /// other name is `None` rather than a guess — the same "unknown name, no commit" contract
    /// `menupick_arm` logs on.
    #[test]
    fn row_for_audio_target_resolves_boost_and_loudness_when_shown() {
        let _g = plx_base::testlock::serial();
        let (menu, ps) = audio_tab(EnhTestFixture { remux: None, ..Default::default() });
        assert_eq!(menu.row_for_audio_target("boost"), Some(1), "row 0 is the one track");
        assert_eq!(menu.row_for_audio_target("loudness"), Some(2));
        assert_eq!(menu.row_for_audio_target("normalize_loudness"), None, "the old op-name spelling is not a row name");
        assert_eq!(menu.row_for_audio_target("bogus"), None);
        teardown(&ps);
    }

    /// Without an offer, the DSP rows are not built at all, so their names resolve to nothing —
    /// never to a stale row from a previous build.
    #[test]
    fn row_for_audio_target_none_without_enhancement_rows() {
        let _g = plx_base::testlock::serial();
        let (menu, ps) =
            audio_tab(EnhTestFixture { pass: plx_plex::plex::serverinfo::Subscription::No, ..Default::default() });
        assert_eq!(menu.row_for_audio_target("boost"), None);
        assert_eq!(menu.row_for_audio_target("loudness"), None);
        teardown(&ps);
    }

    #[test]
    fn enh_rows_present_pass_capable_enhanced_remux() {
        let _g = plx_base::testlock::serial();
        let (menu, ps) = audio_tab(EnhTestFixture {
            remux: Some(true),
            applied: plx_plex::plex::AudioEnhancements { boost_dialog: true, normalize_loudness: false },
            ..Default::default()
        });
        assert!(menu.enhance_shown.is_some());
        let enh = &menu.menu.form().table.sections[1];
        assert_eq!(enh.rows[0].toggle, Some(true));
        assert_eq!(enh.rows[1].toggle, Some(false));
        teardown(&ps);
    }

    // ---- row indices / toggling ---------------------------------------------------------------

    #[test]
    fn enh_rows_follow_audio_rows_indices_stable() {
        let _g = plx_base::testlock::serial();
        let (ps, _sid) = enhancement_test_session(EnhTestFixture::default());
        let store = store_with_audio(vec![
            plx_data::metadata::Stream {
                id: 501,
                index: 0,
                codec: "ac3".into(),
                channels: 2,
                default: true,
                ..Default::default()
            },
            plx_data::metadata::Stream { id: 502, index: 1, codec: "aac".into(), channels: 2, ..Default::default() },
        ]);
        let menu = TrackMenuState::new(&ps, store.view(), 0, Vec::new());
        assert_eq!(menu.menu.form().table.sections[0].rows.len(), 2, "both tracks in the track section");
        let enh = &menu.menu.form().table.sections[1];
        assert_eq!(enh.rows.len(), 2, "the toggle rows sit in their own section, right after the tracks");
        assert_eq!(
            menu.ids(),
            vec![TrackRow::Audio(0), TrackRow::Audio(1), TrackRow::Boost, TrackRow::Loudness],
            "the row map names both tracks, then Boost, then Loudness, in drawn order"
        );
        teardown(&ps);
    }

    #[test]
    fn enh_ok_toggles_and_keeps_open() {
        let _g = plx_base::testlock::serial();
        let (mut menu, ps) = audio_tab(EnhTestFixture::default());
        let store = one_track_store();
        menu.focus_row(1); // row 0 = the one audio track; row 1 = Boost dialog
        let outcome = menu.on_ok(store.view());
        assert_eq!(
            outcome,
            TrackOk::Commit {
                commit: TrackCommit::AudioEnhancement(plx_plex::plex::AudioEnhancements {
                    boost_dialog: true,
                    normalize_loudness: false,
                }),
                keep_open: true,
            }
        );
        assert_eq!(menu.menu.form().table.sections[1].rows[0].toggle, Some(true));

        // a second press on the SAME row flips it back, and the panel is still open to take it
        let outcome = menu.on_ok(store.view());
        assert_eq!(
            outcome,
            TrackOk::Commit {
                commit: TrackCommit::AudioEnhancement(plx_plex::plex::AudioEnhancements::NONE),
                keep_open: true,
            }
        );
        teardown(&ps);
    }

    #[test]
    fn enh_row_shows_desired_while_pending_applied_otherwise() {
        let _g = plx_base::testlock::serial();
        // Settled (no user edit queued): the row reads what the contract actually APPLIED.
        let (menu, ps) = audio_tab(EnhTestFixture {
            applied: plx_plex::plex::AudioEnhancements { boost_dialog: false, normalize_loudness: true },
            ..Default::default()
        });
        assert_eq!(
            menu.enhance_shown,
            Some(plx_plex::plex::AudioEnhancements { boost_dialog: false, normalize_loudness: true }),
        );
        teardown(&ps);
        drop(_g);

        // In flight (a user edit queued, not yet settled): the row reads the DESIRED preference.
        let _g = plx_base::testlock::serial();
        let desired = plx_plex::plex::AudioEnhancements { boost_dialog: true, normalize_loudness: true };
        plx_media::player::set_audio_enhancements(desired);
        let (menu, ps) = audio_tab(EnhTestFixture { in_flight: true, ..Default::default() });
        assert_eq!(menu.enhance_shown, Some(desired));
        plx_media::player::set_audio_enhancements(plx_plex::plex::AudioEnhancements::NONE);
        teardown(&ps);
    }

    #[test]
    fn enh_row_stops_reading_on_once_a_live_refusal_settles() {
        let _g = plx_base::testlock::serial();
        // Opens reading Normalize Loudness ON — the same shape `on_ok`'s own optimistic
        // `self.enhance_shown = Some(a)` leaves a freshly-picked row in, before the server has
        // answered.
        let (mut menu, ps_ok) = audio_tab(EnhTestFixture {
            applied: plx_plex::plex::AudioEnhancements { boost_dialog: false, normalize_loudness: true },
            ..Default::default()
        });
        assert_eq!(menu.menu.form().table.sections[1].rows[1].toggle, Some(true));

        // The SAME playback settles as Refused (I5 excludes it from the offer entirely) — a LIVE
        // change this menu never caused, delivered exactly the way `PlayerOverlayScreen`'s Tick
        // handler feeds it: a fresh `&PlaybackSession` from the host every frame, not a rebuild
        // the panel triggers itself.
        let (ps_refused, _sid2) = enhancement_test_session(EnhTestFixture { refused: true, ..Default::default() });
        let store = one_track_store();
        menu.update(0.0, &plx_ui::fixture::FixtureMeasure, &ps_refused, store.view());
        assert_eq!(
            menu.enhance_shown, None,
            "a settled refusal must drop the optimistic On reading, not leave a row reading On"
        );
        // M7: the refusal is now a plain-language `Disabled` reason, not a vanished section — the
        // rows stay, dim, reading Off, with a one-line note naming why.
        assert_eq!(menu.enhance_disabled, Some(plx_media::route::DisabledReason::ServerRefused));
        assert_eq!(menu.menu.form().table.sections.len(), 2, "the headerless DSP section stays, dim, with its reason");
        assert_eq!(menu.menu.form().table.sections[1].rows[1].toggle, Some(false));
        assert!(menu.menu.form().table.sections[1].rows[1].dim);

        teardown(&ps_ok);
    }

    /// **A rebuilt page's strings are queued by the screen's `prepare`, ahead of the draw.** On the player
    /// route the draw's first framebuffer command waits ~15 ms for a free back buffer, so text a
    /// new page met cold in its draw stacked on top of that wait: a 26.7 ms frame on the TV
    /// (`clear:12.8 … textx8:7.4`) on the first visit to each Tracks sub-page. `PanelMotion::
    /// prewarm_text` walks the live table through the recorder from the menu's `prepare` (every presenting frame, after the
    /// frame's rebuilds), once per table layout; the queue is drained on the presenting side (`app::run::prepare_window`) and
    /// NEVER in `prepare`, because a frame that does not present uploads nothing (spec §10).
    #[test]
    fn update_rasterises_the_live_pages_text_before_the_draw() {
        use plx_ui::fixture::FixtureMeasure as M;
        let _g = plx_base::testlock::serial();
        let (menu, ps) = audio_tab(EnhTestFixture::default());
        plx_gfx::text::reset_prewarm_for_test();
        // a held modal's leftover must not eat the drain's budget
        plx_gfx::text::queue_prewarm(c"stale held string".as_ptr(), 24, 0);
        menu.menu().prepare(&M);
        let labels: Vec<String> =
            menu.menu.form().table.sections.iter().flat_map(|s| s.rows.iter()).map(|r| r.label.clone()).collect();
        assert!(!labels.is_empty(), "premise: the Audio tab has rows");
        // `prepare` alone is a frame that may not present: it records, it uploads nothing.
        assert!(plx_gfx::text::prewarm_pending(), "prepare queued the page's strings");
        for label in &labels {
            assert!(
                !plx_gfx::text::prewarm_resident_any_size_for_test(label.as_bytes()),
                "{label:?} was uploaded by prepare, which may run on a frame that does not present"
            );
        }
        // The presenting side's drain rasterises them, up to its time budget.
        plx_ui::panel_motion::PanelMotion::drain_queued_text_for_test();
        let resident =
            labels.iter().filter(|l| plx_gfx::text::prewarm_resident_any_size_for_test(l.as_bytes())).count();
        assert!(resident > 0, "the drain rasterised none of the page's strings");
        assert!(
            !plx_gfx::text::prewarm_resident_any_size_for_test(b"stale held string"),
            "the walk's queue must replace, not extend, what a held surface left"
        );

        // The same layout is walked once, not every frame.
        plx_gfx::text::reset_prewarm_for_test();
        menu.menu().prepare(&M);
        assert!(
            !plx_gfx::text::prewarm_resident_any_size_for_test(labels[0].as_bytes()),
            "an unchanged layout was walked again"
        );
        teardown(&ps);
    }

    /// **The root page's strings are resident before the OPEN frame draws, with no `update` yet.**
    /// A surface mounts after its frame's Tick fan-out was built, so `update` (the walk above)
    /// first runs a frame late: the open frame met `textx4:2.1 … textx4:10.8` cold on the TV.
    /// [`plx_ui::menu::Menu::prepare`] is the screen's `prepare` hook, which runs after the mount on the same frame;
    /// the presenting side's drain then uploads what it queued.
    ///
    /// Observed RED with `prepare` a no-op: nothing pending, no label resident.
    #[test]
    fn prepare_makes_the_root_strings_resident_without_an_update() {
        use plx_ui::fixture::FixtureMeasure as M;
        let _g = plx_base::testlock::serial();
        let (menu, ps) = audio_tab(EnhTestFixture::default());
        plx_gfx::text::reset_prewarm_for_test();
        menu.menu().prepare(&M);
        assert!(plx_gfx::text::prewarm_pending(), "prepare queued the root page's strings");
        let labels: Vec<String> = menu
            .menu
            .form()
            .table
            .sections
            .iter()
            .flat_map(|s| s.rows.iter())
            .map(|r| r.label.clone())
            .filter(|l| !l.is_empty())
            .collect();
        assert!(!labels.is_empty(), "premise: the Audio tab has rows");
        for label in &labels {
            assert!(
                !plx_gfx::text::prewarm_resident_any_size_for_test(label.as_bytes()),
                "{label:?} was uploaded by a walk, which may run on a frame that does not present"
            );
        }
        plx_ui::panel_motion::PanelMotion::drain_queued_text_for_test();
        assert!(
            labels.iter().any(|l| plx_gfx::text::prewarm_resident_any_size_for_test(l.as_bytes())),
            "the presenting side's drain rasterised none of the root page"
        );
        // The same layout is walked once: the first `update` does not queue it again.
        plx_gfx::text::clear_prewarm();
        menu.menu().prepare(&M);
        assert!(!plx_gfx::text::prewarm_pending(), "an unchanged layout was walked again by warm_open");
        let mut menu = menu;
        menu.update(0.016, &M, &ps, plx_data::stores::metadata::MetadataStore::default().view());
        assert!(!plx_gfx::text::prewarm_pending(), "the first update walked the layout again");
        teardown(&ps);
    }

    /// **An idle menu has the OTHER tab's strings resident before the first switch.** The key
    /// rebuilds the table after the frame's `update`, so the live page's prewarm cannot cover a
    /// tab switch: on the TV the first switch to Audio drew `textx8:9.5` in a 24.8–29.0 ms frame.
    #[test]
    fn an_idle_menu_warms_the_other_tabs_strings_before_a_switch() {
        use plx_ui::fixture::FixtureMeasure as M;
        let _g = plx_base::testlock::serial();
        let (ps, _sid) = enhancement_test_session(EnhTestFixture::default());
        let mut store = plx_data::stores::metadata::MetadataStore::default();
        let sub = |id: i64, index: i64, lang: &str, code: &str| metadata::Stream {
            id,
            index,
            lang: lang.into(),
            lang_code: code.into(),
            codec: "srt".into(),
            ..Default::default()
        };
        let mut item = metadata::PlayingItem::with_subs(vec![
            sub(601, 2, "Spanish", "spa"),
            sub(602, 3, "Czech", "ces"),
        ]);
        item.audio = vec![metadata::Stream { id: 501, index: 0, codec: "ac3".into(), channels: 2, default: true, ..Default::default() }];
        assert!(store.run(plx_data::stores::metadata::MetadataCmd::InstallPlaying(Some(item))));
        let mut menu = TrackMenuState::new(&ps, store.view(), 0, Vec::new());
        plx_gfx::text::reset_prewarm_for_test();
        // A second of presented frames on the Audio tab: open, settle, drain. The first frame
        // drains the live page; every later one drains the other tab's strings in the
        // background, as many as the frame's time budget admits (the host clock charges 1 ms a
        // string; on the TV the whole tab in one frame was `warmdrain:11.4`, a 21.3 ms frame right
        // after the open).
        for frame in 0..60 {
            menu.update(0.016, &M, &ps, store.view());
            let drained = plx_ui::panel_motion::PanelMotion::drain_queued_text_for_test();
            // The draw drops whatever the live queue still holds (`ui::dispatch`, every frame
            // with no page warm), which on the TV left the background warm one string deep.
            plx_gfx::text::clear_prewarm();
            if frame > 0 {
                assert!(drained <= 3, "frame {frame} rasterised {drained} background strings");
            }
        }
        menu.focus_tab(&ps, store.view(), 1);
        let labels: Vec<String> = menu
            .menu
            .form()
            .table
            .sections
            .iter()
            .flat_map(|s| s.rows.iter())
            .map(|r| r.label.clone())
            .filter(|l| !l.is_empty())
            .collect();
        assert!(!labels.is_empty(), "premise: the Subtitles tab has rows");
        let cold: Vec<&String> =
            labels.iter().filter(|l| !plx_gfx::text::prewarm_resident_any_size_for_test(l.as_bytes())).collect();
        assert!(cold.is_empty(), "the switch met these Subtitles labels cold: {cold:?}");
        teardown(&ps);
    }

    /// **A page walked while the other tab's warm is still draining does not cancel it.** A live
    /// walk replaces the live queue and the draw empties it, but the background queue is neither:
    /// on the TV the osc's first sub-page push, a few frames after the open, used to wipe the
    /// one-a-frame warm, and the first switch to Audio met `textx7:6.6` cold.
    #[test]
    fn a_live_walk_that_interrupts_the_other_tabs_warm_requeues_it() {
        use plx_ui::fixture::FixtureMeasure as M;
        let _g = plx_base::testlock::serial();
        let (ps, _sid) = enhancement_test_session(EnhTestFixture::default());
        let mut store = plx_data::stores::metadata::MetadataStore::default();
        let sub = |id: i64, index: i64, lang: &str, code: &str| metadata::Stream {
            id,
            index,
            lang: lang.into(),
            lang_code: code.into(),
            codec: "srt".into(),
            ..Default::default()
        };
        let mut item = metadata::PlayingItem::with_subs(vec![
            sub(601, 2, "Spanish", "spa"),
            sub(602, 3, "Czech", "ces"),
        ]);
        item.audio = vec![
            metadata::Stream {
                id: 501,
                index: 0,
                lang: "English".into(),
                codec: "ac3".into(),
                channels: 2,
                default: true,
                ..Default::default()
            },
            metadata::Stream {
                id: 502,
                index: 1,
                lang: "German".into(),
                codec: "aac".into(),
                channels: 6,
                ..Default::default()
            },
        ];
        assert!(store.run(plx_data::stores::metadata::MetadataCmd::InstallPlaying(Some(item))));
        let mut menu = TrackMenuState::new(&ps, store.view(), 1, Vec::new());
        plx_gfx::text::reset_prewarm_for_test();
        let frame = |menu: &mut TrackMenuState| {
            menu.update(0.016, &M, &ps, store.view());
            plx_ui::panel_motion::PanelMotion::drain_queued_text_for_test();
            // What the drain left of the live queue, the draw drops (`ui::dispatch`).
            plx_gfx::text::clear_prewarm();
        };
        // The open drains the Subtitles root; the next frame queues Audio and drains one string.
        frame(&mut menu);
        frame(&mut menu);
        assert!(plx_gfx::text::background_prewarm_pending(), "premise: the Audio warm is draining");
        // Into Other languages and straight back, the way the osc walks it.
        let nav = (menu.menu.form().table.sections.iter())
            .flat_map(|s| s.rows.iter())
            .position(|r| r.label == "Other languages");
        menu.focus_row(nav.expect("premise: an Other languages row") as c_int);
        menu.on_right(&ps, store.view());
        assert!(menu.menu.depth() > 0, "premise: the page opened");
        for _ in 0..40 {
            frame(&mut menu);
        }
        menu.on_left(&ps, store.view());
        for _ in 0..80 {
            frame(&mut menu);
        }
        menu.focus_tab(&ps, store.view(), 0);
        let cold: Vec<String> = menu
            .menu
            .form()
            .table
            .sections
            .iter()
            .flat_map(|s| s.rows.iter())
            .map(|r| r.label.clone())
            .filter(|l| {
                !l.is_empty() && !plx_gfx::text::prewarm_resident_any_size_for_test(l.as_bytes())
            })
            .collect();
        assert!(cold.is_empty(), "the switch met these Audio labels cold: {cold:?}");
        teardown(&ps);
    }

    /// **A note that appears in a rebuild is sized on that same `update`.** A note's line count
    /// depends on the panel width, so it is resolved against the measure `update` now carries;
    /// before, the count a rebuild left was read by the panel height until the NEXT draw measured
    /// it, so a wrapped note's panel was one frame short.
    #[test]
    fn a_note_added_by_a_live_rebuild_sizes_the_panel_on_the_same_update() {
        use plx_ui::fixture::FixtureMeasure as M;
        let _g = plx_base::testlock::serial();
        let (mut menu, ps_ok) = audio_tab(EnhTestFixture {
            applied: plx_plex::plex::AudioEnhancements { boost_dialog: false, normalize_loudness: true },
            ..Default::default()
        });
        assert!(!menu.menu.form().table.sections.iter().flat_map(|s| s.rows.iter()).any(|r| r.is_note()), "premise: no note yet");
        let (ps_refused, _sid) = enhancement_test_session(EnhTestFixture { refused: true, ..Default::default() });
        let store = one_track_store();
        menu.update(0.0, &M, &ps_refused, store.view());
        // no draw, no panel_rect in between: read the table as `update` left it
        let after_update = menu.menu.form().table.measured_height();
        let pw = menu.menu.form().table.menu_panel_width(&M);
        menu.menu.form().table.fit_notes(pw, &M);
        let note = menu.menu.form().table.sections.iter().flat_map(|s| s.rows.iter()).find(|r| r.is_note()).expect("the refusal note");
        assert!(note.note_lines.get() >= 2, "premise: the note wraps at {pw}");
        assert_eq!(after_update, menu.menu.form().table.measured_height(), "update left the note at a stale line count");
        teardown(&ps_ok);
    }

    /// **The reported bug.** A viewer holds the Audio tab open with the Boost dialog row FOCUSED
    /// (not necessarily checked — a toggle row is never the checked track) and presses OK; the
    /// server settles the request asynchronously, and the next frame's live poll
    /// (`TrackMenuState::update`) sees the answer change and rebuilds. Before the fix,
    /// `rebuild_audio` always re-homed `table.sel` onto the checked audio track, so the drawn
    /// highlight jumped there while the ENGINE's own focus — which only moves on an actual
    /// `FocusMoved`, never fired by this poll — stayed on the toggle row: the visual cursor and the
    /// row the next OK/UP/DOWN actually acts on disagreed. `focus_key` here stands in for the
    /// engine's write-back exactly as `screens::player::overlay::PlayerOverlayScreen::step` performs
    /// it on a real `FocusMoved`, so `menu.sel()` staying put after `update` is the proof the
    /// engine's remembered element and the drawn cursor still name the same row.
    #[test]
    fn live_update_preserves_focus_on_the_toggled_row_not_the_checked_track() {
        let _g = plx_base::testlock::serial();
        let (mut menu, ps_before) = audio_tab(EnhTestFixture {
            applied: plx_plex::plex::AudioEnhancements { boost_dialog: false, normalize_loudness: false },
            ..Default::default()
        });
        // Row 0 is the one audio track (checked/active); row 1 is Boost dialog. Move the ENGINE's
        // focus there the way a real UP press's `FocusMoved` write-back does.
        assert_eq!(menu.ids()[1], TrackRow::Boost, "fixture shape: row 1 is Boost");
        assert!(menu.focus_id(TrackRow::Boost));

        // The SAME playback settles Boost dialog ON — a LIVE change this menu did not itself
        // request (mirrors the server's async `EnhancementOutcome` landing), delivered the way
        // `update` is fed every frame: a fresh `&PlaybackSession`, not a rebuild the panel triggers.
        let (ps_after, _sid2) = enhancement_test_session(EnhTestFixture {
            applied: plx_plex::plex::AudioEnhancements { boost_dialog: true, normalize_loudness: false },
            ..Default::default()
        });
        let store = one_track_store();
        menu.update(0.0, &plx_ui::fixture::FixtureMeasure, &ps_after, store.view());

        assert_eq!(
            menu.sel(),
            1,
            "the toggle row stays focused across a live poll rebuild, not snapped to the checked track"
        );
        assert_eq!(
            menu.menu.form().selected_id().copied(),
            Some(TrackRow::Boost),
            "and the row at that position is still, logically, the same Boost row"
        );

        teardown(&ps_before);
    }

    /// **The follow-up gap the previous fix left open.** The offer can VANISH entirely for a poll
    /// or two and return before the viewer acts. M7 narrowed what can cause that: a subtitle
    /// appearing no longer withdraws the offer at all (it routes to Burn or Remux instead, still
    /// drawn); the ONE thing that still flips the rows fully absent is the Plex Pass fact itself
    /// (I1/I2), which is what this fixture now simulates. While the rows are gone, `table.sel`
    /// falls back to the checked track (there is no Boost/Loudness row left to preserve identity
    /// against), and the ENGINE's own reconcile can independently clamp its stale remembered key
    /// into the smaller row count and write a DIFFERENT row back via `focus_key` — exactly the way
    /// `PlayerOverlayScreen::step`'s `FocusMoved` arm does on a real device. Simulating that clamp
    /// here (rather than the checked-track fallback) proves the fix reads back the identity that
    /// was banked before the vanish, not whatever `table.sel` happens to hold once the rows return.
    #[test]
    fn a_rows_vanish_and_return_restores_focus_on_the_toggle_row_not_wherever_the_clamp_landed() {
        let _g = plx_base::testlock::serial();
        let two_tracks = || {
            store_with_audio(vec![
                plx_data::metadata::Stream {
                    id: 501,
                    index: 0,
                    codec: "ac3".into(),
                    channels: 2,
                    default: true,
                    ..Default::default()
                },
                plx_data::metadata::Stream { id: 502, index: 1, codec: "aac".into(), channels: 2, ..Default::default() },
            ])
        };
        let (ps_before, _sid_before) = enhancement_test_session(EnhTestFixture::default());
        let store = two_tracks();
        let mut menu = TrackMenuState::new(&ps_before, store.view(), 0, Vec::new());
        assert_eq!(
            menu.ids(),
            vec![TrackRow::Audio(0), TrackRow::Audio(1), TrackRow::Boost, TrackRow::Loudness],
            "fixture shape: two tracks, then Boost, then Loudness"
        );
        // The engine's focus lands on Boost, the way a real UP/DOWN's `FocusMoved` write-back does.
        assert!(menu.focus_id(TrackRow::Boost));

        // The offer vanishes for a frame — under M7 only a Plex Pass flip does that (I1/I2); every
        // other gate that used to hide the rows is now a visible `Disabled` reason instead.
        let (ps_hidden, _sid_hidden) = enhancement_test_session(EnhTestFixture {
            pass: plx_plex::plex::serverinfo::Subscription::No,
            ..Default::default()
        });
        let store_hidden = two_tracks();
        menu.update(0.0, &plx_ui::fixture::FixtureMeasure, &ps_hidden, store_hidden.view());
        assert_eq!(menu.enhance_shown, None, "fixture shape: no Plex Pass withdraws the offer entirely (I1/I2)");

        // The ENGINE's own reconcile runs the same frame right after this poll (§7.3 step 6): its
        // stale remembered index (2, Boost) is now out of range for the 2-row table and clamps to
        // the last row — Track(1), not the checked Track(0) the fallback above chose. Simulate that
        // write-back exactly as `live_update_preserves_focus_on_the_toggled_row_not_the_checked_track`
        // simulates a real `FocusMoved` via `focus_key`.
        assert!(menu.focus_id(TrackRow::Audio(1)));

        // The offer returns (the subtitle switched off again) — the same live poll this menu never
        // triggered itself.
        let (ps_shown, _sid_shown) = enhancement_test_session(EnhTestFixture::default());
        let store_shown = two_tracks();
        menu.update(0.0, &plx_ui::fixture::FixtureMeasure, &ps_shown, store_shown.view());

        assert!(menu.enhance_shown.is_some(), "fixture shape: the offer is back");
        assert_eq!(
            menu.menu.form().selected_id().copied(),
            Some(TrackRow::Boost),
            "a rows-vanish-and-return round trip must restore focus to the row the viewer was \
             actually on, not wherever the vanished frame's engine-side clamp happened to land"
        );

        teardown(&ps_before);
    }

    // ---- locale + width gates ------------------------------------------------------------------

    /// **No row label ever leaks a "Plex Pass" mention**, in any shipped locale — the rows are
    /// ordinary audio settings; the gate that hid them from everyone else is never named in
    /// prose the viewer who HAS them ever reads.
    #[test]
    fn enh_locale_values_never_mention_plex_pass() {
        use plx_os::i18n::{language_on_this_thread_for_test, SHIPPED};
        for language in SHIPPED {
            let _guard = language_on_this_thread_for_test(language);
            for value in [
                plx_os::i18n::msg::widgets_tracks_boost_dialog(),
                plx_os::i18n::msg::widgets_tracks_normalize_loudness(),
            ] {
                let lower = value.to_lowercase();
                assert!(!lower.contains("plex pass"), "{language:?}: {value:?} names the gate");
            }
        }
    }

    /// **No new M7 note or reason string ever uses the engineering jargon it exists to translate
    /// away from** ("remux", "transcode", "burn", "re-encode", "sidecar", "analyzed audio stream",
    /// "base layer", "HDR10") — in any shipped locale. These strings are read by a viewer who has
    /// never heard the word "remux" and should not need to.
    #[test]
    fn enh_notes_and_reasons_never_use_jargon() {
        use plx_os::i18n::{language_on_this_thread_for_test};
        const BANNED: &[&str] = &[
            "remux",
            "transcode",
            "burn",
            "re-encode",
            "reencode",
            "sidecar",
            "analyzed audio stream",
            "base layer",
            "hdr10",
        ];
        for language in plx_os::i18n::SHIPPED {
            let _guard = language_on_this_thread_for_test(language);
            for (name, value) in [
                ("enh_note_sidecar", plx_os::i18n::msg::widgets_tracks_enh_note_sidecar()),
                ("enh_note_burn", plx_os::i18n::msg::widgets_tracks_enh_note_burn()),
                ("enh_reason_not_analyzed", plx_os::i18n::msg::widgets_tracks_enh_reason_not_analyzed()),
                ("enh_reason_dv_unusable", plx_os::i18n::msg::widgets_tracks_enh_reason_dv_unusable()),
                ("enh_reason_dv_subtitle", plx_os::i18n::msg::widgets_tracks_enh_reason_dv_subtitle()),
                ("enh_reason_quality", plx_os::i18n::msg::widgets_tracks_enh_reason_quality()),
                ("enh_reason_converting", plx_os::i18n::msg::widgets_tracks_enh_reason_converting()),
                ("enh_reason_forced", plx_os::i18n::msg::widgets_tracks_enh_reason_forced()),
                ("enh_reason_not_copyable", plx_os::i18n::msg::widgets_tracks_enh_reason_not_copyable()),
                ("enh_reason_refused", plx_os::i18n::msg::widgets_tracks_enh_reason_refused()),
                ("sub_burn_audio", plx_os::i18n::msg::widgets_tracks_sub_burn_audio()),
                ("sub_burn_quality", plx_os::i18n::msg::widgets_tracks_sub_burn_quality()),
            ] {
                let lower = value.to_lowercase();
                for word in BANNED {
                    assert!(
                        !lower.contains(word),
                        "{language:?}/{name}: {value:?} uses the banned engineering term {word:?}"
                    );
                }
            }
        }
    }

    /// **Every enhancement row fits the Audio panel in every shipped language**, same discipline
    /// as `every_subtitles_row_fits_the_panel_in_every_language` above over the Subtitles panel.
    ///
    /// `locales/be/widgets.json`'s `normalize_loudness` reads "Нармалізацыя гуку" ("normalization
    /// of sound") rather than the more literal "Нармалізацыя гучнасці" ("normalization of
    /// loudness") on purpose: the literal phrase was chosen against when the Audio panel was a fixed
    /// 560px with a 369px column, where it measured 378px (9px over) and "гуку" measured under.
    /// This test now grades every row at the shared menu cap (`MENU_MAX_W`) and at the width the
    /// hugged popover actually gets. Re-check with this test before changing the Belarusian
    /// string back; do not assume either phrase's width from the source text alone.
    #[test]
    fn enh_rows_fit_menu_cap_es_be() {
        use plx_os::i18n::{language_on_this_thread_for_test, SHIPPED};
        let mut out = Vec::new();
        for language in SHIPPED {
            let _g = plx_base::testlock::serial();
            let _guard = language_on_this_thread_for_test(language);
            let (menu, ps) = audio_tab(EnhTestFixture {
                applied: plx_plex::plex::AudioEnhancements { boost_dialog: true, normalize_loudness: true },
                ..Default::default()
            });
            out.extend(menu.menu.form().table.menu_cap_failure(&plx_base::fontcov::advances::ShippedMeasure, language.tag()));
            out.extend(menu.menu.form().table.app_fit_failures(plx_ui::table::MENU_MAX_W, language.tag()));
            out.extend(menu.menu.form().table.app_fit_failures_hugged(language.tag()));
            teardown(&ps);
        }
        plx_ui::table::assert_no_fit_failures(&out);
    }

    // ---- the converted-audio sub-line --------------------------------------------------------

    /// **A track the server would convert says so on its own sub-line**; a track the TV decodes
    /// keeps today's sub-line. One line, the value stays out of it (it is the descriptor).
    #[test]
    fn a_converted_track_names_the_server_on_its_sub_line_and_a_playable_one_does_not() {
        let _g = plx_base::testlock::serial();
        assert_eq!(audio_sub_line_for("AAC 7.1".into(), true, false), "AAC 7.1 \u{b7} converted by your server");
        assert_eq!(audio_sub_line_for("Dolby Digital 5.1".into(), false, false), "Dolby Digital 5.1");
        assert_eq!(audio_sub_line_for(String::new(), true, false), "", "no descriptor, nothing to extend");
        assert_eq!(audio_sub_line_for(String::new(), false, true), "", "no descriptor, nothing to extend");
        assert_eq!(
            audio_sub_line_for("DTS 5.1".into(), true, true),
            "DTS 5.1 \u{b7} converted by your server",
            "the server mark outranks the app's"
        );
        // the capability answer it is fed: TrueHD is outside the profile's audio list, AC-3 is not
        let truehd = metadata::Stream { codec: "truehd".into(), channels: 8, ..Default::default() };
        let ac3 = metadata::Stream { codec: "ac3".into(), channels: 6, ..Default::default() };
        let ps = plx_media::route::PlaybackSession::IDLE;
        assert!(plx_media::route::audio_converted_by_server(&ps, &truehd.codec, truehd.channels, truehd.sampling_rate));
        assert!(!plx_media::route::audio_converted_by_server(&ps, &ac3.codec, ac3.channels, ac3.sampling_rate));
    }

    /// Issue #1927: when Experimental is on and the TV's codec table carries a `TRUEHD` row, the
    /// Audio tab (which reads `PlaybackSession::snapshot()`) must not mark TrueHD as
    /// "converted by your server".
    #[test]
    fn experimental_truehd_audio_line_omits_converted_mark_across_snapshot() {
        use plx_plex::plex::session::UriEngine;
        let _g = plx_base::testlock::serial();
        let truehd = metadata::Stream { codec: "truehd".into(), channels: 8, sampling_rate: 48_000, ..Default::default() };
        let mut caps = plx_os::devcaps::Caps::assumed();
        caps.audio_channels.insert("truehd".into(), 8);
        caps.dts_restored = true;
        let mut ps = plx_media::route::PlaybackSession::IDLE;
        plx_media::route::begin_attempt_for_test(&mut ps, std::sync::Arc::new(caps));
        plx_media::route::set_uri_offer_ready_for_test(&mut ps, true);
        assert_eq!(
            audio_sub_line(&ps.publication(), "Dolby TrueHD 7.1".into(), &truehd),
            "Dolby TrueHD 7.1 \u{b7} converted by your server",
            "Standard engine keeps the server-converted mark"
        );
        plx_media::route::set_uri_engine_for_test(&mut ps, UriEngine::On);
        assert_eq!(
            audio_sub_line(&ps.publication(), "Dolby TrueHD 7.1".into(), &truehd),
            "Dolby TrueHD 7.1",
            "Experimental with TRUEHD row omits the server-converted mark even across publication()"
        );
    }

    /// **A surround track the app decodes says it plays in stereo** (Auto's very last rung, which put DTS
    /// in force on a set whose pipeline refused it): the descriptor alone ("DTS 5.1") would promise a
    /// layout the downmix does not keep. Force Direct Play never takes a surround track down, so it says
    /// nothing of the kind there. A stereo track, a track the set decodes itself and a codec nothing
    /// enabled say nothing extra, and the server mark outranks it.
    #[test]
    fn an_app_decoded_surround_track_says_it_plays_in_stereo() {
        let _g = plx_base::testlock::serial();
        assert_eq!(audio_sub_line_for("DTS 7.1".into(), false, true), "DTS 7.1 \u{b7} played in stereo");
        assert_eq!(audio_sub_line_for("DTS 7.1".into(), false, false), "DTS 7.1");
        let dts = |channels| metadata::Stream { codec: "dca".into(), channels, sampling_rate: 48_000, ..Default::default() };
        let measured = std::sync::Arc::new(plx_os::devcaps::Caps {
            app_lossy: plx_os::devcaps::AppLossy::Measured,
            ..plx_os::devcaps::Caps::assumed()
        });
        let mut ps = plx_media::route::PlaybackSession::IDLE;
        plx_media::route::begin_attempt_for_test(&mut ps, measured.clone());
        assert_eq!(audio_sub_line(&ps, "DTS 5.1".into(), &dts(6)), "DTS 5.1 \u{b7} converted by your server", "Auto: the server converts it");
        // The recovery's last rung put DTS in force: the attempt now plays the 5.1 track as stereo.
        let rung = std::sync::Arc::new((*measured).clone().with_app_lossy_for("dts"));
        plx_media::route::begin_attempt_for_test(&mut ps, rung.clone());
        assert_eq!(audio_sub_line(&ps, "DTS 5.1".into(), &dts(6)), "DTS 5.1 \u{b7} played in stereo");
        assert_eq!(audio_sub_line(&ps, "DTS 2.0".into(), &dts(2)), "DTS 2.0", "a stereo track is not a downmix");
        // Force Direct Play refuses a surround track the set cannot decode instead of mixing it down, even
        // with the codec in force: no mark, because nothing plays it.
        plx_media::route::set_direct_play_mode_for_test(&mut ps, plx_media::route::DirectPlayMode::Forced);
        assert_eq!(audio_sub_line(&ps, "DTS 5.1".into(), &dts(6)), "DTS 5.1", "Forced: no downmix, so no mark");
        plx_media::route::begin_attempt_for_test(&mut ps, measured.clone());
        assert_eq!(audio_sub_line(&ps, "DTS 5.1".into(), &dts(6)), "DTS 5.1", "Forced on a measured set: the refusal, no mark");
        let truehd = metadata::Stream { codec: "truehd".into(), channels: 8, sampling_rate: 48_000, ..Default::default() };
        assert_eq!(audio_sub_line(&ps, "Dolby TrueHD 7.1".into(), &truehd), "Dolby TrueHD 7.1", "unmeasured: not decoded here");
        let native = std::sync::Arc::new(plx_os::devcaps::Caps {
            audio: "aac,ac3,eac3,dts".into(),
            audio_channels: [("dts".into(), 6)].into(),
            ..(*measured).clone()
        });
        plx_media::route::begin_attempt_for_test(&mut ps, native);
        assert_eq!(audio_sub_line(&ps, "DTS 5.1".into(), &dts(6)), "DTS 5.1", "the set decodes it itself");
    }

    /// **The longest converted sub-line fits the Audio panel in every shipped language** — graded
    /// against the shared menu cap with the row's real measure, on the longest codec label
    /// (`Dolby Digital Plus 7.1`, `Dolby TrueHD 7.1`).
    #[test]
    fn converted_audio_sub_lines_fit_the_panel_in_every_language() {
        use plx_os::i18n::{language_on_this_thread_for_test, SHIPPED};
        let mut out = Vec::new();
        for language in SHIPPED {
            let _g = plx_base::testlock::serial();
            let _guard = language_on_this_thread_for_test(language);
            let (mut ps, _sid) = enhancement_test_session(EnhTestFixture::default());
            let mk = |id: i64, codec: &str| metadata::Stream {
                id, index: id, lang: "English".into(), lang_code: "eng".into(),
                codec: codec.into(), channels: 8, layout: "7.1".into(), default: id == 1, ..Default::default()
            };
            let store = super::tests::store_with_audio(vec![mk(1, "truehd"), mk(2, "eac3"), mk(3, "dts")]);
            let menu = TrackMenuState::new(&ps, store.view(), 0, Vec::new());
            out.extend(menu.menu.form().table.app_fit_failures(plx_ui::table::MENU_MAX_W, language.tag()));
            // The same track menu once the recovery's last rung put DTS in force on a measured set: the DTS
            // 7.1 track is decoded in the app, and its "played in stereo" line is graded the same way.
            plx_media::route::begin_attempt_for_test(&mut ps, std::sync::Arc::new(
                plx_os::devcaps::Caps {
                    app_lossy: plx_os::devcaps::AppLossy::Measured,
                    ..plx_os::devcaps::Caps::assumed()
                }
                .with_app_lossy_for("dts"),
            ));
            let menu = TrackMenuState::new(&ps, store.view(), 0, Vec::new());
            let line = audio_sub_line(&ps, "DTS 7.1".into(), &mk(3, "dts"));
            assert_ne!(line, "DTS 7.1", "{}: the app-decoded track says so", language.tag());
            out.extend(menu.menu.form().table.app_fit_failures(plx_ui::table::MENU_MAX_W, language.tag()));
            teardown(&ps);
        }
        plx_ui::table::assert_no_fit_failures(&out);
    }

    // ---- M7 follow-up: the Subtitles tab under a live Burn ------------------------------------

    /// Build the Subtitles tab against `route`, with one embedded subtitle track whose PMS id
    /// (999) matches `enhancement_test_session`'s own `cur_sub_sid` for a non-`None`
    /// `subtitle_effect` — the Subtitles-tab counterpart of [`audio_tab`].
    fn subtitles_tab(route: EnhTestFixture) -> (TrackMenuState, plx_media::route::PlaybackSession) {
        let (ps, _sid) = enhancement_test_session(route);
        let store = super::tests::store_with(vec![super::tests::stream(999, 0, "English", "eng", "")]);
        let menu = TrackMenuState::new(&ps, store.view(), 1, vec!["eng".into()]);
        (menu, ps)
    }

    fn flat_rows(menu: &TrackMenuState) -> Vec<&Row> {
        menu.menu.form().table.sections.iter().flat_map(|s| &s.rows).collect()
    }

    /// **The failing case this fix closes**: while the audio enhancement is actually burning the
    /// on-screen (embedded) subtitle into the picture, the Subtitles tab's Timing and Style rows
    /// must stay VISIBLE (not omitted the way an ordinary transcode omits Timing), drawn dim, with
    /// one plain-language note — the text is already in the video, and neither control can reach
    /// it. The track-selection rows (Off, the embedded track itself) are unaffected.
    #[test]
    fn subtitles_tab_dims_timing_and_color_under_live_burn() {
        let _g = plx_base::testlock::serial();
        let (menu, ps) = subtitles_tab(EnhTestFixture {
            subtitle_effect: plx_media::route::SubtitleEffect::Embedded,
            applied: plx_plex::plex::AudioEnhancements { boost_dialog: true, normalize_loudness: false },
            applied_burn: true,
            ..Default::default()
        });
        assert!(menu.server_burn_built(), "the live route is burning this subtitle in");

        let timing_i = menu.menu.form().index_of(&TrackRow::Timing).expect("Timing row present");
        let style_i = menu.menu.form().index_of(&TrackRow::Style).expect("Style row present");
        let rows = flat_rows(&menu);
        assert!(rows[timing_i].disabled, "Timing is disabled under a live burn");
        assert!(rows[style_i].disabled, "Style is disabled under a live burn");

        let note_i = style_i + 1;
        assert_eq!(menu.menu.form().id_at(note_i), None, "a note is an inert slot with no id");
        assert_eq!(rows[note_i].label, plx_os::i18n::msg::widgets_tracks_sub_burn_audio());
        assert!(rows[note_i].sep, "a note row is non-selectable");

        // The track rows themselves stay live: Off, and the embedded subtitle, neither dim.
        let off_i = menu.menu.form().index_of(&TrackRow::SubOff).expect("Off row present");
        assert!(!rows[off_i].disabled);
        let sub_i = menu.menu.form().index_of(&TrackRow::Sub(0)).expect("Sub(0) row present");
        assert!(!rows[sub_i].disabled);

        teardown(&ps);
    }

    /// Offered-but-not-applied (the enhancement toggle is off, or the offer is merely available)
    /// must NOT lock the rows: `track_rows::subtitles_page` locks only when the route's `burn` is `Some` (`subtitle_presenter` is `ServerBurn`),
    /// and here the live route is Direct, so Timing stays live and no reason note is drawn.
    #[test]
    fn subtitles_tab_timing_and_color_stay_live_when_not_applied() {
        let _g = plx_base::testlock::serial();
        // `remux: None` (Direct family) so this is not itself "a transcode" — isolates the case
        // from `timing_is_omitted_under_transcode_and_dim_while_subtitles_are_off`'s own coverage
        // of an ordinary (non-enhancement) transcode omitting Timing outright.
        let (menu, ps) = subtitles_tab(EnhTestFixture {
            remux: None,
            subtitle_effect: plx_media::route::SubtitleEffect::Embedded,
            ..Default::default()
        });
        assert!(!menu.server_burn_built());
        let timing_i = menu.menu.form().index_of(&TrackRow::Timing).expect("Timing row present");
        assert!(!flat_rows(&menu)[timing_i].disabled);
        assert!(!menu.menu.form().table.sections.iter().flat_map(|s| s.rows.iter()).any(|r| r.is_note()));
        teardown(&ps);
    }

    /// **The owner's report**: a remux (the server converts the audio) cannot carry a subtitle, so
    /// picking one makes the server burn it — and Style and Timing used to VANISH. They stay, dim
    /// and inert, with the reason under them; a quality-limited re-encode says its own reason.
    #[test]
    fn subtitles_tab_keeps_style_and_timing_dim_with_the_reason_when_the_server_burns() {
        let _g = plx_base::testlock::serial();
        for (route, reason) in [
            (
                EnhTestFixture { remux: Some(true), subtitle_effect: plx_media::route::SubtitleEffect::Embedded, ..Default::default() },
                plx_os::i18n::msg::widgets_tracks_sub_burn_audio(),
            ),
            (
                EnhTestFixture {
                    remux: Some(false),
                    base_present: false,
                    subtitle_effect: plx_media::route::SubtitleEffect::Embedded,
                    ..Default::default()
                },
                plx_os::i18n::msg::widgets_tracks_sub_burn_quality(),
            ),
        ] {
            let (mut menu, ps) = subtitles_tab(route);
            let timing_i = menu.menu.form().index_of(&TrackRow::Timing).expect("Timing stays in the menu");
            let style_i = menu.menu.form().index_of(&TrackRow::Style).expect("Style stays in the menu");
            let rows = flat_rows(&menu);
            assert!(rows[timing_i].disabled && rows[style_i].disabled, "both disabled");
            assert_eq!(menu.menu.form().id_at(style_i + 1), None, "the reason is an inert slot");
            assert_eq!(rows[style_i + 1].label, reason);
            let store = super::tests::store_with(vec![super::tests::stream(999, 0, "English", "eng", "")]);
            menu.focus_row(timing_i as c_int);
            assert_eq!(menu.on_ok(store.view()), TrackOk::Inert);
            menu.focus_row(style_i as c_int);
            assert_eq!(menu.on_ok(store.view()), TrackOk::Inert);
            assert!(menu.page_path().is_empty());
            teardown(&ps);
        }
    }

    /// A sidecar on a remux is drawn by the app over the copied video, so Timing and Style are
    /// live and no reason line is drawn; the embedded twin (burned) keeps its dim rows above.
    #[test]
    fn timing_and_style_rows_are_live_over_a_remux_with_a_sidecar() {
        let _g = plx_base::testlock::serial();
        let (menu, ps) = subtitles_tab(EnhTestFixture {
            remux: Some(true),
            subtitle_effect: plx_media::route::SubtitleEffect::Sidecar,
            ..Default::default()
        });
        assert_eq!(
            plx_media::route::subtitle_presenter(&ps),
            plx_media::route::SubtitlePresenter::ClientOverRemux
        );
        assert!(!menu.server_burn_built(), "nothing is burned");
        let timing_i = menu.menu.form().index_of(&TrackRow::Timing).expect("Timing row present");
        let style_i = menu.menu.form().index_of(&TrackRow::Style).expect("Style row present");
        let rows = flat_rows(&menu);
        assert!(!rows[timing_i].disabled && !rows[style_i].disabled, "both live");
        assert!(!menu.menu.form().table.sections.iter().flat_map(|s| s.rows.iter()).any(|r| r.is_note()), "no reason line");
        teardown(&ps);
    }

    /// An EMBEDDED track the side reader draws over a remux is drawn by the app too: Timing and
    /// Style are live, no reason line; the same fixture without the reader burns and dims.
    #[test]
    fn timing_and_style_rows_are_live_over_a_remux_with_an_embedded_track() {
        let _g = plx_base::testlock::serial();
        let (menu, ps) = subtitles_tab(EnhTestFixture {
            remux: Some(true),
            subtitle_effect: plx_media::route::SubtitleEffect::Embedded,
            side_reader: true,
            ..Default::default()
        });
        assert_eq!(
            plx_media::route::subtitle_presenter(&ps),
            plx_media::route::SubtitlePresenter::ClientOverRemux
        );
        assert!(!menu.server_burn_built(), "nothing is burned");
        let timing_i = menu.menu.form().index_of(&TrackRow::Timing).expect("Timing row present");
        let style_i = menu.menu.form().index_of(&TrackRow::Style).expect("Style row present");
        let rows = flat_rows(&menu);
        assert!(!rows[timing_i].disabled && !rows[style_i].disabled, "both live");
        assert!(!rows.iter().any(|r| r.is_note()), "no reason line");
        teardown(&ps);
    }

    /// A client-drawn subtitle (direct play) keeps both rows live with no reason.
    #[test]
    fn subtitles_tab_client_drawn_subtitle_has_live_style_and_timing_and_no_reason() {
        let _g = plx_base::testlock::serial();
        let (menu, ps) = subtitles_tab(EnhTestFixture {
            remux: None,
            subtitle_effect: plx_media::route::SubtitleEffect::Embedded,
            ..Default::default()
        });
        let timing_i = menu.menu.form().index_of(&TrackRow::Timing).expect("Timing");
        let style_i = menu.menu.form().index_of(&TrackRow::Style).expect("Style");
        let rows = flat_rows(&menu);
        assert!(!rows[timing_i].disabled && !rows[style_i].disabled);
        assert!(!rows.iter().any(|r| r.is_note()));
        teardown(&ps);
    }

    /// OK on the dimmed Timing/Style rows is a no-op (`TrackOk::Inert`), the same "focusable but
    /// inert" contract `TrackRow::Timing` already had while subtitles are Off — it must not open
    /// the Timing capsule or push Style while the server owns the picture.
    #[test]
    fn subtitles_ok_on_locked_timing_and_color_is_inert() {
        let _g = plx_base::testlock::serial();
        let (mut menu, ps) = subtitles_tab(EnhTestFixture {
            subtitle_effect: plx_media::route::SubtitleEffect::Embedded,
            applied: plx_plex::plex::AudioEnhancements { boost_dialog: true, normalize_loudness: false },
            applied_burn: true,
            ..Default::default()
        });
        let store = super::tests::store_with(vec![super::tests::stream(999, 0, "English", "eng", "")]);

        let timing_i = menu.menu.form().index_of(&TrackRow::Timing).unwrap();
        menu.focus_row(timing_i as c_int);
        assert_eq!(menu.on_ok(store.view()), TrackOk::Inert);

        let style_i = menu.menu.form().index_of(&TrackRow::Style).unwrap();
        menu.focus_row(style_i as c_int);
        assert_eq!(menu.on_ok(store.view()), TrackOk::Inert);
        assert!(menu.page_path().is_empty(), "a locked Style row opens no page");

        teardown(&ps);
    }

    /// Turning the subtitle Off while a Burn is live is still a live pick, not inert — the panel
    /// must keep re-routing normally; only Timing/Style are locked.
    #[test]
    fn subtitles_off_stays_live_under_a_burn() {
        let _g = plx_base::testlock::serial();
        let (mut menu, ps) = subtitles_tab(EnhTestFixture {
            subtitle_effect: plx_media::route::SubtitleEffect::Embedded,
            applied: plx_plex::plex::AudioEnhancements { boost_dialog: true, normalize_loudness: false },
            applied_burn: true,
            ..Default::default()
        });
        let store = super::tests::store_with(vec![super::tests::stream(999, 0, "English", "eng", "")]);
        let off_i = menu.menu.form().index_of(&TrackRow::SubOff).unwrap();
        menu.focus_row(off_i as c_int);
        match menu.on_ok(store.view()) {
            TrackOk::Commit { commit: TrackCommit::Subtitle { render_ordinal, stream_id, .. }, keep_open } => {
                assert_eq!(render_ordinal, -1);
                assert_eq!(stream_id, 0);
                assert!(!keep_open);
            }
            other => panic!("expected a live Subtitle commit, got {other:?}"),
        }
        teardown(&ps);
    }

    /// **PR #309 field report**: a TV screenshot taken ~14s after a subtitle pick showed the
    /// Subtitles menu still open — "Full" (the embedded track) focused, but the checkmark still on
    /// "Off" and Color not dimmed. The pick's own optimistic write (`Self::on_ok`) lands
    /// `active_sub` at once, but the Burn it triggers is a real `/decision` network round trip
    /// (`route::decision::request_retranscode` on a flight worker) that only lands `live_is_own_burn` seconds later — the
    /// gap between the pick and the screenshot. A panel built before that round trip landed, and
    /// left open across it the way the diagnostic `screens::player::overlay::pick_track_row`
    /// trigger deliberately does ("the trigger exists to leave the chosen track's panel on screen
    /// for a capture"), never rebuilt its checked row or its lock — until `Self::update`'s new
    /// per-tick poll (mirroring the Audio tab's own live poll just above it) started catching it.
    #[test]
    fn subtitles_tab_poll_catches_a_burn_that_lands_after_the_panel_opened() {
        let _g = plx_base::testlock::serial();
        // Opened before the pick: subtitle Off, no burn yet — the same cold-start shape
        // `subtitle_first_pick_while_plain_enhanced_remux_burns_it` (route/decision_audio_
        // enhancement_tests.rs) drives before its own live pick.
        let (mut menu, _ps_before) = subtitles_tab(EnhTestFixture {
            subtitle_effect: plx_media::route::SubtitleEffect::None,
            applied: plx_plex::plex::AudioEnhancements { boost_dialog: false, normalize_loudness: true },
            applied_burn: false,
            ..Default::default()
        });
        assert_eq!(menu.active_sub, -1, "off is checked before the pick");
        assert!(!menu.server_burn_built(), "not a burn yet");

        // Seconds later: the SAME session's route has actually landed the Burn (a fresh
        // `PlaybackSession` standing in for the live one having moved on while this menu instance
        // sat untouched — `ps` is process-external state the menu never owns a copy of).
        let (ps_after, _sid) = enhancement_test_session(EnhTestFixture {
            subtitle_effect: plx_media::route::SubtitleEffect::Embedded,
            applied: plx_plex::plex::AudioEnhancements { boost_dialog: false, normalize_loudness: true },
            applied_burn: true,
            ..Default::default()
        });
        let store = super::tests::store_with(vec![super::tests::stream(999, 0, "English", "eng", "")]);
        menu.update(0.016, &plx_ui::fixture::FixtureMeasure, &ps_after, store.view());

        assert_eq!(menu.active_sub, 0, "the embedded track must read checked once the route shows it");
        assert!(menu.server_burn_built(), "Color/Timing must lock once the live route is really a Burn");
        let style_i = menu.menu.form().index_of(&TrackRow::Style).expect("Style row present");
        assert!(flat_rows(&menu)[style_i].disabled, "Style must actually redraw disabled, not just flag it internally");
        let off_i = menu.menu.form().index_of(&TrackRow::SubOff).expect("Off row present");
        assert!(!flat_rows(&menu)[off_i].checked, "Off must no longer read checked");
        let sub_i = menu.menu.form().index_of(&TrackRow::Sub(0)).expect("Sub(0) row present");
        assert!(flat_rows(&menu)[sub_i].checked, "the embedded track must read checked, not Off");

        teardown(&ps_after);
    }

    /// The locked note fits the Subtitles panel in every shipped language, same discipline as
    /// `enh_rows_fit_menu_cap_es_be` over the Audio panel.
    #[test]
    fn subtitles_locked_note_fits_menu_cap_es_be() {
        use plx_os::i18n::{language_on_this_thread_for_test};
        let mut out = Vec::new();
        for language in plx_os::i18n::SHIPPED {
            let _g = plx_base::testlock::serial();
            let _guard = language_on_this_thread_for_test(language);
            // the audio-conversion reason (a remux) and the quality reason, as well as the own burn
            let (menu, ps) = subtitles_tab(EnhTestFixture {
                subtitle_effect: plx_media::route::SubtitleEffect::Embedded,
                applied: plx_plex::plex::AudioEnhancements { boost_dialog: true, normalize_loudness: false },
                applied_burn: true,
                ..Default::default()
            });
            let (menu_q, ps_q) = subtitles_tab(EnhTestFixture {
                remux: Some(false),
                base_present: false,
                subtitle_effect: plx_media::route::SubtitleEffect::Embedded,
                ..Default::default()
            });
            out.extend(menu_q.menu.form().table.menu_cap_failure(&plx_base::fontcov::advances::ShippedMeasure, language.tag()));
            out.extend(menu_q.menu.form().table.app_fit_failures(plx_ui::table::MENU_MAX_W, language.tag()));
            out.extend(menu_q.menu.form().table.app_fit_failures_hugged(language.tag()));
            teardown(&ps_q);
            out.extend(menu.menu.form().table.menu_cap_failure(&plx_base::fontcov::advances::ShippedMeasure, language.tag()));
            out.extend(menu.menu.form().table.app_fit_failures(plx_ui::table::MENU_MAX_W, language.tag()));
            out.extend(menu.menu.form().table.app_fit_failures_hugged(language.tag()));
            teardown(&ps);
        }
        plx_ui::table::assert_no_fit_failures(&out);
    }

    /// The note rows a Subtitles tab draws, in order.
    fn notes(menu: &TrackMenuState) -> Vec<String> {
        flat_rows(menu).into_iter().filter(|r| r.is_note()).map(|r| r.label.clone()).collect()
    }

    /// **Track memory (C4): a remembered subtitle the route cannot show says so.** On a copy remux
    /// the app cannot draw, the show's remembered subtitle is not on screen and Off reads checked;
    /// without a reason the viewer would take the choice for forgotten. The reason is one inert
    /// note under the first group (Off and the tracks), shown only while the landing set it.
    #[test]
    fn a_remembered_subtitle_the_route_cannot_show_is_explained_under_the_first_group() {
        let _g = plx_base::testlock::serial();
        let (without, ps_without) = subtitles_tab(EnhTestFixture { remux: Some(true), ..Default::default() });
        assert!(notes(&without).is_empty(), "no landing note, no row: {:?}", notes(&without));
        teardown(&ps_without);

        let (menu, ps) =
            subtitles_tab(EnhTestFixture { remux: Some(true), memory_note: true, ..Default::default() });
        assert_eq!(notes(&menu), vec![plx_os::i18n::msg::widgets_tracks_sub_remembered_note()]);
        let rows = flat_rows(&menu);
        let note_i = rows.iter().position(|r| r.is_note()).expect("the note row");
        assert_eq!(menu.menu.form().id_at(note_i), None, "a note is an inert slot with no id");
        let off_i = menu.menu.form().index_of(&TrackRow::SubOff).expect("Off row present");
        let sub_i = menu.menu.form().index_of(&TrackRow::Sub(0)).expect("Sub(0) row present");
        assert!(off_i < sub_i && sub_i < note_i, "the note closes the first group, after Off and the track");
        assert_eq!(menu.menu.form().index_of(&TrackRow::Timing), None, "an Off remux omits Timing, so the note is last");
        assert_eq!(note_i, rows.len() - 1);
        assert!(rows[off_i].checked, "Off is what is on screen, which is what the note explains");
        teardown(&ps);
    }

    /// The note follows the landing: a panel opened without it gains it when the poll sees the
    /// flag ([`SubSig`] carries it), and loses it when the flag clears.
    #[test]
    fn the_poll_adds_and_drops_the_remembered_note_with_the_landing() {
        let _g = plx_base::testlock::serial();
        let (mut menu, _ps_before) = subtitles_tab(EnhTestFixture { remux: Some(true), ..Default::default() });
        assert!(notes(&menu).is_empty());
        let store = super::tests::store_with(vec![super::tests::stream(999, 0, "English", "eng", "")]);

        let (with, _sid) =
            enhancement_test_session(EnhTestFixture { remux: Some(true), memory_note: true, ..Default::default() });
        menu.update(0.016, &plx_ui::fixture::FixtureMeasure, &with, store.view());
        assert_eq!(notes(&menu), vec![plx_os::i18n::msg::widgets_tracks_sub_remembered_note()]);

        let (without, _sid) = enhancement_test_session(EnhTestFixture { remux: Some(true), ..Default::default() });
        menu.update(0.016, &plx_ui::fixture::FixtureMeasure, &without, store.view());
        assert!(notes(&menu).is_empty(), "{:?}", notes(&menu));
        teardown(&without);
    }

    /// What OK on `row` of the Subtitles tab commits: the picked stream and the descriptor to
    /// remember.
    fn sub_commit_of(
        menu: &mut TrackMenuState,
        store: &plx_data::stores::metadata::MetadataStore,
        row: TrackRow,
    ) -> (i64, Option<plx_plex::plex::session::prefs::SubtitleMemo>) {
        let at = menu.menu.form().index_of(&row).expect("the row is on the page");
        menu.focus_row(at as c_int);
        match menu.on_ok(store.view()) {
            TrackOk::Commit { commit: TrackCommit::Subtitle { stream_id, memo, .. }, .. } => (stream_id, memo),
            other => panic!("{row:?} did not commit a subtitle: {other:?}"),
        }
    }

    /// **Closing the menu with OK is not a choice (track memory, an automatic pick is not written).**
    /// The panel opens on the checked row, so on a show whose ladder landed on Off (the note case:
    /// the route can show none of the remembered subtitle) one OK on Off would write an absolute Off
    /// over the very track the note is about. An OK on what is already shown commits, so the route
    /// republishes, and carries no memo; the control is a change, which does.
    #[test]
    fn an_ok_on_what_the_route_already_shows_remembers_nothing() {
        use plx_plex::plex::session::prefs::SubtitleMemo;
        let _g = plx_base::testlock::serial();
        let store = super::tests::store_with(vec![super::tests::stream(999, 0, "English", "eng", "")]);

        // the note state: Off is on screen because the route could show nothing
        let (mut menu, ps) =
            subtitles_tab(EnhTestFixture { remux: Some(true), memory_note: true, ..Default::default() });
        assert_eq!(sub_commit_of(&mut menu, &store, TrackRow::SubOff), (0, None), "OK on the checked Off under the note");
        assert!(
            sub_commit_of(&mut menu, &store, TrackRow::Sub(0)).1.is_some(),
            "control: a different row is a change and carries its descriptor"
        );
        assert_eq!(
            sub_commit_of(&mut menu, &store, TrackRow::SubOff),
            (0, Some(SubtitleMemo::Off)),
            "control: Off after a track is a change, remembered as Off"
        );
        teardown(&ps);

        // a track the ladder chose: OK on it is not a choice either
        let (mut menu, ps) = subtitles_tab(EnhTestFixture {
            remux: Some(true),
            subtitle_effect: plx_media::route::SubtitleEffect::Embedded,
            ..Default::default()
        });
        assert_eq!(sub_commit_of(&mut menu, &store, TrackRow::Sub(0)), (999, None), "OK on the checked track");
        teardown(&ps);
    }

    /// **The note goes when a pick the app draws in place replaces what it explained.** On the copy
    /// remux the viewer's sidecar is drawn over the stream, so no landing ever runs to clear the
    /// flag; the note would go on saying the chosen subtitle cannot be shown under a visible
    /// subtitle. The next poll drops it. The control is the press that changes nothing: Off under
    /// the note, which the route already shows and which writes nothing, leaves the note true.
    #[test]
    fn an_in_place_pick_drops_the_remembered_note_on_the_next_poll() {
        let _g = plx_base::testlock::serial();
        let (mut menu, mut ps) =
            subtitles_tab(EnhTestFixture { remux: Some(true), memory_note: true, ..Default::default() });
        let store = super::tests::store_with(vec![super::tests::stream(999, 0, "English", "eng", "")]);
        let note = vec![plx_os::i18n::msg::widgets_tracks_sub_remembered_note()];
        assert_eq!(notes(&menu), note, "setup: the note is up");

        plx_media::route::commit_subtitle_pick(&mut ps, -1, 0, false, None);
        menu.update(0.016, &plx_ui::fixture::FixtureMeasure, &ps, store.view());
        assert_eq!(notes(&menu), note, "control: Off under the note changes nothing on screen, so the note is still true");

        plx_media::route::commit_subtitle_pick(&mut ps, -1, 78, true, None);
        assert!(!plx_media::route::cur_memory_note(&ps), "a sidecar is on screen now");
        menu.update(0.016, &plx_ui::fixture::FixtureMeasure, &ps, store.view());
        assert!(notes(&menu).is_empty(), "{:?}", notes(&menu));
        teardown(&ps);
    }

    /// **The remembered-subtitle note fits the Subtitles panel in every shipped language**
    /// (`i18n::SHIPPED`, so a language added later is graded without touching this test), at the
    /// shared menu cap and at the hugged width, with the real font measure.
    #[test]
    fn the_remembered_note_fits_the_subtitles_panel_in_every_shipped_language() {
        use plx_os::i18n::{language_on_this_thread_for_test, SHIPPED};
        let mut out = Vec::new();
        for language in SHIPPED {
            let _g = plx_base::testlock::serial();
            let _guard = language_on_this_thread_for_test(language);
            let (menu, ps) =
                subtitles_tab(EnhTestFixture { remux: Some(true), memory_note: true, ..Default::default() });
            assert_eq!(notes(&menu), vec![plx_os::i18n::msg::widgets_tracks_sub_remembered_note()], "{language:?}");
            out.extend(menu.menu.form().table.menu_cap_failure(&plx_base::fontcov::advances::ShippedMeasure, language.tag()));
            out.extend(menu.menu.form().table.app_fit_failures(plx_ui::table::MENU_MAX_W, language.tag()));
            out.extend(menu.menu.form().table.app_fit_failures_hugged(language.tag()));
            teardown(&ps);
        }
        plx_ui::table::assert_no_fit_failures(&out);
    }

    /// The note says what is true in plain words in every shipped language: no engineering term a
    /// viewer should not have to learn. Existing keys keep the full ban list (including "transcode");
    /// the new video-transcoding keys explicitly use Plex Settings' "video transcoding" terminology
    /// while still banning `remux|burn|re-encode|reencode|sidecar`.
    #[test]
    fn the_remembered_note_never_uses_jargon() {
        use plx_os::i18n::{language_on_this_thread_for_test, SHIPPED};
        for language in SHIPPED {
            let _guard = language_on_this_thread_for_test(language);
            for note in [
                plx_os::i18n::msg::widgets_tracks_sub_remembered_note(),
                plx_os::i18n::msg::widgets_tracks_sub_selected_note(),
                plx_os::i18n::msg::widgets_player_refused_stream_limit(),
                plx_os::i18n::msg::widgets_player_refused_subtitles(),
                plx_os::i18n::msg::widgets_player_refused_audio(),
                plx_os::i18n::msg::widgets_player_refused_quality(),
                plx_os::i18n::msg::widgets_player_refused_change(),
            ] {
                let lower = note.to_lowercase();
                for word in ["remux", "transcode", "burn", "re-encode", "reencode", "sidecar"] {
                    assert!(!lower.contains(word), "{language:?}: {note:?} uses the banned engineering term {word:?}");
                }
            }
            for note in [
                plx_os::i18n::msg::widgets_player_refused_video_transcoding_off(),
                plx_os::i18n::msg::widgets_player_refused_video_transcoding_limit(),
                plx_os::i18n::msg::widgets_menu_quality_transcoding_off_note(),
                plx_os::i18n::msg::widgets_tracks_sub_selected_transcoding_off_note(),
                plx_os::i18n::msg::widgets_tracks_sub_remembered_transcoding_off_note(),
                plx_os::i18n::msg::widgets_reason_stream_limit(),
                plx_os::i18n::msg::widgets_reason_video_transcoding_limit(),
                plx_os::i18n::msg::widgets_reason_video_transcoding_off(),
                plx_os::i18n::msg::widgets_reason_video_transcoding_off_help(),
            ] {
                let lower = note.to_lowercase();
                for word in ["remux", "burn", "re-encode", "reencode", "sidecar"] {
                    assert!(!lower.contains(word), "{language:?}: {note:?} uses the banned engineering term {word:?}");
                }
            }
        }
    }

    /// **Pre-selected Detail subtitle withheld on a copy remux**: distinct from the show-memory
    /// note (`widgets_tracks_sub_remembered_note`), shown under the first group, and fits in every
    /// shipped language with the TV's font advances — both ordinarily and when video transcoding
    /// is disabled on the Plex server (preserving `"for this show"` attribution on `Remembered`).
    #[test]
    fn the_preselected_note_is_explained_and_fits_in_every_shipped_language() {
        use plx_os::i18n::{language_on_this_thread_for_test, SHIPPED};
        let mut out = Vec::new();
        for language in SHIPPED {
            let _g = plx_base::testlock::serial();
            let _guard = language_on_this_thread_for_test(language);
            let cases = [
                (
                    EnhTestFixture { remux: Some(true), preselected_sub_note: true, ..Default::default() },
                    plx_os::i18n::msg::widgets_tracks_sub_selected_note(),
                ),
                (
                    EnhTestFixture {
                        remux: Some(true),
                        preselected_sub_note: true,
                        video_remux_only: true,
                        ..Default::default()
                    },
                    plx_os::i18n::msg::widgets_tracks_sub_selected_transcoding_off_note(),
                ),
                (
                    EnhTestFixture {
                        remux: Some(true),
                        memory_note: true,
                        video_remux_only: true,
                        ..Default::default()
                    },
                    plx_os::i18n::msg::widgets_tracks_sub_remembered_transcoding_off_note(),
                ),
            ];
            for (fixture, want) in cases {
                let (menu, ps) = subtitles_tab(fixture);
                assert_eq!(notes(&menu), vec![want], "{language:?}");
                out.extend(menu.menu.form().table.menu_cap_failure(&plx_base::fontcov::advances::ShippedMeasure, language.tag()));
                out.extend(menu.menu.form().table.app_fit_failures(plx_ui::table::MENU_MAX_W, language.tag()));
                out.extend(menu.menu.form().table.app_fit_failures_hugged(language.tag()));
                teardown(&ps);
            }
        }
        plx_ui::table::assert_no_fit_failures(&out);
    }

    /// **The Spanish locked-style note WRAPS instead of running off the panel**: the fit gate now
    /// judges the note row, and its row is as tall as its wrapped lines.
    #[test]
    fn spanish_locked_note_wraps_within_the_subtitles_panel() {
        use plx_machine::machine::Measure;
        use plx_base::fontcov::advances::ShippedMeasure;
        use plx_ui::fit::HEADROOM;
        use plx_os::i18n::{language_on_this_thread_for_test, Preference};
        let _g = plx_base::testlock::serial();
        let _guard = language_on_this_thread_for_test(Preference::Es);
        let (menu, ps) = subtitles_tab(EnhTestFixture {
            subtitle_effect: plx_media::route::SubtitleEffect::Embedded,
            applied: plx_plex::plex::AudioEnhancements { boost_dialog: true, normalize_loudness: false },
            applied_burn: true,
            ..Default::default()
        });
        let note = plx_os::i18n::msg::widgets_tracks_sub_burn_audio();
        let line = ShippedMeasure.width_str(&note, plx_ui::theme::size::CAPTION, false);
        let before = menu.menu.form().table.measured_height();
        let pw = menu.menu.form().table.menu_panel_width(&ShippedMeasure);
        let issues = menu.menu.form().table.fit_report(pw, &ShippedMeasure, HEADROOM);
        assert!(issues.iter().all(|i| i.origin != plx_ui::table::Origin::App), "{issues:?}");
        assert!(line > pw, "the premise: one line of it is wider than the panel");
        assert!(menu.menu.form().table.measured_height() > before, "the panel grows by the wrapped note's extra lines");
        teardown(&ps);
    }
}

/// **Forced only (FO)**: the row after Off, the one checkmark, what OK
/// on it commits and remembers, and the read-out that tells the audio's language from the
/// account setting's.
#[cfg(test)]
mod forced_only_tests {
    use super::tests::stream;
    use super::*;
    use plx_media::route::{
        enhancement_test_session, reset_player_control_for_test, set_forced_only_lang_for_test, set_sub_mode_for_test,
        EnhTestFixture, SubMode, SubtitleEffect,
    };
    use plx_plex::plex::session::prefs::SubtitleMemo;

    fn audio(id: i64, lang: &str, code: &str) -> metadata::Stream {
        metadata::Stream {
            id,
            index: 0,
            lang: lang.into(),
            lang_code: code.into(),
            codec: "eac3".into(),
            channels: 6,
            default: true,
            ..Default::default()
        }
    }

    fn forced(id: i64, index: i64, lang: &str, code: &str) -> metadata::Stream {
        metadata::Stream { forced: true, ..stream(id, index, lang, code, "") }
    }

    fn store_of(audio: Vec<metadata::Stream>, subs: Vec<metadata::Stream>) -> plx_data::stores::metadata::MetadataStore {
        let mut store = plx_data::stores::metadata::MetadataStore::default();
        let mut item = metadata::PlayingItem::with_subs(subs);
        item.audio = audio;
        assert!(store.run(plx_data::stores::metadata::MetadataCmd::InstallPlaying(Some(item))));
        store
    }

    /// The Subtitles tab on a direct play in `mode`. `drawn` is `Embedded` when the route shows a
    /// track (`enhancement_test_session` names it stream 999) or `None` when it shows nothing.
    /// Caller holds `testlock::serial()` and tears the session down.
    fn open(
        mode: SubMode,
        drawn: SubtitleEffect,
        audio: Vec<metadata::Stream>,
        subs: Vec<metadata::Stream>,
    ) -> (TrackMenuState, plx_media::route::PlaybackSession, plx_data::stores::metadata::MetadataStore) {
        open_with_fallback(mode, drawn, audio, subs, "")
    }

    /// [`open`] on a session whose Forced only falls back to `fallback` for audio that names no
    /// language (what a landing under a Forced only memo recorded).
    fn open_with_fallback(
        mode: SubMode,
        drawn: SubtitleEffect,
        audio: Vec<metadata::Stream>,
        subs: Vec<metadata::Stream>,
        fallback: &str,
    ) -> (TrackMenuState, plx_media::route::PlaybackSession, plx_data::stores::metadata::MetadataStore) {
        let (mut ps, _sid) = enhancement_test_session(EnhTestFixture {
            remux: None,
            subtitle_effect: drawn,
            ..Default::default()
        });
        set_sub_mode_for_test(&mut ps, mode);
        if !fallback.is_empty() {
            set_forced_only_lang_for_test(&mut ps, fallback);
        }
        let store = store_of(audio, subs);
        let menu = TrackMenuState::new(&ps, store.view(), 1, vec!["eng".into()]);
        (menu, ps, store)
    }

    fn teardown(ps: &plx_media::route::PlaybackSession) {
        reset_player_control_for_test(ps);
        plx_plex::plex::reset_servers_for_test();
    }

    fn rows(menu: &TrackMenuState) -> Vec<&Row> {
        menu.menu.form().table.sections.iter().flat_map(|s| &s.rows).collect()
    }

    fn row_of(menu: &TrackMenuState, id: TrackRow) -> &Row {
        rows(menu)[menu.menu.form().index_of(&id).unwrap_or_else(|| panic!("{id:?} is not on this page"))]
    }

    /// The rows carrying a checkmark, by identity.
    fn checked(menu: &TrackMenuState) -> Vec<TrackRow> {
        let flags: Vec<bool> = rows(menu).iter().map(|r| r.checked).collect();
        let ids = menu.ids();
        // notes carry no id, so line the ids up with the focusable rows only
        let focusable: Vec<bool> = (0..flags.len()).filter(|&i| menu.menu.form().id_at(i).is_some()).map(|i| flags[i]).collect();
        ids.into_iter().zip(focusable).filter(|(_, c)| *c).map(|(id, _)| id).collect()
    }

    fn ok_on(menu: &mut TrackMenuState, store: &plx_data::stores::metadata::MetadataStore, id: TrackRow) -> TrackOk {
        let i = menu.menu.form().index_of(&id).unwrap_or_else(|| panic!("{id:?} is not on this page"));
        menu.focus_row(i as c_int);
        menu.on_ok(store.view())
    }

    fn english_with_a_forced_track() -> Vec<metadata::Stream> {
        vec![stream(1, 0, "English", "eng", ""), forced(999, 1, "English", "eng")]
    }

    /// **One checkmark.** While Forced only is the mode the check sits on its row and nowhere
    /// else: not on Off, and not on the forced track it drew (whose own row stays unchecked). The
    /// row reads out the drawn track's language. Outside the mode the drawn track is the checked
    /// one and the Forced only row is plain.
    #[test]
    fn the_check_is_on_forced_only_and_not_on_the_track_it_drew() {
        let _g = plx_base::testlock::serial();
        let (menu, ps, _store) = open(
            SubMode::ForcedOnly,
            SubtitleEffect::Embedded,
            vec![audio(10, "English", "eng")],
            english_with_a_forced_track(),
        );
        assert_eq!(menu.ids()[..2], [TrackRow::SubOff, TrackRow::SubForcedOnly], "directly after Off");
        assert_eq!(checked(&menu), [TrackRow::SubForcedOnly], "exactly one checkmark, on Forced only");
        assert_eq!(row_of(&menu, TrackRow::SubForcedOnly).value.as_deref(), Some("English"), "it reads out the language");
        assert_eq!(menu.selected_id(), Some(TrackRow::SubForcedOnly), "the cursor lands on the checked row");
        assert!(menu.forced_only() && menu.active_sub() == 1, "the mode, and the track it drew");
        teardown(&ps);

        let (menu, ps, _store) = open(
            SubMode::Track,
            SubtitleEffect::Embedded,
            vec![audio(10, "English", "eng")],
            english_with_a_forced_track(),
        );
        assert_eq!(checked(&menu), [TrackRow::Sub(1)], "control: a picked track carries the check");
        assert_eq!(row_of(&menu, TrackRow::SubForcedOnly).value, None, "and the plain row reads out nothing");
        teardown(&ps);
    }

    /// The one checkmark holds behind Other languages too: a forced track whose language is not
    /// "yours" is reached through that row and its page, and neither shows a check while Forced
    /// only is the mode.
    #[test]
    fn the_check_is_not_on_other_languages_or_its_pages_under_forced_only() {
        let _g = plx_base::testlock::serial();
        let subs = vec![stream(1, 0, "English", "eng", ""), forced(999, 1, "German", "deu")];
        let (mut menu, ps, _store) =
            open(SubMode::ForcedOnly, SubtitleEffect::Embedded, vec![audio(10, "German", "deu")], subs.clone());
        assert_eq!(checked(&menu), [TrackRow::SubForcedOnly]);
        assert!(!row_of(&menu, TrackRow::OpenOther).checked, "the drawn track sits behind Other languages, unchecked");
        assert_eq!(row_of(&menu, TrackRow::OpenOther).value.as_deref(), Some("1"), "it counts languages, it does not name one");
        menu.push(TrackPage::OtherLanguages);
        assert_eq!(checked(&menu), Vec::<TrackRow>::new(), "no checkmark on the page either");
        teardown(&ps);

        let (mut menu, ps, _store) = open(SubMode::Track, SubtitleEffect::Embedded, vec![audio(10, "German", "deu")], subs);
        assert_eq!(checked(&menu), [TrackRow::OpenOther], "control: a picked track behind it checks the row");
        menu.push(TrackPage::OtherLanguages);
        assert_eq!(checked(&menu), [TrackRow::Sub(1)]);
        teardown(&ps);
    }

    /// Timing follows whether a track is DRAWN, not which row holds the check: dim and inert while
    /// Forced only shows nothing, live once it draws a track. The read-out names the language it
    /// looked for when nothing matched.
    #[test]
    fn timing_is_dim_while_forced_only_draws_nothing_and_live_once_it_draws() {
        let _g = plx_base::testlock::serial();
        let (mut menu, ps, store) = open(
            SubMode::ForcedOnly,
            SubtitleEffect::None,
            vec![audio(10, "Japanese", "jpn")],
            english_with_a_forced_track(),
        );
        assert_eq!(checked(&menu), [TrackRow::SubForcedOnly]);
        assert_eq!(
            row_of(&menu, TrackRow::SubForcedOnly).value.as_deref(),
            Some("Japanese"),
            "nothing matched: the language it looked for, the audio's"
        );
        assert!(row_of(&menu, TrackRow::Timing).dim, "nothing is drawn");
        assert_eq!(ok_on(&mut menu, &store, TrackRow::Timing), TrackOk::Inert);
        teardown(&ps);

        let (mut menu, ps, store) = open(
            SubMode::ForcedOnly,
            SubtitleEffect::Embedded,
            vec![audio(10, "English", "eng")],
            english_with_a_forced_track(),
        );
        assert!(!row_of(&menu, TrackRow::Timing).dim, "a forced track is drawn");
        assert_eq!(ok_on(&mut menu, &store, TrackRow::Timing), TrackOk::OpenTiming);
        teardown(&ps);
    }

    fn forced_commit(ok: TrackOk) -> (c_int, i64, String, bool) {
        match ok {
            TrackOk::Commit {
                commit: TrackCommit::SubtitleForcedOnly { render_ordinal, stream_id, lang, changed },
                keep_open: false,
            } => (render_ordinal, stream_id, lang, changed),
            other => panic!("not a Forced only commit: {other:?}"),
        }
    }

    /// **OK on Forced only commits the forced track for the AUDIO that plays**, or nothing, and
    /// says which language to remember: the drawn track's, else the audio's. A second OK on the row
    /// that is already the mode closes the menu and changes nothing.
    #[test]
    fn ok_on_forced_only_commits_the_forced_track_in_the_playing_audios_language() {
        let _g = plx_base::testlock::serial();
        let subs = vec![stream(1, 0, "English", "eng", ""), forced(2, 1, "English", "eng"), forced(3, 2, "Spanish", "spa")];
        let (mut menu, ps, store) = open(SubMode::Track, SubtitleEffect::None, vec![audio(10, "English", "eng")], subs.clone());
        assert_eq!(
            forced_commit(ok_on(&mut menu, &store, TrackRow::SubForcedOnly)),
            (1, 2, "eng".to_string(), true),
            "English audio: the English forced track, by its demuxer ordinal"
        );
        assert!(menu.forced_only() && menu.active_sub() == 1);
        assert_eq!(
            forced_commit(ok_on(&mut menu, &store, TrackRow::SubForcedOnly)),
            (1, 2, "eng".to_string(), false),
            "OK on the row that is the mode again changes nothing"
        );
        teardown(&ps);

        let (mut menu, ps, store) = open(SubMode::Track, SubtitleEffect::None, vec![audio(10, "Spanish", "spa")], subs);
        assert_eq!(
            forced_commit(ok_on(&mut menu, &store, TrackRow::SubForcedOnly)),
            (2, 3, "spa".to_string(), true),
            "Spanish audio: the Spanish one"
        );
        teardown(&ps);
    }

    /// A forced track that is an external file is committed by its id, on the choice and again on the
    /// OK that dismisses the menu (which recommits what is on screen).
    #[test]
    fn ok_on_forced_only_commits_a_forced_sidecar() {
        let _g = plx_base::testlock::serial();
        let file = metadata::Stream { external: true, key: "/library/streams/2".into(), ..forced(2, 1, "English", "eng") };
        let subs = vec![stream(1, 0, "English", "eng", ""), file];
        let (mut menu, ps, store) = open(SubMode::Track, SubtitleEffect::None, vec![audio(10, "English", "eng")], subs);
        for changed in [true, false] {
            let ok = ok_on(&mut menu, &store, TrackRow::SubForcedOnly);
            assert_eq!(forced_commit(ok), (-1, 2, "eng".into(), changed));
        }
        teardown(&ps);
    }

    /// Forced only is offered and chosen where there is no forced track at all: it commits
    /// nothing-on-screen, is still the mode, and is remembered with the audio's language.
    #[test]
    fn forced_only_with_no_forced_track_commits_nothing_and_is_still_the_mode() {
        let _g = plx_base::testlock::serial();
        let (mut menu, ps, store) = open(
            SubMode::Off,
            SubtitleEffect::None,
            vec![audio(10, "English", "eng")],
            vec![stream(1, 0, "English", "eng", "")],
        );
        assert_eq!(forced_commit(ok_on(&mut menu, &store, TrackRow::SubForcedOnly)), (-1, 0, "eng".to_string(), true));
        assert!(menu.forced_only() && menu.active_sub() == -1);
        teardown(&ps);

        // untagged audio and no language to name: nothing to match, nothing to say
        let (mut menu, ps, store) =
            open(SubMode::Track, SubtitleEffect::None, vec![audio(10, "", "")], english_with_a_forced_track());
        assert_eq!(forced_commit(ok_on(&mut menu, &store, TrackRow::SubForcedOnly)), (-1, 0, String::new(), true));
        teardown(&ps);
    }

    /// **Untagged audio: the language the mode fell back to is what the row and the next episode
    /// choose by.** An episode whose audio names no language drew its forced track through the
    /// memo's language (`forced_only_lang`). OK on the CHECKED row, the natural way to dismiss the
    /// menu it opened on, must recommit that track unchanged, not turn the subtitle off; "und" is
    /// as untagged as nothing.
    #[test]
    fn ok_on_the_checked_forced_only_row_keeps_what_untagged_audio_drew() {
        let _g = plx_base::testlock::serial();
        for code in ["", "und"] {
            let (mut menu, ps, store) = open_with_fallback(
                SubMode::ForcedOnly,
                SubtitleEffect::Embedded,
                vec![audio(10, "", code)],
                english_with_a_forced_track(),
                "eng",
            );
            assert_eq!(menu.active_sub(), 1, "setup: the forced track is drawn ({code:?})");
            assert_eq!(
                forced_commit(ok_on(&mut menu, &store, TrackRow::SubForcedOnly)),
                (1, 999, "eng".to_string(), false),
                "{code:?}: the same track, the same stream, nothing changed"
            );
            assert!(menu.forced_only() && menu.active_sub() == 1, "{code:?}: and the mode is held");
            teardown(&ps);
        }

        // Nothing drawn (no forced track in this item): the press commits nothing-on-screen and
        // still names the fallback, never a blank language that would erase it.
        let (mut menu, ps, store) = open_with_fallback(
            SubMode::ForcedOnly,
            SubtitleEffect::None,
            vec![audio(10, "", "")],
            vec![stream(1, 0, "English", "eng", "")],
            "eng",
        );
        assert_eq!(forced_commit(ok_on(&mut menu, &store, TrackRow::SubForcedOnly)), (-1, 0, "eng".to_string(), false));
        teardown(&ps);
    }

    /// Entering Forced only on untagged audio matches in the same language the resolve did: Off,
    /// then Forced only, draws the memo-language forced track, and remembers that language. With no
    /// fallback to name (a first press on an episode nothing remembered), it still finds nothing.
    #[test]
    fn entering_forced_only_on_untagged_audio_draws_the_fallback_languages_track() {
        let _g = plx_base::testlock::serial();
        let (mut menu, ps, store) = open_with_fallback(
            SubMode::Off,
            SubtitleEffect::None,
            vec![audio(10, "", "")],
            english_with_a_forced_track(),
            "eng",
        );
        assert_eq!(
            forced_commit(ok_on(&mut menu, &store, TrackRow::SubForcedOnly)),
            (1, 999, "eng".to_string(), true),
            "the route's own rule: the fallback language stands in for audio that names none"
        );
        assert!(menu.forced_only() && menu.active_sub() == 1);
        teardown(&ps);

        let (mut menu, ps, store) = open(SubMode::Off, SubtitleEffect::None, vec![audio(10, "", "")], english_with_a_forced_track());
        assert_eq!(
            forced_commit(ok_on(&mut menu, &store, TrackRow::SubForcedOnly)),
            (-1, 0, String::new(), true),
            "control: no fallback, no language to match in"
        );
        teardown(&ps);

        // tagged audio wins over the fallback, as in the resolve
        let (mut menu, ps, store) = open_with_fallback(
            SubMode::Off,
            SubtitleEffect::None,
            vec![audio(10, "Spanish", "spa")],
            vec![stream(1, 0, "English", "eng", ""), forced(2, 1, "English", "eng"), forced(3, 2, "Spanish", "spa")],
            "eng",
        );
        assert_eq!(forced_commit(ok_on(&mut menu, &store, TrackRow::SubForcedOnly)), (2, 3, "spa".to_string(), true));
        teardown(&ps);
    }

    /// The read-out names the language the mode looked in. Untagged audio with nothing drawn used to
    /// read "Unknown" although the mode was looking in the fallback language; it names that one now,
    /// by a track of the item that carries it. Without a fallback it is still "Unknown".
    #[test]
    fn the_readout_names_the_fallback_language_for_untagged_audio() {
        let _g = plx_base::testlock::serial();
        let subs = vec![stream(1, 0, "English", "eng", ""), forced(2, 1, "Spanish", "spa")];
        let (menu, ps, _store) = open_with_fallback(
            SubMode::ForcedOnly,
            SubtitleEffect::None,
            vec![audio(10, "", "")],
            subs.clone(),
            "eng",
        );
        assert_eq!(row_of(&menu, TrackRow::SubForcedOnly).value.as_deref(), Some("English"));
        teardown(&ps);

        let (menu, ps, _store) =
            open(SubMode::ForcedOnly, SubtitleEffect::None, vec![audio(10, "", "")], subs);
        assert_eq!(
            row_of(&menu, TrackRow::SubForcedOnly).value.as_deref(),
            Some(plx_os::i18n::msg::widgets_tracks_unknown()),
            "control: no fallback, nothing to name"
        );
        teardown(&ps);
    }

    /// **Leaving Forced only is a change** even onto the very stream it drew, or onto Off while it
    /// drew nothing: the stream id is the same, the state is not, so the pick carries its memo.
    /// The control is the ordinary rule, an OK on the checked track remembering nothing.
    #[test]
    fn leaving_forced_only_is_remembered_even_onto_the_same_stream_or_onto_nothing() {
        let _g = plx_base::testlock::serial();
        let commit_memo = |ok: TrackOk| match ok {
            TrackOk::Commit { commit: TrackCommit::Subtitle { stream_id, memo, .. }, .. } => (stream_id, memo),
            other => panic!("not a subtitle commit: {other:?}"),
        };
        let (mut menu, ps, store) = open(
            SubMode::ForcedOnly,
            SubtitleEffect::Embedded,
            vec![audio(10, "English", "eng")],
            english_with_a_forced_track(),
        );
        let (stream_id, memo) = commit_memo(ok_on(&mut menu, &store, TrackRow::Sub(1)));
        assert_eq!(stream_id, 999);
        assert!(matches!(memo, Some(SubtitleMemo::Track(_))), "the forced track's own row is a track pick now: {memo:?}");
        assert!(!menu.forced_only(), "and the mode is left");
        let (_, memo) = commit_memo(ok_on(&mut menu, &store, TrackRow::Sub(1)));
        assert_eq!(memo, None, "control: OK on the checked track again remembers nothing");
        teardown(&ps);

        let (mut menu, ps, store) = open(
            SubMode::ForcedOnly,
            SubtitleEffect::None,
            vec![audio(10, "English", "eng")],
            english_with_a_forced_track(),
        );
        assert_eq!(commit_memo(ok_on(&mut menu, &store, TrackRow::SubOff)), (0, Some(SubtitleMemo::Off)), "Off after Forced only");
        assert!(!menu.forced_only());
        assert_eq!(commit_memo(ok_on(&mut menu, &store, TrackRow::SubOff)), (0, None), "control: Off again is not a change");
        teardown(&ps);
    }

    /// The panel follows the route's mode on the live poll: a Forced only pick the loop has
    /// performed (or a landing's) moves the check onto its row, and leaving it moves it back.
    #[test]
    fn the_live_poll_moves_the_check_with_the_routes_mode() {
        let _g = plx_base::testlock::serial();
        let (mut menu, mut ps, store) = open(
            SubMode::Track,
            SubtitleEffect::Embedded,
            vec![audio(10, "English", "eng")],
            english_with_a_forced_track(),
        );
        assert_eq!(checked(&menu), [TrackRow::Sub(1)]);
        set_sub_mode_for_test(&mut ps, SubMode::ForcedOnly);
        menu.poll_subtitle_state(&ps, store.view());
        assert_eq!(checked(&menu), [TrackRow::SubForcedOnly]);
        assert_eq!(row_of(&menu, TrackRow::SubForcedOnly).value.as_deref(), Some("English"));
        set_sub_mode_for_test(&mut ps, SubMode::Track);
        menu.poll_subtitle_state(&ps, store.view());
        assert_eq!(checked(&menu), [TrackRow::Sub(1)]);
        teardown(&ps);
    }

    /// A pick the route has not reported yet keeps its check through the live poll (a pick that waits
    /// on the server's answer, such as a burn), until the session agrees with it.
    #[test]
    fn the_live_poll_keeps_a_pick_until_the_session_reports_it() {
        let _g = plx_base::testlock::serial();
        let (mut menu, mut ps, store) = open(
            SubMode::Track,
            SubtitleEffect::Embedded,
            vec![audio(10, "English", "eng")],
            english_with_a_forced_track(),
        );
        assert_eq!(checked(&menu), [TrackRow::Sub(1)]);
        ok_on(&mut menu, &store, TrackRow::Sub(0));
        menu.poll_subtitle_state(&ps, store.view());
        assert_eq!(checked(&menu), [TrackRow::Sub(0)], "the session still reports the old track");
        plx_media::route::set_subtitle(&mut ps, 1);
        menu.poll_subtitle_state(&ps, store.view());
        assert!(!menu.awaiting, "the session caught up");
        ok_on(&mut menu, &store, TrackRow::SubForcedOnly);
        menu.poll_subtitle_state(&ps, store.view());
        assert_eq!(checked(&menu), [TrackRow::SubForcedOnly], "a Forced only pick is held the same way");
        teardown(&ps);
    }

    /// **The row fits the panel in every shipped language WITH its read-out**, the longest case: the
    /// catalog words beside the longest language names a stream can carry (the read-out is bounded,
    /// so a long name or a region qualifier never clips the row's own words), at the shared menu cap
    /// and hugged.
    #[test]
    fn the_forced_only_row_with_its_readout_fits_the_panel_in_every_shipped_language() {
        use plx_os::i18n::{language_on_this_thread_for_test, SHIPPED};
        let mut out = Vec::new();
        for language in SHIPPED {
            for name in ["Portuguese (Brazil)", "Norwegian Bokm\u{e5}l", "Serbo-Croatian", "Scottish Gaelic", "Tagalog"] {
                let _g = plx_base::testlock::serial();
                let _guard = language_on_this_thread_for_test(language);
                let subs = vec![stream(1, 0, name, "xxx", ""), forced(999, 1, name, "xxx")];
                let (menu, ps, _store) =
                    open(SubMode::ForcedOnly, SubtitleEffect::Embedded, vec![audio(10, name, "xxx")], subs);
                let row = row_of(&menu, TrackRow::SubForcedOnly);
                assert_eq!(row.label, plx_os::i18n::msg::widgets_tracks_forced_only(), "{language:?}");
                assert!(row.value.as_deref().is_some_and(|v| !v.is_empty() && v.chars().count() <= 11), "{language:?} {name}");
                out.extend(menu.menu.form().table.menu_cap_failure(&plx_base::fontcov::advances::ShippedMeasure, language.tag()));
                out.extend(menu.menu.form().table.app_fit_failures(plx_ui::table::MENU_MAX_W, language.tag()));
                out.extend(menu.menu.form().table.app_fit_failures_hugged(language.tag()));
                teardown(&ps);
            }
        }
        plx_ui::table::assert_no_fit_failures(&out);
    }

    /// The key-level gate: the row's words exist in every shipped catalogue and are the SAME words
    /// the account-wide Forced Subtitles setting already ships (`settings.audio.only_forced.short`),
    /// which the Belarusian review (skarnik.by, verbum.by) covered once.
    #[test]
    fn the_forced_only_words_are_in_every_catalogue_and_match_the_settings_value() {
        use plx_os::i18n::{language_on_this_thread_for_test, msg, SHIPPED};
        for language in SHIPPED {
            let _g = plx_base::testlock::serial();
            let _guard = language_on_this_thread_for_test(language);
            let words = msg::widgets_tracks_forced_only();
            assert!(!words.trim().is_empty(), "{language:?}");
            assert_eq!(words, msg::settings_audio_only_forced_short(), "{language:?}: one vocabulary for one concept");
        }
    }
}

#[cfg(test)]
mod focus_tests {
    use super::*;
    use plx_machine::machine::{Cx, EntryId, FocusKey, FocusRead, GroupId, Host as MachineHost, InputOwner, PressRead, Tick};
    use plx_ui::a11y::Role;
    use plx_ui::screen::{At, Dir, Focusable, GroupSpec, Placed, Step};

    /// **The menu as the overlay screen answers the engine for it**: every query is the component's own
    /// ([`plx_ui::menu::Menu`]), asked the way `PlayerOverlayScreen`'s `Focusable` asks it.
    struct TrackMenuPart<'a> {
        state: &'a TrackMenuState,
        entry: EntryId,
        group: GroupId,
    }

    impl Focusable<HostFixture> for TrackMenuPart<'_> {
        fn groups(&self, cx: &Cx<'_, HostFixture>, out: &mut Vec<GroupSpec>) {
            self.state.menu().groups(self.group, cx.measure, out);
        }
        fn group_of(&self, key: &u32, _cx: &Cx<'_, HostFixture>) -> Option<GroupId> {
            self.state.menu().group_of(key, self.group)
        }
        fn neighbour(&self, key: FocusKey<u32>, dir: Dir, _cx: &Cx<'_, HostFixture>) -> Step<u32> {
            self.state.menu().neighbour(self.entry, key, dir)
        }
        fn place(&self, key: &u32, cx: &Cx<'_, HostFixture>, _at: At) -> Option<Placed> {
            self.state.menu().place(key, cx.measure)
        }
        fn reconcile(&self, want: FocusKey<u32>, _cx: &Cx<'_, HostFixture>) -> FocusKey<u32> {
            self.state.menu().reconcile(self.entry, want, self.group)
        }
        fn seat(&self, _g: GroupId, _from: Placed, _cx: &Cx<'_, HostFixture>) -> FocusKey<u32> {
            self.state.menu().seat(self.entry)
        }
        fn a11y(&self, key: &u32, _cx: &Cx<'_, HostFixture>) -> Option<plx_ui::a11y::A11y<'_>> {
            self.state.a11y(key)
        }
        fn a11y_elems(&self, g: GroupId, _cx: &Cx<'_, HostFixture>, out: &mut Vec<u32>) {
            self.state.a11y_elems(g, self.group, out)
        }
    }

    /// The focus element of the `i`-th Audio row, named by identity.
    fn audio_key(i: usize) -> u32 {
        TrackRow::Audio(i).key().0
    }

    struct HostFixture;
    impl MachineHost for HostFixture {
        type Arg = plx_ui::fixture::FixtureArg;
        type Fx = plx_ui::fixture::FixtureFx;
        type Msg = plx_ui::fixture::FixtureMsg;
        type Elem = u32;
        type Views<'a> = ();
        type Init = plx_ui::fixture::FixtureInit;
        type Memory = ();
    }

    fn with_cx<R>(entry: EntryId, test: impl FnOnce(&Cx<'_, HostFixture>) -> R) -> R {
        let measure = plx_ui::fixture::FixtureMeasure;
        test(&Cx {
            views: (),
            tick: Tick::default(),
            measure: &measure,
            focus: FocusRead::default(),
            press: PressRead::default(),
            owner: InputOwner::Entry(entry),
            modal: Default::default(), page_image: Default::default(), hold_hint: Default::default(),
        })
    }

    /// A three-row Audio tab, built without a `PlaybackSession` or a playing item — nothing here
    /// reads either.
    fn three_row_menu() -> TrackMenuState {
        let mut sec = FormSection::new("Audio");
        for (i, label) in ["English", "Русский", "Français"].into_iter().enumerate() {
            sec = sec.item(TrackRow::Audio(i), RowKind::Choice, (), Row::new(label));
        }
        let mut form = FormTable::new(plx_ui::table_screen::BAND_BASE);
        form.set(TrackForm::new().section(sec), None);
        menu_of(form)
    }

    /// A menu showing `form`, with nothing else about it asked of a playback or a playing item.
    fn menu_of(form: TrackTable) -> TrackMenuState {
        let core = TrackCore {
            tab: 0,
            active_audio: 0,
            active_sub: -1,
            awaiting: false,
            forced_only: false,
            forced_lang: String::new(),
            offset_ms: 0,
            tone: SubtitleTone::White,
            size: SubtitleSize::Medium,
            position: SubtitlePosition::LOW,
            font: SubtitleFont::Inter,
            edge: SubtitleEdge::Outline,
            background: SubtitleBackground::Off,
            system_face: None,
            renderer: SubRenderer::Text,
            takes_colour: true,
            sub_sig: None,
            other: Vec::new(),
            root_tracks: Vec::new(),
            yours: Vec::new(),
            enhance_shown: None,
            enhance_route: None,
            enhance_disabled: None,
            enhance_subtitle_effect: plx_media::route::SubtitleEffect::None,
            sticky_audio_target: None,
            search: None,
            search_watching: false,
            item_sidecars: Vec::new(),
        };
        let mut menu = Menu::new(host(crate::player_hud::classic::ctrl_row_hit_rect()), Class::Picker, BAND_BASE);
        *menu.form_mut() = form;
        TrackMenuState { core, menu, background_owner: None }
    }

    /// **The rows of the Audio tab are `audio.<i>`** and the menu conforms (every row projects,
    /// ids are unique, the inverse finds each row, the group lists no more rows than it declares, and
    /// some when it declares any); the title band's pointer-only key and a key of no row project nothing.
    #[test]
    fn audio_rows_are_named_by_their_track_index_and_conform() {
        let e = EntryId(5);
        let st = three_row_menu();
        let part = TrackMenuPart { state: &st, entry: e, group: GroupId(0) };
        with_cx(e, |cx| {
            plx_ui::a11y::conformance(&part, cx);
            let at = |key: u32| {
                <TrackMenuPart as Focusable<HostFixture>>::a11y(&part, &key, cx).map(|a| (a.path.to_string(), a.role))
            };
            assert_eq!(at(audio_key(0)), Some(("audio.0".to_string(), Role::Row)));
            assert_eq!(at(audio_key(2)), Some(("audio.2".to_string(), Role::Row)));
            assert_eq!(at(plx_ui::page_stack::TITLE_KEY), None);
            assert_eq!(at(9999), None);
            let path = A11yPath::parse_relative("audio.1").expect("a relative path");
            assert_eq!(<TrackMenuPart as Focusable<HostFixture>>::a11y_find(&part, &path, cx), Some(audio_key(1)));
        });
    }

    /// **Every kind of row has a name of its own**: the root's Off, Forced only and tracks, the
    /// DSP switches, the Style page's drill-ins and a picker's rungs, the language pages and the
    /// search rows. One page holding one of each conforms, so no two share an id.
    #[test]
    fn every_kind_of_row_has_a_unique_name() {
        use plx_data::metadata::sub_layout::LangId;
        let nav = || RowKind::Nav(TrackPage::Style);
        let rows: Vec<(TrackRow, RowKind<TrackPage>, &str, Role)> = vec![
            (TrackRow::Audio(0), RowKind::Choice, "audio.0", Role::Row),
            (TrackRow::Audio(1), RowKind::Choice, "audio.1", Role::Row),
            (TrackRow::Boost, RowKind::Toggle, "boost", Role::Toggle),
            (TrackRow::Loudness, RowKind::Toggle, "loudness", Role::Toggle),
            (TrackRow::SubOff, RowKind::Choice, "off", Role::Row),
            (TrackRow::SubForcedOnly, RowKind::Choice, "forced", Role::Row),
            (TrackRow::Sub(0), RowKind::Choice, "sub.0", Role::Row),
            (TrackRow::Sub(2), RowKind::Choice, "sub.2", Role::Row),
            (TrackRow::Timing, nav(), "timing", Role::Row),
            (TrackRow::Style, nav(), "style", Role::Row),
            (TrackRow::OpenOther, nav(), "other", Role::Row),
            (TrackRow::OpenLang(LangId { stream: 7, slot: 1 }), nav(), "lang.1", Role::Row),
            (TrackRow::OpenField(StyleField::Size), nav(), "field.size", Role::Row),
            (TrackRow::OpenField(StyleField::Position), nav(), "field.position", Role::Row),
            (TrackRow::OpenField(StyleField::Color), nav(), "field.color", Role::Row),
            (TrackRow::Choice(StyleField::Size, 0), RowKind::Choice, "size.0", Role::Row),
            (TrackRow::Choice(StyleField::Position, 1), RowKind::Choice, "position.1", Role::Row),
            (TrackRow::Choice(StyleField::Color, 3), RowKind::Choice, "color.3", Role::Row),
            (TrackRow::OpenSearch, nav(), "search", Role::Row),
            (TrackRow::SearchLang, nav(), "search_language", Role::Row),
            (TrackRow::SearchRetry, RowKind::Button, "retry", Role::Button),
            (TrackRow::SearchHit(4), RowKind::Button, "hit.4", Role::Button),
            (TrackRow::LangChoice(2), RowKind::Choice, "language.2", Role::Row),
        ];
        let sec = rows
            .iter()
            .fold(FormSection::new("All"), |sec, (id, kind, _, _)| sec.item(*id, kind.clone(), (), Row::new("row")));
        let mut form = FormTable::new(plx_ui::table_screen::BAND_BASE);
        form.set(TrackForm::new().section(sec), None);
        let st = menu_of(form);
        let e = EntryId(5);
        let part = TrackMenuPart { state: &st, entry: e, group: GroupId(0) };
        with_cx(e, |cx| {
            plx_ui::a11y::conformance(&part, cx);
            for (id, _, name, role) in &rows {
                let got = <TrackMenuPart as Focusable<HostFixture>>::a11y(&part, &id.key().0, cx)
                    .map(|a| (a.path.to_string(), a.role));
                assert_eq!(got, Some((name.to_string(), *role)), "{id:?}");
            }
        });
    }

    /// **UP/DOWN step by one row and clamp at both ends**, matching
    /// [`TrackMenuState::move_focus`]'s own clamp.
    #[test]
    fn up_down_step_by_one_and_clamp_at_both_ends() {
        let e = EntryId(5);
        let st = three_row_menu();
        let part = TrackMenuPart { state: &st, entry: e, group: GroupId(0) };
        with_cx(e, |cx| {
            let step = |i: u32, dir: Dir| {
                match <TrackMenuPart as Focusable<HostFixture>>::neighbour(
                    &part,
                    FocusKey { entry: e, elem: i },
                    dir,
                    cx,
                ) {
                    Step::Move(k) => Some(k.elem),
                    Step::Edge => None,
                }
            };
            assert_eq!(step(audio_key(0), Dir::Down), Some(audio_key(1)));
            assert_eq!(step(audio_key(2), Dir::Down), None, "the last row does not wrap");
            assert_eq!(step(audio_key(0), Dir::Up), None, "the first row does not wrap");
            assert_eq!(step(audio_key(1), Dir::Up), Some(audio_key(0)));
        });
    }

    /// **LEFT/RIGHT never move within the group** — they are the screen's own tab switch
    /// (`TrackMenuState::focus_tab`), which is why `neighbour` always answers `Step::Edge` for
    /// them and [`groups`] hands both edges to [`EdgeRule::Screen`].
    #[test]
    fn left_right_are_edges_the_screen_interprets_as_a_tab_switch() {
        let e = EntryId(5);
        let st = three_row_menu();
        let part = TrackMenuPart { state: &st, entry: e, group: GroupId(0) };
        with_cx(e, |cx| {
            assert!(matches!(
                <TrackMenuPart as Focusable<HostFixture>>::neighbour(
                    &part,
                    FocusKey { entry: e, elem: audio_key(1) },
                    Dir::Left,
                    cx,
                ),
                Step::Edge
            ));
            let mut groups = Vec::new();
            <TrackMenuPart as Focusable<HostFixture>>::groups(&part, cx, &mut groups);
            let g = groups.into_iter().next().expect("one group");
            assert!(matches!(g.edge[2], plx_ui::screen::EdgeRule::Screen));
            assert!(matches!(g.edge[3], plx_ui::screen::EdgeRule::Screen));
        });
    }

    /// `place` reports exactly the row rect `TableView::row_frame` — and so the old `draw` —
    /// paints at.
    #[test]
    fn place_matches_the_tables_own_row_frame() {
        let e = EntryId(5);
        let st = three_row_menu();
        let r = st.menu.panel_rect(&plx_ui::fixture::FixtureMeasure);
        let want = st.menu.form().table.row_frame(r, 2);
        let part = TrackMenuPart { state: &st, entry: e, group: GroupId(0) };
        with_cx(e, |cx| {
            let placed = <TrackMenuPart as Focusable<HostFixture>>::place(&part, &audio_key(2), cx, At::Drawn);
            assert_eq!(
                placed.map(|p| (p.rect.x, p.rect.y, p.rect.w, p.rect.h)),
                want.map(|r| (r.x, r.y, r.w, r.h))
            );
        });
    }

    /// **Reordering the menu moves no focus key.** The rows are the same three identities in the
    /// opposite order: the focused row stays focused (by identity, through `FormTable::set`), its
    /// key is the one it always had, `seat` hands the engine that key, `place` finds it at its new
    /// position, and a DOWN step from it goes to whichever row now sits below.
    #[test]
    fn reordering_the_rows_moves_no_focus_key() {
        let e = EntryId(5);
        let mut st = three_row_menu();
        st.menu.form_mut().table.sel = 2; // Audio(2), the last row
        let mut sec = FormSection::new("Audio");
        for i in [2usize, 1, 0] {
            sec = sec.item(TrackRow::Audio(i), RowKind::Choice, (), Row::new(format!("row {i}")));
        }
        let keep = st.menu.form().selected_id().copied();
        st.menu.form_mut().set(TrackForm::new().section(sec), keep.as_ref());
        assert_eq!(st.menu.form().selected_id(), Some(&TrackRow::Audio(2)), "focus followed the identity");
        assert_eq!(st.menu.form().table.sel, 0, "…to its new position");

        let part = TrackMenuPart { state: &st, entry: e, group: GroupId(0) };
        with_cx(e, |cx| {
            let seat = <TrackMenuPart as Focusable<HostFixture>>::seat(
                &part,
                GroupId(0),
                Placed { rect: Rect::new(0.0, 0.0, 1.0, 1.0), rest_rect: Rect::new(0.0, 0.0, 1.0, 1.0), clip: Rect::new(0.0, 0.0, 1.0, 1.0), index: None },
                cx,
            );
            assert_eq!(seat.elem, audio_key(2), "the engine is told the key the row always had");
            let placed = <TrackMenuPart as Focusable<HostFixture>>::place(&part, &audio_key(2), cx, At::Drawn)
                .expect("the moved row still places");
            assert_eq!(placed.index, Some(0));
            let Step::Move(next) = <TrackMenuPart as Focusable<HostFixture>>::neighbour(
                &part,
                FocusKey { entry: e, elem: audio_key(2) },
                Dir::Down,
                cx,
            ) else {
                panic!("DOWN from the first row moves")
            };
            assert_eq!(next.elem, audio_key(1), "stepping follows the NEW order");
        });
    }

    /// **The follow-up gap.** A row count that shrinks and grows back (the Audio tab's enhancement
    /// rows vanishing under a live poll rebuild, then returning) can leave the ENGINE's own
    /// remembered focus index stale relative to `table.sel`: `TrackMenuState::rebuild_audio`
    /// restores `table.sel` onto the toggle row's new position (`sticky_audio_target`), but the
    /// engine has no way to learn that unless `reconcile` actually reports it. Before the fix,
    /// `reconcile` answered `settle(want)` — clamping the ENGINE's own possibly-stale index — which
    /// only differs from `want` when that raw index is now literally out of range, so a mere
    /// position change the panel already resolved (not a shrink past it) went unreported and the
    /// engine's remembered element stayed wrong. `reconcile` must instead always answer the panel's
    /// own `table.sel`, so the engine adopts it whenever it disagrees.
    #[test]
    fn reconcile_reports_the_panels_own_cursor_not_a_clamp_of_the_engines_stale_index() {
        let e = EntryId(5);
        let mut st = three_row_menu();
        // The panel's own rebuild has already moved `table.sel` to row 2 (e.g. `sticky_audio_target`
        // restoring focus onto the toggle row once the enhancement rows came back).
        st.menu.form_mut().table.sel = 2;
        let part = TrackMenuPart { state: &st, entry: e, group: GroupId(0) };
        with_cx(e, |cx| {
            // The engine still remembers row 0 — a perfectly in-range index for this 3-row table,
            // so the old clamp-`want` implementation would answer it back UNCHANGED.
            let want = FocusKey { entry: e, elem: audio_key(0) };
            let got = <TrackMenuPart as Focusable<HostFixture>>::reconcile(&part, want, cx);
            assert_eq!(
                got.elem, audio_key(2),
                "reconcile must follow the panel's own table.sel, not echo back an in-range `want`"
            );
        });
    }
}

#[cfg(test)]
mod localized_offset_tests {
    #[test]
    fn subtitle_timing_uses_locale_decimal_and_unit_without_changing_offset_sign() {
        use plx_os::i18n::{LocaleContext, Preference};
        for (preference, region, negative, positive) in [
            (Preference::En, "en-US", "-0.1 s", "+1.3 s"),
            (Preference::Es, "es-ES", "-0,1 s", "+1,3 s"),
            (Preference::Be, "be-BY", "-0,1 с", "+1,3 с"),
            (Preference::Fr, "fr-FR", "-0,1 s", "+1,3 s"),
            (Preference::De, "de-DE", "-0,1 s", "+1,3 s"),
            (Preference::Hu, "hu-HU", "-0,1 mp", "+1,3 mp"),
            (Preference::Ru, "ru-RU", "-0,1 с", "+1,3 с"),
        ] {
            let locale = LocaleContext::resolve(preference, None, Some(region), None, None);
            assert_eq!(crate::timing_capsule::offset_seconds_in(-100, true, &locale), negative);
            assert_eq!(crate::timing_capsule::offset_seconds_in(1300, true, &locale), positive);
        }
    }
}

#[cfg(test)]
mod keyed_form_tests {
    use super::tests::{store_with, store_with_audio, stream};
    use super::*;
    use plx_ui::form::RowKeys;
    use plx_media::route::{enhancement_test_session, reset_player_control_for_test, EnhTestFixture};

    fn audio(id: i64, index: i64, default: bool) -> metadata::Stream {
        metadata::Stream { id, index, codec: "aac".into(), channels: 2, default, ..Default::default() }
    }

    fn key_of(menu: &TrackMenuState, id: TrackRow) -> Option<RowKey> {
        menu.menu.form().index_of(&id).and_then(|i| menu.menu.form().key_at(i))
    }

    #[test]
    fn keys_are_distinct_across_both_tabs_and_below_the_ceiling() {
        let mut ids = vec![TrackRow::SubOff, TrackRow::Timing, TrackRow::Style, TrackRow::Boost, TrackRow::Loudness];
        ids.push(TrackRow::StyleEditor);
        for field in StyleField::ALL {
            ids.push(TrackRow::OpenField(field));
            ids.extend((0..=field.rungs()).map(|i| TrackRow::Choice(field, i)));
        }
        ids.extend((0..40).flat_map(|i| [TrackRow::Sub(i), TrackRow::Audio(i)]));
        let keys: Vec<u32> = ids.iter().map(|i| i.key().0).collect();
        for (n, a) in keys.iter().enumerate() {
            assert!(*a < BAND_BASE);
            assert!(!keys[n + 1..].contains(a), "duplicate key {a:#x}");
        }
    }

    /// **A live refresh that inserts the enhancement rows leaves focus on the same audio track**,
    /// found by id, with no pending reseat (the engine's key still names the landed row).
    #[test]
    fn a_live_refresh_inserting_the_enhancement_rows_keeps_focus_on_the_same_audio_track() {
        let _g = plx_base::testlock::serial();
        let store = store_with_audio(vec![audio(501, 0, true), audio(502, 1, false)]);
        let (ps_hidden, _s1) = enhancement_test_session(EnhTestFixture {
            pass: plx_plex::plex::serverinfo::Subscription::No,
            ..Default::default()
        });
        let mut menu = TrackMenuState::new(&ps_hidden, store.view(), 0, Vec::new());
        assert_eq!(menu.ids(), vec![TrackRow::Audio(0), TrackRow::Audio(1)]);
        menu.focus_key(TrackRow::Audio(1).key().0);
        let before = key_of(&menu, TrackRow::Audio(1));

        let (ps_offered, _s2) = enhancement_test_session(EnhTestFixture::default());
        menu.update(0.0, &plx_ui::fixture::FixtureMeasure, &ps_offered, store.view());

        assert!(menu.enhance_shown.is_some(), "premise: the pair was inserted");
        assert_eq!(menu.ids().len(), 4, "two tracks + Boost + Loudness");
        assert_eq!(menu.selected_id(), Some(TrackRow::Audio(1)));
        assert_eq!(key_of(&menu, TrackRow::Audio(1)), before, "the track's key did not move");
        assert_eq!(RowKeys::reseat(menu.menu.form()), None, "the engine's key still names the landed row");
        reset_player_control_for_test(&ps_hidden);
        plx_plex::plex::reset_servers_for_test();
    }

    /// **Adding a subtitle track to the offered list moves no other row's key**, even though the
    /// added track sorts above them on screen (its key is its subs-list index, not its position).
    #[test]
    fn focus_keys_are_stable_when_a_subtitle_track_is_added() {
        let _g = plx_base::testlock::serial();
        plx_media::player::sidecar::reset();
        let ps = plx_media::route::PlaybackSession::IDLE;
        let two = vec![stream(1, 0, "English", "eng", ""), stream(2, 1, "French", "fra", "")];
        let mut three = two.clone();
        three.push(stream(3, 2, "Arabic", "ara", "")); // "yours" ranks Arabic first
        let yours = || vec!["ara".to_string(), "eng".to_string(), "fra".to_string()];
        let (a, b) = (store_with(two), store_with(three));
        let before = TrackMenuState::new(&ps, a.view(), 1, yours());
        let after = TrackMenuState::new(&ps, b.view(), 1, yours());
        assert!(after.menu.form().index_of(&TrackRow::Sub(2)) < after.menu.form().index_of(&TrackRow::Sub(0)),
            "premise: the new track is drawn ABOVE the existing ones");
        for id in [TrackRow::SubOff, TrackRow::Timing, TrackRow::Style, TrackRow::Sub(0), TrackRow::Sub(1)] {
            assert!(key_of(&before, id).is_some(), "{id:?} is built");
            assert_eq!(key_of(&before, id), key_of(&after, id), "{id:?} kept its key");
        }
    }

    /// **A language's drill-in keeps its identity when tracks are added** — a track of another
    /// language that sorts above it, a second track of its own language, a later track of a new
    /// language: `OpenLang` is the stream id of the language's first track, never a list position.
    /// Its KEY is its ordinal on the page (what the focus engine needs: unique, below the ceiling),
    /// so it follows the language when another sorts above it, and the form's `reseat` carries the
    /// engine along.
    #[test]
    fn an_open_lang_is_the_same_row_when_tracks_are_added() {
        let _g = plx_base::testlock::serial();
        plx_media::player::sidecar::reset();
        let ps = plx_media::route::PlaybackSession::IDLE;
        let base = vec![
            stream(1, 0, "German", "deu", ""),
            stream(2, 1, "French", "fra", ""),
            stream(3, 2, "French", "fra", "SDH"),
        ];
        let mut more = base.clone();
        more.push(stream(4, 3, "Arabic", "ara", "")); // sorts above French on the page
        more.push(stream(5, 4, "French", "fra", "Commentary"));
        let other_page = |subs: Vec<metadata::Stream>| {
            let store = store_with(subs);
            let mut menu = TrackMenuState::new(&ps, store.view(), 1, Vec::new());
            menu.push(TrackPage::OtherLanguages);
            menu
        };
        let (before, after) = (other_page(base), other_page(more));
        let french = TrackRow::OpenLang(LangId { stream: 2, slot: 0 });
        assert!(key_of(&before, french).is_some(), "French is a drill-in on the page");
        assert!(after.menu.form().index_of(&french).is_some(), "the same identity is on the page after");
        assert!(after.menu.form().index_of(&TrackRow::Sub(3)) < after.menu.form().index_of(&french), "premise: Arabic is drawn above it");
        let keys = after.keys();
        assert_eq!(keys.len(), keys.iter().collect::<std::collections::HashSet<_>>().len(), "keys are unique on the page");
        assert_ne!(key_of(&after, french), key_of(&after, TrackRow::OpenOther));
    }

    /// **Initial focus is the active track on both tabs** — and Off when no subtitle is active.
    #[test]
    fn initial_focus_lands_on_the_active_track_on_both_tabs() {
        let _g = plx_base::testlock::serial();
        plx_media::player::sidecar::reset();
        let ps = plx_media::route::PlaybackSession::IDLE;
        // Audio: the flagged default (IDLE records no sid) is the SECOND track
        let store = store_with_audio(vec![audio(501, 0, false), audio(502, 1, true), audio(503, 2, false)]);
        let menu = TrackMenuState::new(&ps, store.view(), 0, Vec::new());
        assert_eq!(menu.selected_id(), Some(TrackRow::Audio(1)));
        assert_eq!(menu.sel(), 1);

        // Subtitles: Off when none is active, else the active track (even inside "Other languages")
        let subs = vec![stream(1, 0, "English", "eng", ""), stream(2, 1, "French", "fra", "")];
        let store = store_with(subs);
        let mut menu = TrackMenuState::new(&ps, store.view(), 1, vec!["eng".into(), "fra".into()]);
        assert_eq!(menu.selected_id(), Some(TrackRow::SubOff));
        menu.active_sub = 1;
        menu.rebuild(&ps, store.view(), 1);
        assert_eq!(menu.selected_id(), Some(TrackRow::Sub(1)));
        menu.focus_tab(&ps, store.view(), 0); // a tab switch re-opens on that tab's own active row
        menu.focus_tab(&ps, store.view(), 1);
        assert_eq!(menu.selected_id(), Some(TrackRow::Sub(1)));
    }
}

#[cfg(test)]
mod style_page_tests {
    use super::tests::{store_with, stream};
    use super::*;
    use plx_ui::page_stack;
    use plx_ui::theme;
    use plx_media::route::{enhancement_test_session, reset_player_control_for_test, EnhTestFixture, SubtitleEffect};

    fn teardown(ps: &plx_media::route::PlaybackSession) {
        reset_player_control_for_test(ps);
        plx_plex::plex::reset_servers_for_test();
    }

    /// A direct-play route with the subtitle `codec` active (or none when `effect` is `None`).
    fn open_with(
        codec: &str,
        effect: SubtitleEffect,
    ) -> (TrackMenuState, plx_media::route::PlaybackSession, plx_data::stores::metadata::MetadataStore) {
        open_with_ink(codec, effect, None)
    }

    /// [`open_with`] on a session whose readout already carries the media side's colour fact `ink`
    /// (`player::deliver_subtitle_ink`'s value: `None` = the ASS header is not known yet).
    fn open_with_ink(
        codec: &str,
        effect: SubtitleEffect,
        ink: Option<bool>,
    ) -> (TrackMenuState, plx_media::route::PlaybackSession, plx_data::stores::metadata::MetadataStore) {
        let (mut ps, _sid) = enhancement_test_session(EnhTestFixture {
            remux: None,
            subtitle_effect: effect,
            ..Default::default()
        });
        ps.step_readout(plx_media::player::readout::ReadoutEvent::SubtitleInk(ink));
        let mut s = stream(999, 0, "English", "eng", "");
        s.codec = codec.into();
        let store = store_with(vec![s]);
        let menu = TrackMenuState::new(&ps, store.view(), 1, vec!["eng".into()]);
        (menu, ps, store)
    }

    fn open_text() -> (TrackMenuState, plx_media::route::PlaybackSession, plx_data::stores::metadata::MetadataStore) {
        open_with("srt", SubtitleEffect::Sidecar)
    }

    fn focus_id(menu: &mut TrackMenuState, id: TrackRow) {
        let i = menu.menu.form().index_of(&id).unwrap_or_else(|| panic!("{id:?} is not on this page"));
        menu.focus_row(i as c_int);
        assert_eq!(menu.selected_id(), Some(id));
    }

    fn row_of(menu: &TrackMenuState, id: TrackRow) -> &Row {
        let i = menu.menu.form().index_of(&id).unwrap_or_else(|| panic!("{id:?} is not on this page"));
        menu.menu.form().table.sections.iter().flat_map(|s| &s.rows).nth(i).unwrap()
    }

    /// OK on Style pushes the Style page, focus on Size by id; OK on Size pushes its picker with
    /// the checked rung focused; LEFT pops each back onto the row that opened it.
    #[test]
    fn push_lands_on_an_explicit_id_and_pop_restores_the_opener() {
        let _g = plx_base::testlock::serial();
        let (mut menu, ps, store) = open_text();
        focus_id(&mut menu, TrackRow::Style);
        assert_eq!(menu.on_ok(store.view()), TrackOk::Navigated);
        assert_eq!(menu.page_path(), [TrackPage::Style]);
        assert_eq!(menu.selected_id(), Some(TrackRow::OpenField(StyleField::Size)));
        assert_eq!(menu.menu.form().table.title(), Some(plx_os::i18n::msg::widgets_tracks_style()));

        focus_id(&mut menu, TrackRow::OpenField(StyleField::Position));
        assert_eq!(menu.on_ok(store.view()), TrackOk::Navigated);
        assert_eq!(menu.page_path(), [TrackPage::Style, TrackPage::Picker(StyleField::Position)]);
        assert_eq!(
            menu.selected_id(),
            Some(TrackRow::Choice(StyleField::Position, menu.current_rung(StyleField::Position))),
            "a picker opens on its checked rung"
        );

        menu.on_left(&ps, store.view());
        assert_eq!(menu.page_path(), [TrackPage::Style]);
        assert_eq!(menu.selected_id(), Some(TrackRow::OpenField(StyleField::Position)), "the opener, by id");
        menu.on_left(&ps, store.view());
        assert!(menu.page_path().is_empty());
        assert_eq!(menu.selected_id(), Some(TrackRow::Style));
        assert_eq!(menu.menu.form().table.title(), None, "the root has no title band");
        teardown(&ps);
    }

    /// RIGHT on a Nav row enters the page exactly as OK does; RIGHT off one is the tab switch.
    #[test]
    fn right_on_a_nav_row_pushes_and_left_at_the_root_switches_tab() {
        let _g = plx_base::testlock::serial();
        let (mut menu, ps, store) = open_text();
        focus_id(&mut menu, TrackRow::Style);
        menu.on_right(&ps, store.view());
        assert_eq!(menu.page_path(), [TrackPage::Style]);
        assert!(!menu.pop(&ps, store.view()) || menu.page_path().is_empty());
        assert!(!menu.pop(&ps, store.view()), "BACK at the root pops nothing: the caller dismisses");
        menu.on_left(&ps, store.view());
        assert_eq!(menu.tab, 0, "LEFT at the root is still the tab switch");
        teardown(&ps);
    }

    /// A pop reinstates the scroll the page was left at, not the top.
    #[test]
    fn pop_restores_the_scroll_the_root_was_left_at() {
        let _g = plx_base::testlock::serial();
        let (ps, _sid) = enhancement_test_session(EnhTestFixture {
            remux: None,
            subtitle_effect: SubtitleEffect::Sidecar,
            ..Default::default()
        });
        let subs: Vec<_> = (0..40).map(|i| stream(999 + i, i, "English", "eng", &format!("Track {i}"))).collect();
        let store = store_with(subs);
        let mut menu = TrackMenuState::new(&ps, store.view(), 1, vec!["eng".to_string()]);
        focus_id(&mut menu, TrackRow::Style);
        for _ in 0..240 {
            menu.update(0.016, &plx_ui::fixture::FixtureMeasure, &ps, store.view());
        }
        let left_at = menu.menu.form().table.scroll_pos();
        assert!(left_at > 0.0, "the premise: 40 tracks push Style below the fold ({left_at})");
        assert_eq!(menu.on_ok(store.view()), TrackOk::Navigated);
        assert!(menu.menu.form().table.scroll_pos() < left_at, "a page starts at its top");
        assert!(menu.pop(&ps, store.view()));
        assert_eq!(menu.menu.form().table.scroll_pos(), left_at);
        assert_eq!(menu.selected_id(), Some(TrackRow::Style));
        teardown(&ps);
    }

    /// Picking a rung commits it live, keeps the panel and page open and moves the checkmark; the
    /// already-checked rung is inert.
    #[test]
    fn a_picker_pick_commits_live_and_moves_the_checkmark() {
        let _g = plx_base::testlock::serial();
        let (mut menu, ps, store) = open_text();
        focus_id(&mut menu, TrackRow::Style);
        assert_eq!(menu.on_ok(store.view()), TrackOk::Navigated);
        assert_eq!(menu.on_ok(store.view()), TrackOk::Navigated, "Size");
        let current = menu.current_rung(StyleField::Size);
        assert!(row_of(&menu, TrackRow::Choice(StyleField::Size, current)).checked);
        assert_eq!(menu.on_ok(store.view()), TrackOk::Inert, "the focused rung is the checked one");

        let other = (current + 1) % StyleField::Size.rungs();
        focus_id(&mut menu, TrackRow::Choice(StyleField::Size, other));
        assert_eq!(
            menu.on_ok(store.view()),
            TrackOk::Commit {
                commit: TrackCommit::SubtitleSize(SubtitleSize::from_index(other as u8)),
                keep_open: true
            }
        );
        assert_eq!(menu.page_path().len(), 2, "the page stays");
        assert!(row_of(&menu, TrackRow::Choice(StyleField::Size, other)).checked);
        assert!(!row_of(&menu, TrackRow::Choice(StyleField::Size, current)).checked);
        teardown(&ps);
    }

    /// **Edge and Background are pickers like the rest**: each lists its whole ladder in order, opens
    /// on the profile's pick, and a pick commits its own setting live with the page kept.
    #[test]
    fn edge_and_background_pick_their_own_settings() {
        let _g = plx_base::testlock::serial();
        let (ps, _sid) = enhancement_test_session(EnhTestFixture {
            remux: None,
            subtitle_effect: SubtitleEffect::Sidecar,
            ..Default::default()
        });
        let store = store_with(vec![stream(999, 0, "English", "eng", "")]);
        let prefs = StylePrefs { edge: SubtitleEdge::DropShadow, background: SubtitleBackground::Translucent, ..StylePrefs::default() };
        let mut menu = TrackMenuState::new_with_preferences(&ps, store.view(), 1, vec!["eng".into()], false, prefs, None,
            crate::player_hud::classic::ctrl_row_hit_rect());
        assert_eq!(StyleField::Edge.rungs(), SubtitleEdge::LADDER.len());
        assert_eq!(StyleField::Background.rungs(), SubtitleBackground::LADDER.len());
        assert_eq!(menu.current_label(StyleField::Edge), subtitle_edge_label(SubtitleEdge::DropShadow));
        assert_eq!(menu.current_label(StyleField::Background), subtitle_background_label(SubtitleBackground::Translucent));

        menu.push(TrackPage::Style);
        menu.push(TrackPage::Picker(StyleField::Edge));
        let rungs: Vec<String> = (0..StyleField::Edge.rungs()).map(|i| row_of(&menu, TrackRow::Choice(StyleField::Edge, i)).label.clone()).collect();
        assert_eq!(rungs, SubtitleEdge::LADDER.map(|e| subtitle_edge_label(e).to_string()), "the whole ladder, in order");
        assert!(row_of(&menu, TrackRow::Choice(StyleField::Edge, SubtitleEdge::DropShadow.index() as usize)).checked);
        focus_id(&mut menu, TrackRow::Choice(StyleField::Edge, SubtitleEdge::ThickOutline.index() as usize));
        assert_eq!(
            menu.on_ok(store.view()),
            TrackOk::Commit { commit: TrackCommit::SubtitleEdge(SubtitleEdge::ThickOutline), keep_open: true }
        );
        assert_eq!(menu.current_label(StyleField::Edge), subtitle_edge_label(SubtitleEdge::ThickOutline));
        assert!(menu.pop(&ps, store.view()));

        menu.push(TrackPage::Picker(StyleField::Background));
        assert!(row_of(&menu, TrackRow::Choice(StyleField::Background, SubtitleBackground::Translucent.index() as usize)).checked);
        focus_id(&mut menu, TrackRow::Choice(StyleField::Background, SubtitleBackground::Solid.index() as usize));
        assert_eq!(
            menu.on_ok(store.view()),
            TrackOk::Commit { commit: TrackCommit::SubtitleBackground(SubtitleBackground::Solid), keep_open: true }
        );
        assert_eq!(menu.page_path(), [TrackPage::Style, TrackPage::Picker(StyleField::Background)], "the page stays");
        teardown(&ps);
    }

    /// The Style page reads the current value of each field on its Nav row.
    #[test]
    fn the_style_page_shows_each_fields_current_value() {
        let _g = plx_base::testlock::serial();
        let (mut menu, ps, store) = open_text();
        focus_id(&mut menu, TrackRow::Style);
        menu.on_ok(store.view());
        for field in StyleField::ALL {
            let row = row_of(&menu, TrackRow::OpenField(field));
            assert_eq!(row.label, field.label());
            assert_eq!(row.value, Some(menu.current_label(field)));
        }
        teardown(&ps);
    }

    /// A face that lacks the playing subtitle's letters says so: under the Style page's Font row for the
    /// picked face, and on each lacking face's row of the Font picker. An Arabic subtitle: Inter and
    /// Arimo map no Arabic; LG Display, whose file is unread on a host, is not claimed.
    #[test]
    fn a_font_that_lacks_the_subtitles_letters_says_so() {
        let _g = plx_base::testlock::serial();
        let (ps, _sid) = enhancement_test_session(EnhTestFixture {
            remux: None,
            subtitle_effect: SubtitleEffect::Sidecar,
            ..Default::default()
        });
        let mut s = stream(999, 0, "Arabic", "ara", "");
        s.codec = "srt".into();
        let store = store_with(vec![s]);
        let mut menu = TrackMenuState::new_with_preferences(&ps, store.view(), 1, vec!["ara".into()], false,
            StylePrefs { font: SubtitleFont::Arimo, ..StylePrefs::default() }, None, crate::player_hud::classic::ctrl_row_hit_rect());
        focus_id(&mut menu, TrackRow::Style);
        menu.on_ok(store.view());
        let page_notes = |menu: &TrackMenuState| -> Vec<String> {
            menu.menu.form().table.sections.iter().flat_map(|s| &s.rows).filter(|r| r.is_note()).map(|r| r.label.to_string()).collect()
        };
        assert_eq!(page_notes(&menu), [plx_os::i18n::msg::widgets_tracks_style_font_fallback_note("Arabic")]);
        assert_eq!(row_of(&menu, TrackRow::OpenField(StyleField::Font)).detail, "", "a note, not a sub-line the value would cut");
        focus_id(&mut menu, TrackRow::OpenField(StyleField::Font));
        menu.on_ok(store.view());
        let note = plx_os::i18n::msg::widgets_tracks_style_font_fallback("Arabic");
        let details: Vec<String> = (0..3).map(|i| row_of(&menu, TrackRow::Choice(StyleField::Font, i)).detail.clone()).collect();
        assert_eq!(details, [note.clone(), String::new(), note], "Inter, LG Display, Arimo");
        teardown(&ps);
    }

    /// **The font note fits in every shipped language**: the Style page's wrapped note and the Font
    /// picker's sub-lines, at the shared menu cap and the hugged width, with the real font measure.
    #[test]
    fn the_font_note_fits_in_every_shipped_language() {
        use plx_os::i18n::{language_on_this_thread_for_test, SHIPPED};
        let mut out = Vec::new();
        for language in SHIPPED {
            let _g = plx_base::testlock::serial();
            let _guard = language_on_this_thread_for_test(language);
            let (ps, _sid) = enhancement_test_session(EnhTestFixture {
                remux: None,
                subtitle_effect: SubtitleEffect::Sidecar,
                ..Default::default()
            });
            let mut s = stream(999, 0, "Arabic", "ara", "");
            s.codec = "srt".into();
            let store = store_with(vec![s]);
            let mut menu = TrackMenuState::new_with_preferences(&ps, store.view(), 1, vec!["ara".into()], false,
                StylePrefs::default(), None, crate::player_hud::classic::ctrl_row_hit_rect());
            focus_id(&mut menu, TrackRow::Style);
            menu.on_ok(store.view());
            let mut judge = |menu: &TrackMenuState| {
                let table = &menu.menu.form().table;
                out.extend(table.menu_cap_failure(&plx_base::fontcov::advances::ShippedMeasure, language.tag()));
                out.extend(table.app_fit_failures(plx_ui::table::MENU_MAX_W, language.tag()));
                out.extend(table.app_fit_failures_hugged(language.tag()));
            };
            judge(&menu);
            focus_id(&mut menu, TrackRow::OpenField(StyleField::Font));
            menu.on_ok(store.view());
            assert!(row_of(&menu, TrackRow::Choice(StyleField::Font, 0)).detail.contains("Arabic"), "{language:?}: on the picker");
            judge(&menu);
            teardown(&ps);
        }
        plx_ui::table::assert_no_fit_failures(&out);
    }

    /// Locks per renderer kind: plain text leaves all three live; an image subtitle dims Size and
    /// Position with the image note; ASS dims them with its own; Color stays live in every case,
    /// and a dimmed row is inert for OK.
    #[test]
    fn size_and_position_lock_by_renderer_kind_and_color_never_does() {
        let _g = plx_base::testlock::serial();
        for (codec, renderer, note) in [
            ("srt", SubRenderer::Text, None),
            ("pgs", SubRenderer::Image, Some(plx_os::i18n::msg::widgets_tracks_style_image_note())),
            ("ass", SubRenderer::Styled, Some(plx_os::i18n::msg::widgets_tracks_style_styled_note())),
        ] {
            let (mut menu, ps, store) = open_with(codec, SubtitleEffect::Sidecar);
            assert_eq!(menu.renderer, renderer, "{codec}");
            focus_id(&mut menu, TrackRow::Style);
            assert_eq!(menu.on_ok(store.view()), TrackOk::Navigated, "{codec}: Style itself is live");
            let locked = renderer != SubRenderer::Text;
            for field in [StyleField::Size, StyleField::Position] {
                assert_eq!(row_of(&menu, TrackRow::OpenField(field)).disabled, locked, "{codec} {field:?}");
            }
            assert!(!row_of(&menu, TrackRow::OpenField(StyleField::Color)).disabled, "{codec}: Color stays live");
            let notes: Vec<_> = menu
                .menu
                .form()
                .table
                .sections
                .iter()
                .flat_map(|s| &s.rows)
                .filter(|r| r.is_note())
                .map(|r| r.label.to_string())
                .collect();
            assert_eq!(notes, note.map(|n| n.to_string()).into_iter().collect::<Vec<_>>(), "{codec}");
            if locked {
                focus_id(&mut menu, TrackRow::OpenField(StyleField::Size));
                assert_eq!(menu.on_ok(store.view()), TrackOk::Inert, "{codec}: a dim Size row opens nothing");
                menu.on_right(&ps, store.view());
                assert_eq!(menu.page_path(), [TrackPage::Style], "{codec}: RIGHT is inert on it too");
            }
            focus_id(&mut menu, TrackRow::OpenField(StyleField::Color));
            assert_eq!(menu.on_ok(store.view()), TrackOk::Navigated, "{codec}: Color opens its picker");
            teardown(&ps);
        }
    }

    /// Style follows Timing's availability: a transcode with no subtitle selected omits both, a
    /// server burn (any `ServerBurn`) keeps both drawn and dim with the reason under Style.
    #[test]
    fn style_follows_timings_availability() {
        let _g = plx_base::testlock::serial();
        let has = |menu: &TrackMenuState, id| menu.menu.form().index_of(&id).is_some();
        // a transcode with no subtitle selected: nothing to offset or style, so neither row
        let (ps, _) = enhancement_test_session(EnhTestFixture { remux: Some(false), ..Default::default() });
        let store = store_with(vec![stream(999, 0, "English", "eng", "")]);
        let menu = TrackMenuState::new(&ps, store.view(), 1, Vec::new());
        assert!(!has(&menu, TrackRow::Timing) && !has(&menu, TrackRow::Style));
        teardown(&ps);
        // direct play: both, live
        let (menu, ps, _store) = open_text();
        assert!(has(&menu, TrackRow::Timing) && has(&menu, TrackRow::Style));
        assert!(!row_of(&menu, TrackRow::Style).disabled);
        teardown(&ps);
    }

    /// **A Color rung the active subtitle cannot take is dimmed with its reason, never unchecked.**
    /// The one media fact (`player::subtitle_takes_colour`, which reads the session: the readout holds the
    /// header's half) decides: plain text and an ASS/SSA track with a
    /// pure-white-primary style take Yellow; an ASS track with none and a picture subtitle do not. Then
    /// the Yellow rung is a disabled row (focusable, inert), the grays stay live (they tint any
    /// renderer), the Style page's note and the picker's own note say why, and a stored Yellow pick stays
    /// the checked rung and the saved preference. No subtitle registry is touched: the fact is a value
    /// of the session.
    #[test]
    fn a_color_the_active_subtitle_cannot_take_is_dimmed_with_its_reason_and_the_stored_pick_stays() {
        use plx_os::i18n::msg;
        let _g = plx_base::testlock::serial();
        let cases: [(&str, Option<bool>, bool, Option<&str>); 4] = [
            ("srt", None, true, None),
            ("ass", Some(true), true, Some(msg::widgets_tracks_style_styled_note())),
            ("ass", Some(false), false, Some(msg::widgets_tracks_style_fixed_note())),
            ("pgs", None, false, Some(msg::widgets_tracks_style_image_note())),
        ];
        for (codec, white_style, takes, note) in cases {
            plx_media::player::restore_subtitle_tone(SubtitleTone::Yellow);
            let (mut menu, ps, store) = open_with_ink(codec, SubtitleEffect::Sidecar, white_style);
            let at = format!("{codec} white_style={white_style:?}");
            assert_eq!(menu.takes_colour, takes, "{at}: the menu reads the media fact");
            let notes = |menu: &TrackMenuState| -> Vec<String> {
                menu.menu.form().table.sections.iter().flat_map(|s| &s.rows).filter(|r| r.is_note()).map(|r| r.label.to_string()).collect()
            };
            focus_id(&mut menu, TrackRow::Style);
            menu.on_ok(store.view());
            assert_eq!(notes(&menu), note.map(str::to_string).into_iter().collect::<Vec<_>>(), "{at}: the Style page's note");
            focus_id(&mut menu, TrackRow::OpenField(StyleField::Color));
            menu.on_ok(store.view());
            assert_eq!(menu.page_path(), [TrackPage::Style, TrackPage::Picker(StyleField::Color)], "{at}");
            assert_eq!(notes(&menu), if takes { vec![] } else { note.map(str::to_string).into_iter().collect() }, "{at}: the picker says why");
            for rung in 0..SubtitleTone::LADDER.len() {
                let tone = SubtitleTone::from_index(rung as u8);
                let row = row_of(&menu, TrackRow::Choice(StyleField::Color, rung));
                let reaches = takes || tone.text_rgb8().is_none();
                assert_eq!(row.disabled, !reaches, "{at}: {tone:?}");
                assert_eq!(row.checked, tone == SubtitleTone::Yellow, "{at}: {tone:?} stays the checked rung when it is the pick");
            }
            if !takes {
                focus_id(&mut menu, TrackRow::Choice(StyleField::Color, SubtitleTone::Yellow.index() as usize));
                assert_eq!(menu.on_ok(store.view()), TrackOk::Inert, "{at}: the dimmed rung opens nothing");
                assert_eq!(plx_media::player::subtitle_tone(), SubtitleTone::Yellow, "{at}: the saved pick is untouched");
            }
            focus_id(&mut menu, TrackRow::Choice(StyleField::Color, SubtitleTone::Silver.index() as usize));
            assert_ne!(menu.on_ok(store.view()), TrackOk::Inert, "{at}: a gray tints every renderer and stays pickable");
            plx_media::player::restore_subtitle_tone(SubtitleTone::White);
            teardown(&ps);
        }
    }

    /// **The dimmed rungs follow the fact live**: an ASS track's header is known only once the demuxer (or
    /// the sidecar fetch) has delivered it, so the Color picker opened before that refreshes IN PLACE
    /// (same page, same focused rung) when the fact arrives in the session's readout, rather than staying
    /// optimistic.
    #[test]
    fn the_color_picker_dims_its_rungs_when_the_headers_fact_arrives_after_it_opened() {
        let _g = plx_base::testlock::serial();
        let (mut menu, mut ps, store) = open_with("ass", SubtitleEffect::Sidecar);
        focus_id(&mut menu, TrackRow::Style);
        menu.on_ok(store.view());
        focus_id(&mut menu, TrackRow::OpenField(StyleField::Color));
        menu.on_ok(store.view());
        let yellow = TrackRow::Choice(StyleField::Color, SubtitleTone::Yellow.index() as usize);
        assert!(!row_of(&menu, yellow).disabled, "no header yet: nothing is dimmed");
        focus_id(&mut menu, yellow);
        ps.step_readout(plx_media::player::readout::ReadoutEvent::SubtitleInk(Some(false)));
        menu.update(0.016, &plx_ui::fixture::FixtureMeasure, &ps, store.view());
        assert_eq!(menu.page_path(), [TrackPage::Style, TrackPage::Picker(StyleField::Color)], "refreshed in place");
        assert!(!menu.takes_colour);
        assert!(row_of(&menu, yellow).disabled, "the header has no white style: Yellow is dimmed");
        assert_eq!(menu.selected_id(), Some(yellow), "on the row the viewer was on");
        teardown(&ps);
    }

    /// **A Style page never outlives what it was built for**: a change of the
    /// page's availability (here the renderer kind) while on a sub-page pops to the root (opener and
    /// scroll restored); an unchanged signature leaves the page alone; on the root any change
    /// refreshes in place.
    #[test]
    fn a_rebuild_signature_mismatch_on_a_sub_page_pops_to_the_root() {
        let _g = plx_base::testlock::serial();
        let (mut menu, ps, store) = open_with("srt", SubtitleEffect::Sidecar);
        focus_id(&mut menu, TrackRow::Style);
        menu.on_ok(store.view());
        menu.update(0.016, &plx_ui::fixture::FixtureMeasure, &ps, store.view());
        assert_eq!(menu.page_path(), [TrackPage::Style], "an unchanged signature leaves the page");

        // the same subtitle, now an image one: the renderer kind moved under the page
        let mut image = stream(999, 0, "English", "eng", "");
        image.codec = "pgs".into();
        let store2 = store_with(vec![image]);
        menu.update(0.016, &plx_ui::fixture::FixtureMeasure, &ps, store2.view());
        assert!(menu.page_path().is_empty(), "popped to the root");
        assert_eq!(menu.renderer, SubRenderer::Image);
        assert_eq!(menu.selected_id(), Some(TrackRow::Style), "on the row that opened it");
        assert_eq!(menu.menu.form().table.title(), None);
        teardown(&ps);
    }

    /// **Only an availability change pops a sub-page.** A subs fingerprint change (a track offered
    /// mid-play) or an enhancement-route change that leaves the renderer and the Style gate alone
    /// refreshes the open Size picker in place: same page, same focused row, new signature stored.
    #[test]
    fn a_signature_change_that_keeps_the_pages_availability_refreshes_in_place() {
        let _g = plx_base::testlock::serial();
        let (mut menu, ps, store) = open_text();
        focus_id(&mut menu, TrackRow::Style);
        menu.on_ok(store.view());
        focus_id(&mut menu, TrackRow::OpenField(StyleField::Size));
        menu.on_ok(store.view());
        let picker = [TrackPage::Style, TrackPage::Picker(StyleField::Size)];
        assert_eq!(menu.page_path(), picker);
        let focused = TrackRow::Choice(StyleField::Size, 0);
        focus_id(&mut menu, focused);
        let before = menu.sub_sig.clone();

        // a second subtitle offered mid-play: the fingerprint moves, the renderer does not
        let store2 = store_with(vec![stream(999, 0, "English", "eng", ""), stream(1000, 1, "French", "fra", "")]);
        menu.update(0.016, &plx_ui::fixture::FixtureMeasure, &ps, store2.view());
        assert_ne!(menu.sub_sig, before, "the new fingerprint is stored");
        assert_eq!(menu.page_path(), picker, "the picker stays");
        assert_eq!(menu.selected_id(), Some(focused), "on the row the viewer was on");
        teardown(&ps);

        // the enhancement's subtitle effect moves (an embedded track is now the one on screen), still no own burn
        let (mut menu, ps, store) = open_text();
        focus_id(&mut menu, TrackRow::Style);
        menu.on_ok(store.view());
        focus_id(&mut menu, TrackRow::OpenField(StyleField::Size));
        menu.on_ok(store.view());
        focus_id(&mut menu, focused);
        let before = menu.sub_sig.clone();
        teardown(&ps);
        let (ps2, _sid) = enhancement_test_session(EnhTestFixture {
            remux: None,
            subtitle_effect: SubtitleEffect::Embedded,
            ..Default::default()
        });
        menu.update(0.016, &plx_ui::fixture::FixtureMeasure, &ps2, store.view());
        assert_ne!(menu.sub_sig, before, "the enhancement route is part of the signature");
        assert_eq!(menu.page_path(), picker, "the picker stays");
        assert_eq!(menu.selected_id(), Some(focused));
        teardown(&ps2);
    }

    /// **Every Style surface fits the panel in every shipped language**: the Subtitles root with
    /// its Style row, the Style page under each renderer kind (Size and Position dim with their
    /// notes), and each picker page, judged by the same gates as the rest of the menu.
    #[test]
    fn every_style_page_fits_the_panel_in_every_language() {
        use plx_os::i18n::{language_on_this_thread_for_test};
        let mut out = Vec::new();
        for language in plx_os::i18n::SHIPPED {
            let _g = plx_base::testlock::serial();
            let _guard = language_on_this_thread_for_test(language);
            for codec in ["srt", "pgs", "ass"] {
                let (mut menu, ps, store) = open_with(codec, SubtitleEffect::Sidecar);
                let mut judge = |menu: &TrackMenuState| {
                    out.extend(menu.menu.form().table.menu_cap_failure(&plx_base::fontcov::advances::ShippedMeasure, language.tag()));
                    out.extend(menu.menu.form().table.app_fit_failures(plx_ui::table::MENU_MAX_W, language.tag()));
                    out.extend(menu.menu.form().table.app_fit_failures_hugged(language.tag()));
                };
                judge(&menu);
                menu.push(TrackPage::Style);
                judge(&menu);
                for field in StyleField::ALL {
                    menu.push(TrackPage::Picker(field));
                    judge(&menu);
                    assert!(menu.pop(&ps, store.view()));
                }
                teardown(&ps);
            }
        }
        plx_ui::table::assert_no_fit_failures(&out);
    }

    /// **The locked-renderer notes wrap to two lines at the player-menu floor (three in Spanish).** A Style page is a few
    /// short rows; without [`theme::layout::PLAYER_MENU_MIN_W`] it shrank to its labels and the
    /// note wrapped to three lines in a sliver.
    #[test]
    fn the_style_note_fits_two_lines_at_the_player_menu_floor() {
        use plx_os::i18n::{language_on_this_thread_for_test, Preference};
        let measure = plx_base::fontcov::advances::ShippedMeasure;
        for language in plx_os::i18n::SHIPPED {
            let _g = plx_base::testlock::serial();
            let _guard = language_on_this_thread_for_test(language);
            // the picture note, the styled note (white follows the pick) and the styled-with-no-white note,
            // each on the Style page and (the dimmed Yellow rung's reason) on the Color picker
            for (codec, white_style) in [("pgs", None), ("ass", None), ("ass", Some(false))] {
                for picker in [false, true] {
                    let (mut menu, ps, _store) = open_with_ink(codec, SubtitleEffect::Sidecar, white_style);
                    menu.push(TrackPage::Style);
                    if picker {
                        menu.push(TrackPage::Picker(StyleField::Color));
                    }
                    let w = menu.menu.form().table.menu_panel_width(&measure);
                    assert!(w >= theme::layout::PLAYER_MENU_MIN_W, "{language:?}: the page is not a sliver ({w})");
                    menu.menu.form().table.fit_notes(w, &measure);
                    let lines = menu.menu.form().table.sections.iter().flat_map(|s| &s.rows)
                        .filter(|r| r.is_note()).map(|r| r.note_lines.get()).max();
                    // the picker carries a note only when its rungs are dimmed
                    assert_eq!(lines.is_some(), !picker || !menu.takes_colour, "{language:?} {codec} picker={picker}");
                    let lines = lines.unwrap_or(0);
                    // Spanish's longer wording needs ~520px for two lines; at the 440 floor it takes three
                    // (measured), English and Belarusian take two
                    let allowed = if language == Preference::Es { 3 } else { 2 };
                    assert!(lines <= allowed, "{language:?} {codec} {white_style:?} picker={picker}: the note takes {lines} lines at {w}px");
                    teardown(&ps);
                }
            }
        }
    }

    /// The title band is a pointer-only stop: its key is recognised, no row owns it.
    #[test]
    fn the_title_key_is_the_bands_and_no_rows() {
        let _g = plx_base::testlock::serial();
        let (mut menu, ps, store) = open_text();
        focus_id(&mut menu, TrackRow::Style);
        menu.on_ok(store.view());
        assert!(page_stack::is_title_key(page_stack::TITLE_KEY));
        assert!(menu.keys().iter().all(|k| !page_stack::is_title_key(*k)));
        teardown(&ps);
    }

    /// The replay canon carries the tab, the page path, each opener and the selected key: two
    /// states that differ in any of them hash apart.
    #[test]
    fn the_canon_tells_pages_openers_and_selections_apart() {
        let _g = plx_base::testlock::serial();
        let hash = |menu: &TrackMenuState| {
            let mut c = Canon::new();
            menu.canon(&mut c);
            c.finish()
        };
        let (mut menu, ps, store) = open_text();
        focus_id(&mut menu, TrackRow::Style);
        let root = hash(&menu);
        menu.on_ok(store.view());
        let style = hash(&menu);
        focus_id(&mut menu, TrackRow::OpenField(StyleField::Color));
        let style_color = hash(&menu);
        menu.on_ok(store.view());
        let picker = hash(&menu);
        let all = [root, style, style_color, picker];
        for (i, a) in all.iter().enumerate() {
            for b in &all[i + 1..] {
                assert_ne!(a, b);
            }
        }
        menu.on_left(&ps, store.view());
        assert_eq!(hash(&menu), style_color, "a pop returns to the recorded state");
        teardown(&ps);
    }
}

/// **The Other languages page and the language pages** (`docs/player-submenus.md`, PR 3).
#[cfg(test)]
mod language_page_tests {
    use super::tests::{store_with, stream};
    use super::*;
    use plx_media::route::reset_player_control_for_test;

    fn teardown(ps: &plx_media::route::PlaybackSession) {
        reset_player_control_for_test(ps);
        plx_plex::plex::reset_servers_for_test();
    }

    fn pgs(mut s: metadata::Stream) -> metadata::Stream {
        s.codec = "pgs".into();
        s
    }

    /// English is "yours" (index 0, a root row); Dutch (PGS) and German are single-track others;
    /// French has a full, an SDH and a forced PGS track.
    fn subs() -> Vec<metadata::Stream> {
        vec![
            stream(10, 0, "English", "eng", ""),
            stream(11, 1, "French", "fra", ""),
            stream(12, 2, "French", "fra", "SDH"),
            pgs(stream(13, 3, "French", "fra", "Forced")),
            stream(14, 4, "German", "deu", ""),
            pgs(stream(15, 5, "Dutch", "nld", "")),
        ]
    }

    /// [`subs`] plus Italian: a text full track and a VobSub SDH one (`dvd_subtitle` is Plex's
    /// own name for it), the long raw codec the badge must shorten.
    fn subs_with_vobsub() -> Vec<metadata::Stream> {
        let mut v = subs();
        v.push(stream(16, 6, "Italian", "ita", "Netflix"));
        let mut sdh = stream(17, 7, "Italian", "ita", "Netflix");
        sdh.codec = "dvd_subtitle".into();
        sdh.sdh = true;
        v.push(sdh);
        v
    }

    fn open(subs: Vec<metadata::Stream>) -> (TrackMenuState, plx_media::route::PlaybackSession, plx_data::stores::metadata::MetadataStore) {
        let _ = plx_media::player::sidecar::reset();
        let ps = plx_media::route::PlaybackSession::IDLE;
        let store = store_with(subs);
        let menu = TrackMenuState::new(&ps, store.view(), 1, vec!["eng".into()]);
        (menu, ps, store)
    }

    fn focus_id(menu: &mut TrackMenuState, id: TrackRow) {
        let i = menu.menu.form().index_of(&id).unwrap_or_else(|| panic!("{id:?} is not on this page"));
        menu.focus_row(i as c_int);
        assert_eq!(menu.selected_id(), Some(id));
    }

    fn row_of(menu: &TrackMenuState, id: TrackRow) -> &Row {
        let i = menu.menu.form().index_of(&id).unwrap_or_else(|| panic!("{id:?} is not on this page"));
        menu.menu.form().table.sections.iter().flat_map(|s| &s.rows).nth(i).unwrap()
    }

    /// OK on the root's Other languages row opens the page A-Z (a single-track language is a pick
    /// row, French a drill-in reading its track count); OK on French opens its page, ranked; LEFT
    /// pops each back onto the row that opened it, by id, and the title follows the page.
    #[test]
    fn push_and_pop_walk_root_other_languages_and_a_language() {
        let _g = plx_base::testlock::serial();
        let (mut menu, ps, store) = open(subs());
        assert_eq!(menu.ids()[..4], [TrackRow::SubOff, TrackRow::SubForcedOnly, TrackRow::Sub(0), TrackRow::OpenOther]);
        assert_eq!(row_of(&menu, TrackRow::OpenOther).value.as_deref(), Some("3"), "Dutch, French, German");

        focus_id(&mut menu, TrackRow::OpenOther);
        assert_eq!(menu.on_ok(store.view()), TrackOk::Navigated);
        assert_eq!(menu.page_path(), [TrackPage::OtherLanguages]);
        assert_eq!(menu.menu.form().table.title(), Some("Other languages"));
        assert_eq!(
            menu.ids(),
            [TrackRow::Sub(5), TrackRow::OpenLang(LangId { stream: 11, slot: 1 }), TrackRow::Sub(4)],
            "Dutch, French, German"
        );
        assert_eq!(menu.selected_id(), Some(TrackRow::Sub(5)), "nothing checked: the first row");
        assert_eq!(row_of(&menu, TrackRow::OpenLang(LangId { stream: 11, slot: 1 })).value.as_deref(), Some("3 tracks"));

        focus_id(&mut menu, TrackRow::OpenLang(LangId { stream: 11, slot: 1 }));
        assert_eq!(menu.on_ok(store.view()), TrackOk::Navigated);
        assert_eq!(menu.page_path(), [TrackPage::OtherLanguages, TrackPage::Language(11)]);
        assert_eq!(menu.menu.form().table.title(), Some("French"));
        assert_eq!(
            menu.ids(),
            [TrackRow::Sub(1), TrackRow::Sub(2), TrackRow::Sub(3)],
            "full, SDH, forced"
        );

        assert!(menu.pop(&ps, store.view()));
        assert_eq!(menu.selected_id(), Some(TrackRow::OpenLang(LangId { stream: 11, slot: 1 })), "the opener, by id");
        assert_eq!(menu.menu.form().table.title(), Some("Other languages"));
        assert!(menu.pop(&ps, store.view()));
        assert_eq!(menu.selected_id(), Some(TrackRow::OpenOther), "the root's row");
        assert_eq!(menu.menu.form().table.title(), None);
        teardown(&ps);
    }

    /// RIGHT on a drill-in enters it like OK; LEFT on a page pops, never switches tab.
    #[test]
    fn right_enters_a_language_and_left_leaves_it() {
        let _g = plx_base::testlock::serial();
        let (mut menu, ps, store) = open(subs());
        focus_id(&mut menu, TrackRow::OpenOther);
        menu.on_right(&ps, store.view());
        focus_id(&mut menu, TrackRow::OpenLang(LangId { stream: 11, slot: 1 }));
        menu.on_right(&ps, store.view());
        assert_eq!(menu.page_path(), [TrackPage::OtherLanguages, TrackPage::Language(11)]);
        menu.on_left(&ps, store.view());
        menu.on_left(&ps, store.view());
        assert!(menu.page_path().is_empty());
        assert_eq!(menu.tab, 1, "still the Subtitles tab");
        teardown(&ps);
    }

    /// **Only image subtitles carry a format badge**: PGS shows one, a text track (SRT) none — on
    /// the Other languages page and on a language page alike.
    #[test]
    fn the_format_badge_is_only_on_image_subtitles() {
        let _g = plx_base::testlock::serial();
        let (mut menu, ps, _store) = open(subs_with_vobsub());
        menu.push(TrackPage::OtherLanguages);
        let badges = |m: &TrackMenuState, id| row_of(m, id).badges.iter().map(|b| b.text().to_string()).collect::<Vec<_>>();
        assert_eq!(badges(&menu, TrackRow::Sub(5)), ["PGS"], "Dutch is an image subtitle");
        assert!(badges(&menu, TrackRow::Sub(4)).is_empty(), "German SRT shows no format");
        assert!(badges(&menu, TrackRow::OpenLang(LangId { stream: 11, slot: 1 })).is_empty(), "a drill-in is not a track");
        menu.push(TrackPage::Language(11));
        assert!(badges(&menu, TrackRow::Sub(1)).is_empty(), "French full is SRT");
        assert!(badges(&menu, TrackRow::Sub(2)).is_empty(), "the SDH chip would only repeat its label");
        assert_eq!(row_of(&menu, TrackRow::Sub(2)).label, "SDH");
        assert_eq!(badges(&menu, TrackRow::Sub(3)), ["PGS"], "a forced image track still shows its format");
        assert_eq!(row_of(&menu, TrackRow::Sub(3)).label, "Forced");
        // a VobSub SDH track: its raw codec ("dvd_subtitle") shows as the short name, after the kind
        menu.push(TrackPage::Language(16));
        assert!(badges(&menu, TrackRow::Sub(6)).is_empty(), "Italian text shows no format");
        assert_eq!(badges(&menu, TrackRow::Sub(7)), ["SDH", "VOBSUB"]);
        // a row whose only badge could be the codec: the same French forced track, unlabelled
        let (mut menu2, ps2, _s2) = open(vec![
            stream(1, 0, "French", "fra", ""),
            pgs(stream(2, 1, "French", "fra", "")),
        ]);
        menu2.push(TrackPage::OtherLanguages);
        menu2.push(TrackPage::Language(1));
        assert!(badges(&menu2, TrackRow::Sub(0)).is_empty());
        assert_eq!(badges(&menu2, TrackRow::Sub(1)), ["PGS"]);
        teardown(&ps);
        teardown(&ps2);
    }

    /// **Initial focus**: Other languages opens on the checked row (the language's drill-in when
    /// the active track is inside one), a language page on its active variant, else on its first.
    #[test]
    fn a_page_opens_on_the_active_track_when_it_is_inside() {
        let _g = plx_base::testlock::serial();
        let (mut menu, ps, store) = open(subs());
        menu.active_sub = 2; // French SDH
        menu.rebuild(&ps, store.view(), 1);
        assert!(row_of(&menu, TrackRow::OpenOther).checked, "the active track lives behind it");
        assert_eq!(row_of(&menu, TrackRow::OpenOther).value.as_deref(), Some("French"));
        focus_id(&mut menu, TrackRow::OpenOther);
        menu.on_ok(store.view());
        assert_eq!(menu.selected_id(), Some(TrackRow::OpenLang(LangId { stream: 11, slot: 1 })), "the language holding the active track");
        let french = row_of(&menu, TrackRow::OpenLang(LangId { stream: 11, slot: 1 }));
        assert!(french.checked);
        assert_eq!(french.value.as_deref(), Some("SDH"), "reads the active variant");
        menu.on_ok(store.view());
        assert_eq!(menu.selected_id(), Some(TrackRow::Sub(2)), "the active variant");
        assert!(row_of(&menu, TrackRow::Sub(2)).checked);

        // a single-track active language: its pick row on Other languages
        let (mut menu, ps2, store) = open(subs());
        menu.active_sub = 4; // German
        menu.rebuild(&ps2, store.view(), 1);
        focus_id(&mut menu, TrackRow::OpenOther);
        menu.on_ok(store.view());
        assert_eq!(menu.selected_id(), Some(TrackRow::Sub(4)));

        // the active track is NOT in the language: its first track
        let (mut menu, ps3, store) = open(subs());
        menu.active_sub = 0; // English, on the root
        menu.push(TrackPage::OtherLanguages);
        menu.push(TrackPage::Language(11));
        assert_eq!(menu.selected_id(), Some(TrackRow::Sub(1)));
        teardown(&ps);
        teardown(&ps2);
        teardown(&ps3);
        let _ = store;
    }

    /// A pick on a language page commits like a root pick does and dismisses the panel.
    #[test]
    fn a_pick_on_a_language_page_commits_and_dismisses() {
        let _g = plx_base::testlock::serial();
        let (mut menu, ps, store) = open(subs());
        menu.push(TrackPage::OtherLanguages);
        menu.push(TrackPage::Language(11));
        focus_id(&mut menu, TrackRow::Sub(2));
        match menu.on_ok(store.view()) {
            TrackOk::Commit { commit: TrackCommit::Subtitle { stream_id, .. }, keep_open } => {
                assert_eq!(stream_id, 12);
                assert!(!keep_open, "a track pick at any depth dismisses");
            }
            other => panic!("expected a subtitle commit, got {other:?}"),
        }
        assert_eq!(menu.active_sub, 2);
        teardown(&ps);
    }

    /// French as sidecars the client can draw only while each has a `key`: an empty one is not
    /// offered on this route, which is how a language leaves the offered list under a fixed item.
    fn sidecar_french(keys: [&str; 3]) -> Vec<metadata::Stream> {
        let mut v = subs();
        for (n, key) in keys.iter().enumerate() {
            v[1 + n].external = true;
            v[1 + n].codec = "srt".into();
            v[1 + n].key = key.to_string();
        }
        v
    }

    /// **A language page never outlives its language**: the live offered list loses French while
    /// its page is open, so the stack pops to the root (opener and root restored by id). A change
    /// that leaves the language offered (one of its tracks going away) refreshes the page in place
    /// and keeps the viewer's row.
    #[test]
    fn a_vanished_language_pops_to_the_root_and_a_changed_one_refreshes_in_place() {
        let _g = plx_base::testlock::serial();
        let store = store_with(sidecar_french(["/a.srt", "/b.srt", "/c.srt"]));
        let _ = plx_media::player::sidecar::reset();
        let ps = plx_media::route::PlaybackSession::IDLE;
        let mut menu = TrackMenuState::new(&ps, store.view(), 1, vec!["eng".into()]);
        focus_id(&mut menu, TrackRow::OpenOther);
        menu.on_ok(store.view());
        focus_id(&mut menu, TrackRow::OpenLang(LangId { stream: 11, slot: 1 }));
        menu.on_ok(store.view());
        assert_eq!(menu.ids().len(), 3);
        focus_id(&mut menu, TrackRow::Sub(2));
        let measure = plx_ui::fixture::FixtureMeasure;
        menu.update(0.016, &measure, &ps, store.view());
        assert_eq!(menu.page_path(), [TrackPage::OtherLanguages, TrackPage::Language(11)], "an unchanged signature leaves it");

        // one French sidecar is no longer offered: still a page, refreshed in place
        let store2 = store_with(sidecar_french(["/a.srt", "/b.srt", ""]));
        menu.update(0.016, &measure, &ps, store2.view());
        assert_eq!(menu.page_path(), [TrackPage::OtherLanguages, TrackPage::Language(11)], "French is still offered");
        assert_eq!(menu.selected_id(), Some(TrackRow::Sub(2)), "on the row the viewer was on");
        assert_eq!(menu.ids().len(), 2, "the departed track left the page");

        // none of French is offered: its page cannot be listed any more
        let store3 = store_with(sidecar_french(["", "", ""]));
        menu.update(0.016, &measure, &ps, store3.view());
        assert!(menu.page_path().is_empty(), "popped to the root");
        assert_eq!(menu.selected_id(), Some(TrackRow::OpenOther), "on the row that opened the stack");
        assert_eq!(menu.menu.form().table.title(), None);
        teardown(&ps);
    }

    /// With no language left to list, an open Other languages page pops too.
    #[test]
    fn the_other_languages_page_pops_when_nothing_is_left_to_list() {
        let _g = plx_base::testlock::serial();
        let (mut menu, ps, store) = open(subs());
        focus_id(&mut menu, TrackRow::OpenOther);
        menu.on_ok(store.view());
        let store2 = store_with(vec![stream(10, 0, "English", "eng", "")]);
        menu.update(0.016, &plx_ui::fixture::FixtureMeasure, &ps, store2.view());
        assert!(menu.page_path().is_empty());
        assert!(menu.menu.form().index_of(&TrackRow::OpenOther).is_none(), "and the root no longer offers it");
        teardown(&ps);
    }

    /// Open the Other languages page, then `name`'s drill-in, the way a viewer's keys would.
    fn open_language_named(menu: &mut TrackMenuState, store: &plx_data::stores::metadata::MetadataStore, name: &str) {
        focus_id(menu, TrackRow::OpenOther);
        assert_eq!(menu.on_ok(store.view()), TrackOk::Navigated);
        let at = (0..menu.menu.form().table.n_rows().max(0) as usize)
            .find(|&i| {
                matches!(menu.menu.form().id_at(i), Some(TrackRow::OpenLang(_)))
                    && menu.menu.form().table.sections.iter().flat_map(|s| &s.rows).nth(i).is_some_and(|r| r.label == name)
            })
            .unwrap_or_else(|| panic!("{name} has no drill-in on the Other languages page"));
        menu.focus_row(at as c_int);
        assert_eq!(menu.on_ok(store.view()), TrackOk::Navigated);
    }

    /// **Finding 1: the harness can pick a subtitle that sits behind Other languages.** An item
    /// whose subs are all non-"yours" has no root track row at all; `track:N` still resolves, and
    /// commits by the track's own id.
    #[test]
    fn the_harness_picks_a_subtitle_behind_other_languages() {
        let _g = plx_base::testlock::serial();
        let (mut menu, ps, store) = open(vec![stream(21, 0, "German", "deu", ""), stream(22, 1, "Dutch", "nld", "")]);
        // page order: Dutch (A-Z) is the first Other-languages row, German the second
        let i = menu.sub_track_for_target("track:0").expect("track:0 resolves behind Other languages");
        assert_eq!(i, 1, "track N follows page order, root tracks first");
        match menu.commit_sub_track(i, store.view()) {
            TrackOk::Commit { commit: TrackCommit::Subtitle { stream_id, .. }, .. } => assert_eq!(stream_id, 22),
            other => panic!("expected a subtitle commit, got {other:?}"),
        }
        assert_eq!(menu.active_sub, 1);
        assert_eq!(menu.sub_track_for_target("track:1"), Some(0));
        assert_eq!(menu.sub_track_for_target("track:2"), None);
        teardown(&ps);
    }

    /// `track:N` counts root tracks first, then Other languages in page order, expanding a
    /// multi-track language's own ranked page.
    #[test]
    fn the_harness_track_order_is_root_then_other_pages_expanded() {
        let _g = plx_base::testlock::serial();
        let (menu, ps, _store) = open(subs());
        // root: English(0); Other A-Z: Dutch(5), French full/SDH/forced (1,2,3), German(4)
        let order: Vec<_> = (0..7).map(|n| menu.sub_track_for_target(&format!("track:{n}"))).collect();
        assert_eq!(order, [Some(0), Some(5), Some(1), Some(2), Some(3), Some(4), None]);
        teardown(&ps);
    }

    /// **Finding 2: the menu opens on Other languages when the active track is behind it** — a
    /// codeless or unrecognised-language subtitle is never "yours", so its own row is not on the
    /// root.
    #[test]
    fn opening_with_the_active_track_behind_other_languages_focuses_that_row() {
        let _g = plx_base::testlock::serial();
        let (mut menu, ps, store) = open(vec![stream(10, 0, "English", "eng", ""), stream(11, 1, "Unknown", "", "")]);
        menu.active_sub = 1;
        menu.rebuild(&ps, store.view(), 1);
        assert_eq!(menu.selected_id(), Some(TrackRow::OpenOther));
        teardown(&ps);
    }

    /// The same landing on the live poll's fallback, when the viewer's own row left the root.
    #[test]
    fn the_poll_fallback_lands_on_other_languages_when_the_active_track_is_behind_it() {
        use plx_media::route::{enhancement_test_session, EnhTestFixture, SubtitleEffect};
        let _g = plx_base::testlock::serial();
        let _ = plx_media::player::sidecar::reset();
        // cur_sub_sid is 999: no such stream yet
        let (ps, _sid) = enhancement_test_session(EnhTestFixture { subtitle_effect: SubtitleEffect::Embedded, ..Default::default() });
        let yours = vec!["eng".into(), "spa".into(), "fra".into()];
        let store = store_with(vec![
            stream(10, 0, "English", "eng", ""),
            stream(11, 1, "Spanish", "spa", ""),
            stream(12, 2, "French", "fra", ""),
        ]);
        let mut menu = TrackMenuState::new(&ps, store.view(), 1, yours);
        focus_id(&mut menu, TrackRow::Sub(2));
        // the three languages leave, and the playing subtitle (999) is a codeless track
        let store2 = store_with(vec![stream(999, 0, "Unknown", "", "")]);
        menu.update(0.016, &plx_ui::fixture::FixtureMeasure, &ps, store2.view());
        assert_eq!(menu.active_sub, 0);
        assert_eq!(menu.selected_id(), Some(TrackRow::OpenOther), "the viewer's row is gone: the checked row, which is Other languages");
        teardown(&ps);
    }

    /// **Finding 3: a language page is its language, not a list position.** Two earlier tracks
    /// leave while French's page is open and Dutch now starts where French used to; the page must
    /// stay French (it must never show Dutch under a French stack).
    #[test]
    fn a_language_page_survives_earlier_tracks_leaving() {
        let _g = plx_base::testlock::serial();
        let before = vec![
            stream(10, 0, "English", "eng", ""),
            stream(11, 1, "German", "deu", ""),
            stream(12, 2, "French", "fra", ""),
            stream(13, 3, "French", "fra", "SDH"),
            stream(14, 4, "Dutch", "nld", ""),
            stream(15, 5, "Dutch", "nld", "SDH"),
        ];
        let (mut menu, ps, store) = open(before);
        open_language_named(&mut menu, &store, "French");
        assert_eq!(menu.menu.form().table.title(), Some("French"));
        let after = store_with(vec![
            stream(12, 0, "French", "fra", ""),
            stream(13, 1, "French", "fra", "SDH"),
            stream(14, 2, "Dutch", "nld", ""),
            stream(15, 3, "Dutch", "nld", "SDH"),
        ]);
        menu.update(0.016, &plx_ui::fixture::FixtureMeasure, &ps, after.view());
        if !menu.page_path().is_empty() {
            assert_eq!(menu.menu.form().table.title(), Some("French"), "a page stays its language");
            assert_eq!(menu.ids(), [TrackRow::Sub(0), TrackRow::Sub(1)], "and lists its tracks");
        }
        teardown(&ps);
    }

    /// If the page's language is gone altogether the page pops to the root.
    #[test]
    fn a_language_page_pops_when_its_language_is_gone_whatever_the_indices() {
        let _g = plx_base::testlock::serial();
        let (mut menu, ps, store) = open(subs());
        open_language_named(&mut menu, &store, "French");
        let after = store_with(vec![
            stream(10, 0, "English", "eng", ""),
            stream(14, 1, "German", "deu", ""),
            pgs(stream(15, 2, "Dutch", "nld", "")),
            stream(16, 3, "Dutch", "nld", "SDH"),
        ]);
        menu.update(0.016, &plx_ui::fixture::FixtureMeasure, &ps, after.view());
        assert!(menu.page_path().is_empty(), "French is gone: popped to the root");
        teardown(&ps);
    }

    /// **Finding 4, shrink**: French drops to one offered track while its page is open. The page
    /// stays (a language page lists whatever its language still offers), and a pop returns to the
    /// Other languages page on French's now-direct row.
    #[test]
    fn a_language_page_that_drops_to_one_track_stays_and_pops_onto_the_single_row() {
        let _g = plx_base::testlock::serial();
        let store = store_with(sidecar_french(["/a.srt", "/b.srt", "/c.srt"]));
        let _ = plx_media::player::sidecar::reset();
        let ps = plx_media::route::PlaybackSession::IDLE;
        let mut menu = TrackMenuState::new(&ps, store.view(), 1, vec!["eng".into()]);
        open_language_named(&mut menu, &store, "French");
        let store2 = store_with(sidecar_french(["/a.srt", "", ""]));
        menu.update(0.016, &plx_ui::fixture::FixtureMeasure, &ps, store2.view());
        assert_eq!(menu.page_path().len(), 2, "the page stays open at one track");
        assert_eq!(menu.menu.form().table.title(), Some("French"));
        assert_eq!(menu.ids(), [TrackRow::Sub(1)]);
        assert!(menu.pop(&ps, store2.view()));
        assert_eq!(menu.page_path(), [TrackPage::OtherLanguages]);
        assert_eq!(menu.selected_id(), Some(TrackRow::Sub(1)), "French is a direct row now");
        teardown(&ps);
    }

    /// **Finding 4, grow**: French is a single direct row on the Other languages page and gains
    /// tracks while the viewer sits on it; focus follows it to its drill-in.
    #[test]
    fn a_single_track_language_that_grows_keeps_the_focus_on_its_new_row() {
        let _g = plx_base::testlock::serial();
        let store = store_with(sidecar_french(["/a.srt", "", ""]));
        let _ = plx_media::player::sidecar::reset();
        let ps = plx_media::route::PlaybackSession::IDLE;
        let mut menu = TrackMenuState::new(&ps, store.view(), 1, vec!["eng".into()]);
        focus_id(&mut menu, TrackRow::OpenOther);
        menu.on_ok(store.view());
        focus_id(&mut menu, TrackRow::Sub(1));
        let store2 = store_with(sidecar_french(["/a.srt", "/b.srt", "/c.srt"]));
        menu.update(0.016, &plx_ui::fixture::FixtureMeasure, &ps, store2.view());
        assert_eq!(menu.page_path(), [TrackPage::OtherLanguages]);
        let french = menu.ids().into_iter().find(|id| matches!(id, TrackRow::OpenLang(_)));
        assert!(french.is_some(), "French is a drill-in now");
        assert_eq!(menu.selected_id(), french, "French, in its new shape");
        teardown(&ps);
    }

    /// The canon tells the three new pages and their openers apart.
    #[test]
    fn the_canon_tells_the_language_pages_apart() {
        let _g = plx_base::testlock::serial();
        let hash = |menu: &TrackMenuState| {
            let mut c = Canon::new();
            menu.canon(&mut c);
            c.finish()
        };
        let (mut menu, ps, store) = open(subs());
        focus_id(&mut menu, TrackRow::OpenOther);
        let root = hash(&menu);
        menu.on_ok(store.view());
        let other = hash(&menu);
        focus_id(&mut menu, TrackRow::OpenLang(LangId { stream: 11, slot: 1 }));
        let other_french = hash(&menu);
        menu.on_ok(store.view());
        let french = hash(&menu);
        let all = [root, other, other_french, french];
        for (i, a) in all.iter().enumerate() {
            for b in &all[i + 1..] {
                assert_ne!(a, b);
            }
        }
        teardown(&ps);
    }

    /// **Every new page fits the panel in every shipped language**: the root with its Other
    /// languages row (also while the active track lives behind it), the page, and a language page,
    /// judged by the same gates as the rest of the menu.
    #[test]
    fn the_language_pages_fit_the_panel_in_every_language() {
        use plx_os::i18n::{language_on_this_thread_for_test};
        let mut out = Vec::new();
        for language in plx_os::i18n::SHIPPED {
            let _g = plx_base::testlock::serial();
            let _guard = language_on_this_thread_for_test(language);
            let (mut menu, ps, store) = open(subs_with_vobsub());
            let judge = |menu: &TrackMenuState, out: &mut Vec<_>| {
                out.extend(menu.menu.form().table.menu_cap_failure(&plx_base::fontcov::advances::ShippedMeasure, language.tag()));
                out.extend(menu.menu.form().table.app_fit_failures(plx_ui::table::MENU_MAX_W, language.tag()));
                out.extend(menu.menu.form().table.app_fit_failures_hugged(language.tag()));
            };
            judge(&menu, &mut out);
            for active in [-1, 2] {
                menu.active_sub = active;
                menu.rebuild(&ps, store.view(), 1);
                judge(&menu, &mut out);
                menu.push(TrackPage::OtherLanguages);
                judge(&menu, &mut out);
                menu.push(TrackPage::Language(11));
                judge(&menu, &mut out);
                menu.pop(&ps, store.view());
                menu.push(TrackPage::Language(16)); // the VobSub + SDH row
                judge(&menu, &mut out);
            }
            teardown(&ps);
        }
        plx_ui::table::assert_no_fit_failures(&out);
    }
}

/// **The panel's resize and page slide** (`ui::panel_motion`, `docs/player-submenus.md`,
/// "Animation"): running vs resting, an interrupted transition, the layout the card lands on, and
/// the Audio/Subtitles tab switch.
#[cfg(test)]
mod motion_tests {
    use super::tests::{store_with, stream};
    use super::*;
    use plx_base::fontcov::advances::ShippedMeasure;
    use plx_media::route::reset_player_control_for_test;

    const DT: f32 = 1.0 / 60.0;

    fn teardown(ps: &plx_media::route::PlaybackSession) {
        reset_player_control_for_test(ps);
        plx_plex::plex::reset_servers_for_test();
    }

    fn subs() -> Vec<metadata::Stream> {
        vec![
            stream(10, 0, "English", "eng", ""),
            stream(11, 1, "French", "fra", ""),
            stream(12, 2, "French", "fra", "SDH"),
            stream(14, 4, "German", "deu", ""),
        ]
    }

    fn open() -> (TrackMenuState, plx_media::route::PlaybackSession, plx_data::stores::metadata::MetadataStore) {
        let _ = plx_media::player::sidecar::reset();
        let ps = plx_media::route::PlaybackSession::IDLE;
        let store = store_with(subs());
        let mut menu = TrackMenuState::new(&ps, store.view(), 1, vec!["eng".into()]);
        // the first update places the card AT its layout: the open is the appear animation's
        frame(&mut menu, &ps, &store);
        assert!(!menu.menu.pointer_held(), "a freshly opened panel is at rest");
        (menu, ps, store)
    }

    /// One loop frame, as the dispatcher runs it: forget last frame's motion, then update. Returns
    /// whether a spring moved (what keeps the present gate awake).
    fn frame(menu: &mut TrackMenuState, ps: &plx_media::route::PlaybackSession, store: &plx_data::stores::metadata::MetadataStore) -> bool {
        plx_machine::motion::report::frame_begin(DT);
        menu.update(DT, &ShippedMeasure, ps, store.view());
        plx_machine::motion::report::present_moving()
    }

    fn run(menu: &mut TrackMenuState, ps: &plx_media::route::PlaybackSession, store: &plx_data::stores::metadata::MetadataStore, n: usize) {
        for _ in 0..n {
            frame(menu, ps, store);
        }
    }

    fn shown(menu: &TrackMenuState) -> Rect {
        menu.menu.shown_rect(&ShippedMeasure)
    }

    fn natural(menu: &TrackMenuState) -> Rect {
        menu.menu.panel_rect(&ShippedMeasure)
    }

    fn push_style(menu: &mut TrackMenuState, store: &plx_data::stores::metadata::MetadataStore) {
        let i = menu.menu.form().index_of(&TrackRow::Style).expect("Style row");
        menu.focus_row(i as c_int);
        assert_eq!(menu.on_ok(store.view()), TrackOk::Navigated);
    }

    /// **A push animates, reports motion each frame it runs and stops asking for frames at rest.**
    #[test]
    fn a_push_is_animating_then_asks_for_no_more_frames_at_rest() {
        let _g = plx_base::testlock::serial();
        let (mut menu, ps, store) = open();
        let root = natural(&menu);
        push_style(&mut menu, &store);
        assert!(menu.menu.pointer_held(), "the page slide is running the moment the page is pushed");
        assert!(frame(&mut menu, &ps, &store), "a running transition keeps the present gate awake");
        assert!(menu.menu.motion().sliding());
        assert_ne!(shown(&menu), natural(&menu), "the card is between the two layouts");
        assert_ne!(natural(&menu), root, "the Style page has its own layout");

        let mut frames_moving = 1;
        while frame(&mut menu, &ps, &store) {
            frames_moving += 1;
            assert!(frames_moving < 240, "the transition never settles");
        }
        assert!((6..120).contains(&frames_moving), "a transition spans a handful of frames, not {frames_moving}");
        assert!(!menu.menu.pointer_held());
        assert!(!menu.menu.motion().sliding());
        assert_eq!(shown(&menu), natural(&menu), "the card lands EXACTLY on the layout");
        // idle is truly idle: a settled panel steps without a single frame requested
        for _ in 0..30 {
            assert!(!frame(&mut menu, &ps, &store), "a settled panel must not ask for frames");
        }
        teardown(&ps);
    }

    /// **A push then a pop mid-slide reverses from where it is and settles on the root.** The
    /// page that was arriving becomes the one returned to, carrying its own alpha, and the page
    /// that was live leaves from its own: no layer's alpha steps at the swap.
    #[test]
    fn an_interrupted_push_then_pop_reverses_and_settles_at_the_root_rect() {
        let _g = plx_base::testlock::serial();
        let (mut menu, ps, store) = open();
        let root = natural(&menu);
        let root_shown = shown(&menu);
        assert_eq!(root_shown, root);
        push_style(&mut menu, &store);
        run(&mut menu, &ps, &store, 11);
        let mid = shown(&menu);
        assert_ne!(mid, root, "mid-slide the card is not at the root layout");
        let before = menu.menu.motion().live_dx();
        assert!(before > 0.0, "a push arrives from the right: {before}");
        let (leaving_before, live_before) = menu.menu.motion().alphas();
        assert!(live_before > 0.0 && live_before < 1.0, "caught mid-fade: {live_before}");

        assert!(menu.pop(&ps, store.view()));
        assert_eq!(shown(&menu), mid, "the reversal continues from the drawn rect, no jump");
        assert!(menu.menu.motion().sliding(), "the slide reverses rather than ending");
        let (leaving_after, live_after) = menu.menu.motion().alphas();
        assert_eq!(leaving_after, vec![live_before], "the page that was live leaves from its own alpha");
        let revived = leaving_before.last().copied().unwrap_or(0.0);
        assert_eq!(live_after, revived, "the page returned to continues from its own alpha");
        let after = menu.menu.motion().live_dx();
        assert!(after <= 0.0, "a pop returns the root from the left, not the right: {after}");
        assert!(menu.menu.pointer_held());

        let mut n = 0;
        while frame(&mut menu, &ps, &store) {
            n += 1;
            assert!(n < 240, "the reversed transition never settles");
        }
        assert_eq!(shown(&menu), root, "settles on the root layout");
        assert!(!menu.menu.pointer_held());
        assert!(menu.menu.depth() == 0);
        assert_eq!(menu.selected_id(), Some(TrackRow::Style), "the opener is focused again");
        teardown(&ps);
    }

    /// **The two pages never read on top of each other**: on every frame of a push, a pop and an
    /// interrupted one, at most one layer is above the gate alpha (`panel_motion::GATE`), and the leaving page draws no
    /// focus pill (the arriving page owns the only one).
    #[test]
    fn the_two_pages_are_never_both_above_the_gate_and_only_one_draws_a_pill() {
        let _g = plx_base::testlock::serial();
        let (mut menu, ps, store) = open();
        let check = |menu: &TrackMenuState, what: &str| {
            let (leaving, live) = menu.menu.motion().alphas();
            let loudest = leaving.iter().copied().fold(0.0_f32, f32::max);
            assert!(loudest.min(live) <= plx_ui::panel_motion::GATE + 1e-4, "{what}: leaving {leaving:?} and live {live} overlap");
            assert_eq!(menu.menu.motion().leaving_pills(), 0, "{what}: a leaving page draws a focus pill");
        };
        push_style(&mut menu, &store);
        let mut saw_leaving_only = false;
        let mut saw_live_only = false;
        for i in 0..90 {
            frame(&mut menu, &ps, &store);
            check(&menu, &format!("push frame {i}"));
            let (leaving, live) = menu.menu.motion().alphas();
            saw_leaving_only |= !leaving.is_empty() && live == 0.0;
            saw_live_only |= leaving.is_empty() && live > 0.0 && live < 1.0;
        }
        assert!(saw_leaving_only, "the outgoing page is alone on screen at first");
        assert!(saw_live_only, "and the incoming page alone at the end of its fade");
        assert!(menu.pop(&ps, store.view()));
        for i in 0..90 {
            frame(&mut menu, &ps, &store);
            check(&menu, &format!("pop frame {i}"));
        }
        // interrupted at every depth of a push
        for stop in [1, 3, 6, 9, 12, 20] {
            push_style(&mut menu, &store);
            run(&mut menu, &ps, &store, stop);
            check(&menu, &format!("before the interrupt at {stop}"));
            assert!(menu.pop(&ps, store.view()));
            check(&menu, &format!("right after the interrupt at {stop}"));
            for i in 0..90 {
                frame(&mut menu, &ps, &store);
                check(&menu, &format!("interrupted at {stop}, frame {i}"));
            }
        }
        teardown(&ps);
    }

    /// **A push during a push is continuous too**: the page that was arriving leaves from the
    /// alpha and offset it had, the older leaving page keeps fading, and the new page starts clear.
    #[test]
    fn a_push_during_a_push_steps_no_layer() {
        let _g = plx_base::testlock::serial();
        let (mut menu, ps, store) = open();
        push_style(&mut menu, &store);
        run(&mut menu, &ps, &store, 12);
        let (old_leaving, live) = menu.menu.motion().alphas();
        let dx = menu.menu.motion().live_dx();
        assert!(live > 0.0 && live < 1.0, "mid-fade: {live}");
        let i = menu.menu.form().index_of(&TrackRow::OpenField(StyleField::Size)).expect("Size row");
        menu.focus_row(i as c_int);
        assert_eq!(menu.on_ok(store.view()), TrackOk::Navigated);
        let (leaving, new_live) = menu.menu.motion().alphas();
        assert_eq!(new_live, 0.0, "the new page arrives from transparent");
        assert_eq!(leaving.last().copied(), Some(live), "the page that was arriving leaves from its own alpha");
        for (kept, was) in leaving.iter().zip(old_leaving.iter()) {
            assert_eq!(kept, was, "an older leaving page is not touched by the swap");
        }
        assert_eq!(menu.menu.motion().leaving_pills(), 0);
        assert_ne!(dx, 0.0);
        run(&mut menu, &ps, &store, 240);
        assert!(!menu.menu.motion().sliding());
        assert_eq!(shown(&menu), natural(&menu));
        teardown(&ps);
    }

    /// Rapid repeated pushes and pops (a held key, a double press) never stack layers or leave the
    /// card off its layout.
    #[test]
    fn rapid_pushes_and_pops_leave_one_slide_and_land_on_the_logical_page() {
        let _g = plx_base::testlock::serial();
        let (mut menu, ps, store) = open();
        let root = natural(&menu);
        for _ in 0..4 {
            push_style(&mut menu, &store);
            frame(&mut menu, &ps, &store);
            assert!(menu.pop(&ps, store.view()));
            frame(&mut menu, &ps, &store);
        }
        // and a push that goes deeper while the first is still sliding
        push_style(&mut menu, &store);
        run(&mut menu, &ps, &store, 2);
        let i = menu.menu.form().index_of(&TrackRow::OpenField(StyleField::Size)).expect("Size row");
        menu.focus_row(i as c_int);
        assert_eq!(menu.on_ok(store.view()), TrackOk::Navigated);
        assert_eq!(menu.menu.depth(), 2);
        run(&mut menu, &ps, &store, 240);
        assert!(!menu.menu.pointer_held());
        assert_eq!(shown(&menu), natural(&menu));
        assert!(menu.pop(&ps, store.view()));
        assert!(menu.pop(&ps, store.view()));
        run(&mut menu, &ps, &store, 240);
        assert_eq!(shown(&menu), root);
        assert!(!menu.menu.pointer_held());
        teardown(&ps);
    }

    /// An Audio/Subtitles tab switch resizes the card with the same spring, and the content
    /// does not slide.
    #[test]
    fn a_tab_switch_animates_the_height() {
        let _g = plx_base::testlock::serial();
        let (mut menu, ps, store) = open();
        let tall = natural(&menu);
        menu.focus_tab(&ps, store.view(), 0);
        let short = natural(&menu);
        assert!(short.h < tall.h, "the empty Audio tab is shorter than the Subtitles tab: {} < {}", short.h, tall.h);
        assert_eq!(short.y + short.h, tall.y + tall.h, "the bottom edge is the anchor");
        assert_eq!(short.x + short.w, tall.x + tall.w, "and so is the right edge");
        assert!(frame(&mut menu, &ps, &store), "the resize is motion");
        let first = shown(&menu);
        assert!(first.h > short.h && first.h <= tall.h, "mid-resize the card is between the two heights: {first:?}");
        assert!(!menu.menu.motion().sliding(), "a tab switch swaps the content, it does not slide it");
        assert_eq!(menu.menu.motion().live_dx(), 0.0);
        run(&mut menu, &ps, &store, 240);
        assert_eq!(shown(&menu), short);
        // and back
        menu.focus_tab(&ps, store.view(), 1);
        assert!(frame(&mut menu, &ps, &store));
        run(&mut menu, &ps, &store, 240);
        assert_eq!(shown(&menu), tall);
        assert!(!frame(&mut menu, &ps, &store));
        teardown(&ps);
    }

    /// The layout target is measured when the table changed and not otherwise.
    #[test]
    fn the_layout_is_cached_until_the_table_changes() {
        let _g = plx_base::testlock::serial();
        let (mut menu, ps, store) = open();
        let rev = menu.menu.form().table.layout_rev();
        let a = natural(&menu);
        run(&mut menu, &ps, &store, 3);
        assert_eq!(menu.menu.form().table.layout_rev(), rev, "update/draw/place do not touch the table's layout");
        assert_eq!(natural(&menu), a);
        push_style(&mut menu, &store);
        assert_ne!(menu.menu.form().table.layout_rev(), rev, "a page change moves the revision");
        teardown(&ps);
    }

    // ---- the Search for subtitles pages ----------------------------------------------------------

    use plx_data::subsearch::{DownloadPhase, SearchFailure, SearchStatus, SubHit, SubSearchCmd, SubSearchSnapshot};

    fn hit(title: &str) -> SubHit {
        SubHit { key: format!("/library/streams/{title}"), title: title.into(), provider: "OpenSubtitles".into(),
            language: "Nederlands".into(), language_code: "nld".into(), codec: "srt".into(), score: 1,
            hearing_impaired: false, forced: false }
    }

    fn snap(status: SearchStatus, failure: Option<SearchFailure>, hits: Vec<SubHit>, download: DownloadPhase) -> SubSearchSnapshot {
        SubSearchSnapshot { status, failure, hits, lang: "nl".into(), download, gen: 7 }
    }

    /// A Subtitles-tab menu with one English track, offered a search in state `s`, on the Search page.
    fn on_search_page(s: SubSearchSnapshot) -> (TrackMenuState, plx_data::stores::metadata::MetadataStore) {
        on_search_page_with(Vec::new(), s)
    }

    /// [`on_search_page`], with `extra` subtitle streams on the playing item beside the English one.
    fn on_search_page_with(
        extra: Vec<metadata::Stream>,
        s: SubSearchSnapshot,
    ) -> (TrackMenuState, plx_data::stores::metadata::MetadataStore) {
        plx_media::player::sidecar::reset();
        let ps = plx_media::route::PlaybackSession::IDLE;
        let mut subs = vec![metadata::Stream { id: 1, index: 0, lang: "English".into(),
            lang_code: "eng".into(), codec: "srt".into(), ..Default::default() }];
        subs.extend(extra);
        let store = store_with(subs);
        let mut menu = TrackMenuState::new_with(&ps, store.view(), 1, vec!["eng".into()], true);
        menu.set_search(SubSearchSnapshot::idle(7));
        menu.focus_key(TrackRow::OpenSearch.key().0);
        assert_eq!(menu.on_ok(store.view()), TrackOk::Navigated);
        menu.set_search(s);
        (menu, store)
    }

    /// The row exists only when the host offers a search, so a host without one — every test host
    /// that predates this page — draws exactly the menu it always did.
    #[test]
    fn the_search_row_appears_only_when_the_host_offers_a_search() {
        let _g = plx_base::testlock::serial();
        let ps = plx_media::route::PlaybackSession::IDLE;
        let store = store_with(vec![metadata::Stream { id: 1, index: 0, lang: "English".into(),
            lang_code: "eng".into(), codec: "srt".into(), ..Default::default() }]);
        let mut menu = TrackMenuState::new(&ps, store.view(), 1, vec!["eng".into()]);
        assert!(!menu.ids().contains(&TrackRow::OpenSearch));
        menu.set_search(SubSearchSnapshot::idle(3));
        assert!(!menu.ids().contains(&TrackRow::OpenSearch), "a late publish never adds the offer");
        let menu = TrackMenuState::new_with(&ps, store.view(), 1, vec!["eng".into()], true);
        assert_eq!(menu.ids().last(), Some(&TrackRow::OpenSearch), "the offered root ends with the row");
    }

    /// Entering the page is what makes the screen open the search — never merely opening the menu.
    #[test]
    fn entering_the_search_page_asks_for_the_search_and_lands_on_the_language_row() {
        let _g = plx_base::testlock::serial();
        let (menu, _store) = on_search_page(snap(SearchStatus::Searching, None, vec![], DownloadPhase::None));
        assert_eq!(menu.page_path(), [TrackPage::Search]);
        assert!(menu.wants_search());
        assert_eq!(menu.ids(), [TrackRow::SearchLang], "searching: nothing to list yet");
        assert_eq!(menu.menu.form().selected_id(), Some(&TrackRow::SearchLang));
    }

    /// Results land in place, and a press quotes the generation they were published under — the
    /// keys are ephemeral, so the store refuses a press against a replaced set.
    #[test]
    fn a_result_press_asks_to_download_quoting_its_generation() {
        let _g = plx_base::testlock::serial();
        let (mut menu, store) =
            on_search_page(snap(SearchStatus::Ready, None, vec![hit("a"), hit("b")], DownloadPhase::None));
        assert_eq!(menu.ids(), [TrackRow::SearchLang, TrackRow::SearchHit(0), TrackRow::SearchHit(1)]);
        assert_eq!(menu.page_path(), [TrackPage::Search], "a landing never pops the page");
        menu.focus_key(TrackRow::SearchHit(1).key().0);
        assert_eq!(menu.on_ok(store.view()), TrackOk::Search(SubSearchCmd::Download { gen: 7, hit: 1 }));
    }

    /// Only a transport failure is retryable; a refusal says why and offers nothing, because a 403
    /// retried is a 403.
    #[test]
    fn a_transport_failure_offers_a_retry_and_a_denial_does_not() {
        let _g = plx_base::testlock::serial();
        let (mut menu, store) =
            on_search_page(snap(SearchStatus::Failed, Some(SearchFailure::Transport), vec![], DownloadPhase::None));
        assert!(menu.ids().contains(&TrackRow::SearchRetry));
        menu.focus_key(TrackRow::SearchRetry.key().0);
        assert_eq!(menu.on_ok(store.view()), TrackOk::Search(SubSearchCmd::Retry));

        let (menu, _) =
            on_search_page(snap(SearchStatus::Failed, Some(SearchFailure::Denied), vec![], DownloadPhase::None));
        assert!(!menu.ids().contains(&TrackRow::SearchRetry));
    }

    /// One download at a time: while one is on the wire every result and the language row are inert.
    #[test]
    fn a_busy_download_makes_the_rows_inert() {
        let _g = plx_base::testlock::serial();
        let (mut menu, store) = on_search_page(snap(SearchStatus::Ready, None, vec![hit("a"), hit("b")],
            DownloadPhase::Sending { hit: 0 }));
        menu.focus_key(TrackRow::SearchHit(1).key().0);
        assert_eq!(menu.on_ok(store.view()), TrackOk::Inert);
        menu.focus_key(TrackRow::SearchLang.key().0);
        assert_eq!(menu.on_ok(store.view()), TrackOk::Inert, "no language change mid-download");
    }

    /// Picking a language returns to the Search page and reads "searching" at once, so the old
    /// language's results never sit under the new language's name.
    #[test]
    fn picking_a_language_returns_to_the_search_page_searching_in_it() {
        let _g = plx_base::testlock::serial();
        let (mut menu, store) =
            on_search_page(snap(SearchStatus::Ready, None, vec![hit("a")], DownloadPhase::None));
        menu.focus_key(TrackRow::SearchLang.key().0);
        assert_eq!(menu.on_ok(store.view()), TrackOk::Navigated);
        assert_eq!(menu.page_path(), [TrackPage::Search, TrackPage::SearchLanguage]);
        let langs = search_languages();
        assert!(langs.iter().all(|l| l.code.len() == 2), "only codes the server accepts");
        let fr = langs.iter().position(|l| l.code == "fr").expect("French is offered");
        menu.focus_key(TrackRow::LangChoice(fr).key().0);
        assert_eq!(menu.on_ok(store.view()), TrackOk::Search(SubSearchCmd::SetLanguage("fr".into())));
        assert_eq!(menu.page_path(), [TrackPage::Search]);
        assert_eq!(menu.search().map(|s| s.status), Some(SearchStatus::Searching));
        assert_eq!(menu.ids(), [TrackRow::SearchLang], "the old results are gone");
    }

    /// The search rows join the one key alphabet without colliding with any other row.
    #[test]
    fn the_search_keys_are_distinct_from_every_other_row() {
        let mut ids = vec![TrackRow::SubOff, TrackRow::Timing, TrackRow::Style, TrackRow::Boost,
            TrackRow::Loudness, TrackRow::OpenOther, TrackRow::OpenSearch, TrackRow::SearchLang,
            TrackRow::SearchRetry];
        ids.extend((0..300).flat_map(|i| [TrackRow::Sub(i), TrackRow::Audio(i), TrackRow::SearchHit(i),
            TrackRow::LangChoice(i)]));
        let keys: Vec<u32> = ids.iter().map(|i| i.key().0).collect();
        for (n, a) in keys.iter().enumerate() {
            assert!(*a < BAND_BASE);
            assert!(!keys[n + 1..].contains(a), "duplicate key {a:#x}");
        }
    }

    /// The auto-select hands the installed stream over ONCE — the snapshot is republished every
    /// frame — as the same sidecar commit a pick on its row makes.
    #[test]
    fn an_installed_download_commits_once_as_a_sidecar_pick() {
        let _g = plx_base::testlock::serial();
        let installed = DownloadPhase::Installed { hit: 0, stream: plx_data::subsearch::InstalledStream {
            id: 1929519, key: "/library/streams/1929519".into(), codec: "srt".into(), language_code: "nld".into() } };
        let waiting = DownloadPhase::Waiting { hit: 0, before: vec![1], attempts: 0 };
        let (mut menu, _store) = on_search_page(snap(SearchStatus::Ready, None, vec![hit("rel")], waiting));
        assert!(menu.take_search_commit().is_none(), "nothing installed yet");
        menu.set_search(snap(SearchStatus::Ready, None, vec![hit("rel")], installed));
        let (stream, commit) = menu.take_search_commit().expect("the install is handed over");
        assert_eq!(commit, TrackCommit::Subtitle { render_ordinal: -1, stream_id: 1929519,
            sidecar_key: Some("/library/streams/1929519".into()), sidecar_codec: "srt".into(),
            // remembered by what it IS: the dutch sidecar's language, kind and title, as the hit
            // read it (the `hit("rel")` helper's own badges are not forced and not SDH)
            memo: Some(plx_plex::plex::session::prefs::SubtitleMemo::Track(
                plx_plex::plex::session::prefs::SubtitleTrackMemo {
                    lang: "nld".into(), kind: "text".into(), external: true, title: "rel".into(),
                    ..Default::default()
                })) });
        assert!(stream.external && stream.sidecar_renderable(), "listed as a drawable sidecar");
        assert_eq!((stream.lang.as_str(), stream.title.as_str()), ("Nederlands", "rel"));
        assert!(menu.take_search_commit().is_none(), "never twice for one stream");
    }

    /// **Regression (device, 2026-10-04):** after a download, the Subtitles and Audio menus could
    /// no longer be opened. The store keeps its Installed state for the playing item, and every
    /// NEW panel saw it, re-committed and dismissed itself on its first tick. Only a panel that
    /// watched the download in flight may auto-select it.
    #[test]
    fn a_panel_opened_after_the_install_never_auto_selects_it_again() {
        let _g = plx_base::testlock::serial();
        let installed = DownloadPhase::Installed { hit: 0, stream: plx_data::subsearch::InstalledStream {
            id: 1929519, key: "/library/streams/1929519".into(), codec: "srt".into(), language_code: "nld".into() } };
        let ps = plx_media::route::PlaybackSession::IDLE;
        let store = store_with(vec![metadata::Stream { id: 1, index: 0, lang: "English".into(),
            lang_code: "eng".into(), codec: "srt".into(), ..Default::default() }]);
        for tab in [0, 1] {
            let mut menu = TrackMenuState::new_with(&ps, store.view(), tab, vec!["eng".into()], true);
            menu.set_search(snap(SearchStatus::Ready, None, vec![hit("rel")], installed.clone()));
            assert!(menu.take_search_commit().is_none(), "tab {tab}: reopening must not re-commit");
        }
    }

    /// **Regression (ultrareview, 2026-10-05):** a result badged SDH/Forced on the Search page lost
    /// the badge once it landed in the Subtitles list — the listed stream was built with both flags
    /// defaulted. It carries the hit's own flags, so the row reads the same in both places.
    #[test]
    fn an_installed_download_keeps_its_sdh_and_forced_flags() {
        let _g = plx_base::testlock::serial();
        let flagged = SubHit { hearing_impaired: true, forced: true, ..hit("rel") };
        let waiting = DownloadPhase::Waiting { hit: 0, before: vec![1], attempts: 0 };
        let installed = DownloadPhase::Installed { hit: 0, stream: plx_data::subsearch::InstalledStream {
            id: 1929519, key: "/library/streams/1929519".into(), codec: "srt".into(), language_code: "nld".into() } };
        let (mut menu, _store) = on_search_page(snap(SearchStatus::Ready, None, vec![flagged.clone()], waiting));
        menu.set_search(snap(SearchStatus::Ready, None, vec![flagged], installed));
        let (stream, _) = menu.take_search_commit().expect("the install is handed over");
        assert!(stream.sdh && stream.forced, "sdh={} forced={}", stream.sdh, stream.forced);
    }

    /// A sidecar the server already carries, as the playing item lists it: the release name PMS
    /// copied from the candidate it was downloaded from, under a NEW id.
    fn sidecar(id: i64, title: &str, lang_code: &str) -> metadata::Stream {
        metadata::Stream { id, lang_code: lang_code.into(), title: title.into(), external: true,
            key: format!("/library/streams/{id}"), codec: "srt".into(), ..Default::default() }
    }

    /// **Regression (owner report):** a hit the item ALREADY carries as a sidecar (downloaded
    /// earlier, or on another client) could be pressed and added a second time, and the track menu
    /// then listed it twice until the film was reloaded. It reads "Added" like the row installed
    /// this session and OK does nothing on it; its neighbours stay live.
    #[test]
    fn a_hit_the_item_already_carries_reads_added_and_cannot_be_added_again() {
        let _g = plx_base::testlock::serial();
        let (mut menu, store) = on_search_page_with(
            vec![sidecar(5, "a", "nld")],
            snap(SearchStatus::Ready, None, vec![hit("a"), hit("b")], DownloadPhase::None),
        );
        let (row_a, row_b) = (TrackRow::SearchHit(0), TrackRow::SearchHit(1));
        let value_of = |menu: &TrackMenuState, id: TrackRow| {
            let i = menu.menu.form().index_of(&id).expect("on the page");
            let row = menu.menu.form().table.sections.iter().flat_map(|s| &s.rows).nth(i).unwrap();
            row.value.clone().unwrap_or_default()
        };
        assert_eq!(value_of(&menu, row_a), plx_os::i18n::msg::widgets_tracks_search_added());
        assert_eq!(value_of(&menu, row_b), "", "a hit the item lacks is not marked");
        menu.focus_key(row_a.key().0);
        assert_eq!(menu.on_ok(store.view()), TrackOk::Inert);
        menu.focus_key(row_b.key().0);
        assert_eq!(menu.on_ok(store.view()), TrackOk::Search(SubSearchCmd::Download { gen: 7, hit: 1 }));
    }

    /// The identity is the release name AND the language: the same release in another language, or
    /// an embedded track that merely shares the title, is not "already added".
    #[test]
    fn only_a_sidecar_of_the_same_release_and_language_marks_a_hit_added() {
        let _g = plx_base::testlock::serial();
        let embedded = metadata::Stream { external: false, key: String::new(), ..sidecar(6, "a", "nld") };
        let (mut menu, store) = on_search_page_with(
            vec![sidecar(5, "a", "fra"), embedded, sidecar(7, "", "nld")],
            snap(SearchStatus::Ready, None, vec![hit("a"), SubHit { title: String::new(), ..hit("a") }],
                DownloadPhase::None),
        );
        for i in 0..2 {
            menu.focus_key(TrackRow::SearchHit(i).key().0);
            assert_eq!(menu.on_ok(store.view()), TrackOk::Search(SubSearchCmd::Download { gen: 7, hit: i }),
                "hit {i}");
        }
    }

    /// The installed subtitle joins the PLAYING item's list, once, and only that item's.
    #[test]
    fn an_installed_subtitle_is_appended_to_the_playing_item_once_and_only_there() {
        let _g = plx_base::testlock::serial();
        let mut store = store_with(vec![metadata::Stream { id: 1, ..Default::default() }]);
        let (sid, rk) = { let p = store.view().playing().expect("playing"); (p.sid, p.rk.clone()) };
        let stream = || metadata::Stream { id: 9, external: true, key: "/library/streams/9".into(),
            codec: "srt".into(), ..Default::default() };
        let append = |rk: String| plx_data::stores::metadata::MetadataCmd::AppendPlayingSub { sid, rk, stream: stream() };
        assert!(store.run(append(rk.clone())));
        assert!(!store.run(append(rk.clone())), "a repeat is a no-op");
        assert!(!store.run(append(format!("{rk}-other"))), "another item's landing is dropped");
        let ids: Vec<i64> = store.view().playing().unwrap().subs.iter().map(|s| s.id).collect();
        assert_eq!(ids, [1, 9]);
    }

    /// **Regression (owner report):** PMS gives a re-downloaded subtitle a NEW id, so the stale
    /// entry for the same release and the new one both sat in the list (two rows, one subtitle)
    /// until a reload. The new id takes the old entry's place.
    #[test]
    fn a_reinstalled_subtitle_replaces_its_stale_entry_instead_of_duplicating_it() {
        let _g = plx_base::testlock::serial();
        let mut store = store_with(vec![metadata::Stream { id: 1, ..Default::default() }, sidecar(5, "rel", "nld")]);
        let (sid, rk) = { let p = store.view().playing().expect("playing"); (p.sid, p.rk.clone()) };
        let append = |stream| plx_data::stores::metadata::MetadataCmd::AppendPlayingSub { sid, rk: rk.clone(), stream };
        assert!(store.run(append(sidecar(9, "rel", "nld"))), "the list changed");
        let ids = |store: &plx_data::stores::metadata::MetadataStore| -> Vec<i64> {
            store.view().playing().unwrap().subs.iter().map(|s| s.id).collect()
        };
        assert_eq!(ids(&store), [1, 9], "one entry for the subtitle, under the new id, in place");
        assert!(!store.run(append(sidecar(9, "rel", "nld"))), "the same id again is a no-op");
        assert_eq!(ids(&store), [1, 9]);
    }

    /// A different release, a different language, or a nameless stream is a different subtitle:
    /// it still appends beside what is there.
    #[test]
    fn a_different_subtitle_still_appends() {
        let _g = plx_base::testlock::serial();
        let mut store = store_with(vec![sidecar(5, "rel", "nld"), sidecar(6, "", "nld")]);
        let (sid, rk) = { let p = store.view().playing().expect("playing"); (p.sid, p.rk.clone()) };
        let append = |stream| plx_data::stores::metadata::MetadataCmd::AppendPlayingSub { sid, rk: rk.clone(), stream };
        assert!(store.run(append(sidecar(9, "other", "nld"))), "another release");
        assert!(store.run(append(sidecar(10, "rel", "fra"))), "the same release in another language");
        assert!(store.run(append(sidecar(11, "", "nld"))), "an empty title names nothing, so matches nothing");
        let ids: Vec<i64> = store.view().playing().unwrap().subs.iter().map(|s| s.id).collect();
        assert_eq!(ids, [5, 6, 9, 10, 11]);
    }
}

/// **Classic's settled Tracks panel does not move** when its placement comes from an anchor: the
/// right edge is the control row's (`CTRL_RIGHT`), the bottom edge 764, the width the hug, and the
/// height the measured one up to the room above the row.
#[cfg(test)]
mod classic_placement_tests {
    use super::tests::stream;
    use super::*;
    use plx_ui::theme;
    use plx_base::fontcov::advances::ShippedMeasure;

    fn item(audio: usize) -> plx_data::stores::metadata::MetadataStore {
        let mut store = plx_data::stores::metadata::MetadataStore::default();
        let mut item = metadata::PlayingItem::with_subs(vec![stream(10, 0, "English", "eng", ""), stream(11, 1, "French", "fra", "SDH")]);
        item.audio = (0..audio).map(|i| stream(100 + i as i64, i as i64, &format!("Dub {i}"), "eng", "")).collect();
        assert!(store.run(plx_data::stores::metadata::MetadataCmd::InstallPlaying(Some(item))));
        store
    }

    /// (name, right edge, bottom edge, width, height) of each settled page.
    fn settled(audio: usize) -> Vec<(String, [f32; 4])> {
        let _g = plx_base::testlock::serial();
        let ps = plx_media::route::PlaybackSession::IDLE;
        let store = item(audio);
        let mut out = Vec::new();
        for (tab, name) in [(0, "audio root"), (1, "subtitles root")] {
            let mut menu = TrackMenuState::new(&ps, store.view(), tab, vec!["eng".into()]);
            let r = menu.menu.panel_rect(&ShippedMeasure);
            out.push((format!("{name} ({audio} dubs)"), [r.x + r.w, r.y + r.h, r.w, r.h]));
            if let Some(i) = menu.menu.form().index_of(&TrackRow::Style) {
                menu.focus_row(i as c_int);
                assert_eq!(menu.on_ok(store.view()), TrackOk::Navigated);
                let r = menu.menu.panel_rect(&ShippedMeasure);
                out.push((format!("style page ({audio} dubs)"), [r.x + r.w, r.y + r.h, r.w, r.h]));
            }
        }
        plx_plex::plex::reset_servers_for_test();
        out
    }

    /// Captured from the constants-placed panels (`CTRL_RIGHT - pw`, bottom 764) before the
    /// placement came from an anchor: (right, bottom, width, height).
    #[test]
    fn classic_tracks_panels_settle_where_they_always_did() {
        let got = settled(3);
        assert_eq!(
            got.iter().map(|(n, r)| (n.as_str(), *r)).collect::<Vec<_>>(),
            [
                ("audio root (3 dubs)", [1824.0, 764.0, 468.0, 334.0]),
                ("subtitles root (3 dubs)", [1824.0, 764.0, 447.0, 466.0]),
                // Size, Position, Color, Font, Edge and Background, then the Style editor row in its own section
                ("style page (3 dubs)", [1824.0, 764.0, 440.0, 526.0]),
            ],
        );
    }

    /// A list taller than the room scrolls inside a panel that stops at the cap. The cap was 704
    /// (`bottom - 60`) and is now the room above the row, 710: the one settled frame that differs,
    /// and only for a list taller than the old cap.
    #[test]
    fn a_long_dub_list_stops_at_the_room_above_the_row() {
        let got = settled(40);
        let (name, [right, bottom, w, h]) = &got[0];
        assert!(name.starts_with("audio root"));
        assert_eq!((*right, *bottom, *w, *h), (1824.0, 764.0, 468.0, 710.0));
        assert_eq!(*bottom - *h, plx_ui::consts::SAFE.y, "the room is what is left under SAFE's top");
    }

    /// Every opener of classic gets the same anchor from the player screen, and it is the control
    /// row's, ending at the segment's edge: that is why the Audio, Subtitles and `…` discs all open
    /// a panel at `CTRL_RIGHT - pw`, bottom 764.
    #[test]
    fn the_classic_anchor_is_the_row_ending_at_the_segment_edge_above_the_gap() {
        let a = crate::player_hud::classic::ctrl_row_hit_rect();
        assert_eq!(a.x + a.w, crate::player_hud::classic::CTRL_RIGHT, "the segment's outer edge");
        assert_eq!(a.y - theme::layout::PLAYER_MENU_GAP, 764.0, "PLAYER_MENU_GAP above the row is classic's bottom edge");
        assert_eq!((a.y, a.h), (crate::player_hud::classic::CTRL_Y, crate::player_hud::classic::CTRL_H), "the discs' own band");
    }

    fn menu_at(anchor: Rect, tab: c_int) -> (TrackMenuState, plx_data::stores::metadata::MetadataStore) {
        let ps = plx_media::route::PlaybackSession::IDLE;
        let store = item(3);
        let st = TrackMenuState::new_with_preferences(&ps, store.view(), tab, vec!["eng".into()], false,
            StylePrefs::default(), None, anchor);
        (st, store)
    }

    /// The panel opens beside the anchor it was handed, whichever side that is.
    #[test]
    fn the_panel_opens_beside_the_anchor_it_was_handed() {
        let _g = plx_base::testlock::serial();
        use plx_ui::popover::Side;
        let gap = theme::layout::PLAYER_MENU_GAP;
        // an opener high on the screen: the panel hangs BELOW it, from its right edge
        let high = Rect::new(1500.0, 120.0, 324.0, 64.0);
        let (menu, _store) = menu_at(high, 1);
        let r = menu.menu.panel_rect(&ShippedMeasure);
        assert_eq!(menu.menu.side().expect("a video card has a side"), Side::Below);
        assert_eq!((r.y, r.x + r.w), (high.y + high.h + gap, high.x + high.w));
        // an opener in the middle of the right edge with no room above or below for NEED_H: to its left
        let mid = Rect::new(1700.0, 560.0, 64.0, 64.0);
        let (menu, _store) = menu_at(mid, 1);
        let r = menu.menu.panel_rect(&ShippedMeasure);
        assert_eq!(menu.menu.side().expect("a video card has a side"), Side::Start);
        assert_eq!(r.x + r.w, mid.x - gap);
        assert!(plx_ui::consts::SAFE.contains(r.x, r.y) && r.y + r.h <= plx_ui::consts::SAFE.y + plx_ui::consts::SAFE.h);
        plx_plex::plex::reset_servers_for_test();
    }

    /// **The anchor is latched**: the panel's side and its edge by the opener stay put as the page
    /// changes under it (a push, the other tab: both change the width and height), because nothing
    /// re-reads where the opener is.
    #[test]
    fn the_panel_does_not_move_off_its_anchor_while_it_is_open() {
        let _g = plx_base::testlock::serial();
        let (mut menu, store) = menu_at(Rect::new(1500.0, 300.0, 324.0, 64.0), 1);
        let first = menu.menu.panel_rect(&ShippedMeasure);
        let side = menu.menu.side().expect("a video card has a side");
        assert_eq!(side, plx_ui::popover::Side::Below, "the opener is high: the panel hangs under it");
        let i = menu.menu.form().index_of(&TrackRow::Style).expect("Style row");
        menu.focus_row(i as c_int);
        assert_eq!(menu.on_ok(store.view()), TrackOk::Navigated);
        let pushed = menu.menu.panel_rect(&ShippedMeasure);
        assert_ne!((pushed.w, pushed.h), (first.w, first.h), "the page changed the panel's size");
        assert_eq!(menu.menu.side().expect("a video card has a side"), side);
        assert_eq!(pushed.x + pushed.w, first.x + first.w, "the edge by the opener");
        assert_eq!(pushed.y, first.y, "and the panel's start (below the opener: its top)");
        plx_plex::plex::reset_servers_for_test();
    }

    /// `NEED_H` is what the side is decided on, so it has to cover the tallest page the menu shows
    /// with app-owned rows, and has to fit classic's room above the row (710) or classic would flip.
    #[test]
    fn need_h_covers_the_app_owned_pages_and_fits_classics_room() {
        let _g = plx_base::testlock::serial();
        let ps = plx_media::route::PlaybackSession::IDLE;
        let store = item(0);
        let mut tallest = 0.0f32;
        for tab in [0, 1] {
            let mut menu = TrackMenuState::new_with(&ps, store.view(), tab, vec!["eng".into()], true);
            tallest = tallest.max(menu.menu.form().table.measured_height());
            if let Some(i) = menu.menu.form().index_of(&TrackRow::Style) {
                menu.focus_row(i as c_int);
                assert_eq!(menu.on_ok(store.view()), TrackOk::Navigated);
                tallest = tallest.max(menu.menu.form().table.measured_height());
            }
        }
        assert!(tallest > 200.0, "something was measured: {tallest}");
        assert!(tallest <= NEED_H, "a page of {tallest} px is taller than NEED_H {NEED_H}");
        assert!(NEED_H <= 764.0 - plx_ui::consts::SAFE.y, "classic's room above the row holds NEED_H");
        plx_plex::plex::reset_servers_for_test();
    }

    /// The overscan audit's rect is the placer's, and sits inside SAFE.
    #[test]
    fn captured_preference_tracks_keep_the_opening_size_and_position() {
        use plx_plex::plex::session::{SubtitleFont, SubtitleSize, SubtitlePosition};
        let _serial = plx_base::testlock::serial();
        let ps = plx_media::route::PlaybackSession::IDLE;
        let meta = plx_data::stores::metadata::MetadataStore::default();
        let mut a = TrackMenuState::new_with_preferences(&ps, meta.view(), 0, Vec::new(), false,
            StylePrefs { size: SubtitleSize::Large, font: SubtitleFont::Arimo, ..StylePrefs::default() }, None, crate::player_hud::classic::ctrl_row_hit_rect());
        let b = TrackMenuState::new_with_preferences(&ps, meta.view(), 0, Vec::new(), false,
            StylePrefs { size: SubtitleSize::Small, ..StylePrefs::default() }, None, crate::player_hud::classic::ctrl_row_hit_rect());
        a.update(0.016, &plx_ui::fixture::FixtureMeasure, &ps, meta.view());
        assert_eq!(a.size, SubtitleSize::Large);
        assert_eq!(b.size, SubtitleSize::Small);
        assert_eq!(a.position, SubtitlePosition::LOW);
        assert_eq!((a.font, b.font), (SubtitleFont::Arimo, SubtitleFont::Inter));
    }

    #[test]
    fn the_overscan_rect_comes_from_the_placer() {
        let mut out = Vec::new();
        overscan_rects(&mut out);
        let r = out[0].1;
        assert_eq!((r.x + r.w, r.y + r.h, r.w), (1824.0, 764.0, plx_ui::table::MENU_MAX_W));
        assert_eq!(r.y, plx_ui::consts::SAFE.y, "the whole room");
    }

    #[test]
    fn audio_for_stream_id_resolves_ordinal_without_memorizing() {
        let mut item = metadata::PlayingItem::with_subs(Vec::new());
        let mut first = stream(101, 2, "English", "eng", "Stereo");
        first.codec = "aac".into();
        let mut second = stream(102, 1, "Japanese", "jpn", "5.1");
        second.codec = "ac3".into();
        item.audio = vec![first, second];

        assert_eq!(TrackCommit::audio_for_stream_id(&item, 0), None);
        assert_eq!(TrackCommit::audio_for_stream_id(&item, -5), None);
        assert_eq!(TrackCommit::audio_for_stream_id(&item, 999), None);

        let commit_second = TrackCommit::audio_for_stream_id(&item, 102).expect("matching audio id");
        assert_eq!(
            commit_second,
            TrackCommit::Audio {
                carried: plx_media::route::CarriedAudio::from_stream(&item.audio[1], 0),
                memo: None,
            }
        );

        let commit_first = TrackCommit::audio_for_stream_id(&item, 101).expect("matching audio id");
        assert_eq!(
            commit_first,
            TrackCommit::Audio {
                carried: plx_media::route::CarriedAudio::from_stream(&item.audio[0], 1),
                memo: None,
            }
        );
    }

    #[test]
    fn subtitle_for_stream_id_handles_off_embedded_sidecar_and_unknown_ids() {
        let embedded_first = stream(201, 2, "English", "eng", "");
        let mut external_sidecar = stream(202, -1, "French", "fra", "External");
        external_sidecar.external = true;
        external_sidecar.key = "/library/streams/202".into();
        external_sidecar.codec = "srt".into();
        let mut embedded_second = stream(203, 3, "Spanish", "spa", "");
        embedded_second.codec = "pgs".into();
        let mut unrenderable_external = stream(204, -1, "German", "deu", "VobSub");
        unrenderable_external.external = true;
        unrenderable_external.key = "/library/streams/204".into();
        unrenderable_external.codec = "vobsub".into();

        let item = metadata::PlayingItem::with_subs(vec![
            embedded_first,
            external_sidecar,
            embedded_second,
            unrenderable_external,
        ]);

        assert_eq!(TrackCommit::subtitle_for_stream_id(&item, -1), None);
        assert_eq!(TrackCommit::subtitle_for_stream_id(&item, 999), None);

        assert_eq!(
            TrackCommit::subtitle_for_stream_id(&item, 0),
            Some(TrackCommit::Subtitle {
                render_ordinal: -1,
                stream_id: 0,
                sidecar_key: None,
                sidecar_codec: String::new(),
                memo: None,
            })
        );

        assert_eq!(
            TrackCommit::subtitle_for_stream_id(&item, 201),
            Some(TrackCommit::Subtitle {
                render_ordinal: 0,
                stream_id: 201,
                sidecar_key: None,
                sidecar_codec: "srt".into(),
                memo: None,
            })
        );

        assert_eq!(
            TrackCommit::subtitle_for_stream_id(&item, 202),
            Some(TrackCommit::Subtitle {
                render_ordinal: -1,
                stream_id: 202,
                sidecar_key: Some("/library/streams/202".into()),
                sidecar_codec: "srt".into(),
                memo: None,
            })
        );

        assert_eq!(
            TrackCommit::subtitle_for_stream_id(&item, 203),
            Some(TrackCommit::Subtitle {
                render_ordinal: 1,
                stream_id: 203,
                sidecar_key: None,
                sidecar_codec: "pgs".into(),
                memo: None,
            })
        );

        assert_eq!(
            TrackCommit::subtitle_for_stream_id(&item, 204),
            Some(TrackCommit::Subtitle {
                render_ordinal: -1,
                stream_id: 204,
                sidecar_key: None,
                sidecar_codec: "vobsub".into(),
                memo: None,
            })
        );
    }

    #[test]
    fn track_menu_recovers_from_poisoned_track_names_mutex() {
        let _serial = plx_base::testlock::serial();
        struct ClearPoison;
        impl Drop for ClearPoison {
            fn drop(&mut self) {
                plx_media::player::SHARED.track_names.clear_poison();
                *plx_media::player::SHARED.track_names_lenient() = plx_data::metadata::track_names::TrackNames::new();
                plx_plex::plex::reset_servers_for_test();
            }
        }
        let _guard = ClearPoison;
        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _g = plx_media::player::SHARED.track_names.lock().unwrap();
            panic!("poison SHARED.track_names");
        }));
        assert!(plx_media::player::SHARED.track_names.is_poisoned());

        let ps = plx_media::route::PlaybackSession::IDLE;
        let store = plx_data::stores::metadata::MetadataStore::default();
        let _audio = TrackMenuState::new(&ps, store.view(), 0, vec!["eng".into()]);
        let _subs = TrackMenuState::new(&ps, store.view(), 1, vec!["eng".into()]);
    }
}
