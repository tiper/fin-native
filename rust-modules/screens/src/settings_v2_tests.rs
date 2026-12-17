//! Settings v2, stage 1: the root's anatomy (groups, rows without sub-lines, the sentence that
//! follows focus, the picture slot's rows) and the Diagnostics page the trace rows moved to.

use super::*;
#[allow(unused_imports)]
use super::test_support::*;
use plx_base::fontcov::advances::ShippedMeasure;
use plx_os::i18n::{language_on_this_thread_for_test, msg, SHIPPED};
use plx_os::playback_trace::{Command, Status};

fn inputs(signed_in: bool) -> RootInputs {
    RootInputs {
        trace: Status::Off,
        signed_in, multi_user: false, library_count: 3, auto_sign_in: false, detail_autoplay: plx_plex::plex::session::DetailAutoplay::Trailers,
        resolution: UiResolution::Auto, resolution_offered: false,
        update_check_offered: false, update_check: true,
        language: plx_os::i18n::Preference::System,
        under_posters: plx_plex::plex::session::UnderPosters::DEFAULT, plaintext: Vec::new(),
        library_order: plx_os::i18n::msg::library_order_value_server().to_string(),
    }
}

fn ids(inputs: &RootInputs) -> Vec<RootId> {
    let mut form = FormTable::<RootId, Action, SettingsPage>::new(super::super::registry::BAND);
    form.set(root_form(inputs), None);
    (0..form.table.n_rows() as usize).filter_map(|i| form.id_at(i).cloned()).collect()
}

/// The board's root (Sv2-1): four groups in order, twelve rows for a signed-in multi-profile
/// set — and no row carries a sub-line, because the sentence lives beside the table.
#[test]
fn the_root_is_four_groups_of_rows_without_sub_lines() {
    let inputs = RootInputs { multi_user: true, ..inputs(true) };
    assert_eq!(ids(&inputs), vec![
        RootId::Favourites, RootId::LibraryOrder, RootId::UnderPosters,
        RootId::Playback, RootId::AudioSubtitles,
        RootId::Language, RootId::AutoSignIn, RootId::DetailAutoplay,
        RootId::Privacy, RootId::Diagnostics, RootId::Legal, RootId::About,
    ]);
    let mut form = FormTable::<RootId, Action, SettingsPage>::new(super::super::registry::BAND);
    form.set(root_form(&inputs), None);
    for section in &form.table.sections {
        for row in &section.rows {
            assert!(row.detail.is_empty(), "{:?} still carries a sub-line", row.label);
        }
    }
}

/// Sv2s-R1: signed out, the root is Playback's Video & playback, Language, Privacy and Support —
/// no Libraries group, no Audio & subtitles, no trailer switch, and Automatically Sign In needs
/// more than one profile.
#[test]
fn the_signed_out_root_drops_every_signed_in_row() {
    assert_eq!(ids(&inputs(false)), vec![
        RootId::Playback, RootId::Language,
        RootId::Privacy, RootId::Diagnostics, RootId::Legal, RootId::About,
    ]);
    assert_eq!(ids(&RootInputs { update_check_offered: true, ..inputs(false) }), vec![
        RootId::Playback, RootId::Language, RootId::UpdateCheck,
        RootId::Privacy, RootId::Diagnostics, RootId::Legal, RootId::About,
    ], "update checks run before sign-in so the switch appears on the signed-out root when offered");
    assert!(!ids(&inputs(true)).contains(&RootId::AutoSignIn), "one profile skips the picker already");
}

/// How far the longest root scrolls to seat About, MEASURED on the table the root draws (board row
/// metrics, in the Settings layout's own table frame), and how far it may drift before this test
/// says the row heights or the section break moved. It is a pin of our geometry, not a number
/// read off the board.
const ALL_ROWS_SCROLL: f32 = 353.0;
const ALL_ROWS_SCROLL_TOLERANCE: f32 = 6.0;

/// Sv2s-R2: every conditional row at once is the board's longest root, and it scrolls.
#[test]
fn the_root_with_every_conditional_row_scrolls_with_focus() {
    let all = RootInputs {
        multi_user: true, resolution_offered: true, update_check_offered: true,
        plaintext: vec![PlaintextRowInput { machine: ServerMachineId("m".into()), name: "Server".into(), named: true, on: false, connected: false }],
        ..inputs(true)
    };
    let scroll_to_last = |inputs: &RootInputs| {
        let mut form = FormTable::<RootId, Action, SettingsPage>::page(super::super::registry::BAND);
        form.set(root_form(inputs), Some(&RootId::About));
        for _ in 0..600 {
            form.table.update(1.0 / 60.0, RouteLayout::screen().sectioned_table().h);
        }
        form.table.scroll_pos()
    };
    let full = scroll_to_last(&all);
    let short = scroll_to_last(&RootInputs { update_check_offered: true, ..inputs(false) });
    assert!((full - ALL_ROWS_SCROLL).abs() < ALL_ROWS_SCROLL_TOLERANCE,
        "the longest root scrolls {ALL_ROWS_SCROLL}px (+-{ALL_ROWS_SCROLL_TOLERANCE}) to reach About: {full}");
    assert_eq!(short, 0.0, "the signed-out root fits without scrolling even with UpdateCheck offered");
    assert!(full > scroll_to_last(&RootInputs { multi_user: true, ..inputs(true) }), "more rows, more scroll");
}

/// The sentence is a pure function of the focused row: its own, else the page's.
#[test]
fn the_sentence_follows_the_focused_row_and_falls_back_to_the_pages() {
    assert_eq!(sentence_for(Some(&RootId::Language)), msg::settings_language_detail());
    assert_eq!(sentence_for(Some(&RootId::DetailAutoplay)), msg::settings_detail_autoplay_detail());
    assert_eq!(sentence_for(Some(&RootId::UpdateCheck)), msg::settings_update_check_detail());
    assert_eq!(sentence_for(Some(&RootId::Diagnostics)), msg::settings_diagnostics_detail());
    assert_eq!(sentence_for(None), msg::settings_root_copy(), "no focused row, the page sentence");
    assert_eq!(sentence_for(Some(&RootId::Plaintext(ServerMachineId("m".into())))), msg::settings_root_copy(),
        "a server's switch states its own status in the table and has no sentence of its own");
    let libraries = sentence_for(Some(&RootId::Favourites));
    assert!(libraries.starts_with(msg::settings_libraries_detail()) && libraries.ends_with(msg::settings_libraries_more()));
}

/// A page that opens shows its first row's sentence at once: the page's own sentence is never
/// faded into it.
#[test]
fn the_root_opens_on_its_first_rows_sentence_with_nothing_fading() {
    let _serial = plx_base::testlock::serial();
    let root = RootPage::new(EntryId(0), cx(None).views.directory, &crate::registry::capture_fixture());
    let first = root.form.selected_id().cloned();
    assert!(first.is_some(), "the root seats a row on mount");
    assert_eq!(root.follow.text(), sentence_for(first.as_ref()).as_ref());
    assert_eq!(root.follow.arrival(), 1.0, "nothing is fading right after mount");
}

#[test]
fn moving_focus_moves_the_followed_sentence() {
    let _serial = plx_base::testlock::serial();
    let mut root = RootPage::new(EntryId(0), cx(None).views.directory, &crate::registry::capture_fixture());
    select_root(&mut root, RootId::Language);
    assert_eq!(root.follow.text(), msg::settings_language_detail());
    assert!(root.follow.arrival() < 1.0, "a new sentence fades in");
    select_root(&mut root, RootId::About);
    assert_eq!(root.follow.text(), msg::settings_about_detail());
}

/// **Every sentence fits the five lines the left column gives it, in every shipped language**
/// (the board's rule: "Descriptions must fit five lines in German, French and Belarusian"),
/// measured with the shipped faces at the narrative column's width.
#[test]
fn every_followed_sentence_fits_five_lines_in_every_language() {
    use plx_ui::text_view::TextView;
    let layout = RouteLayout::screen();
    let mut out = Vec::new();
    for language in SHIPPED {
        let _guard = language_on_this_thread_for_test(language);
        let tag = language.tag();
        let frame = layout.narrative_copy_frame(false, msg::settings_title(), layout.action.y, &ShippedMeasure);
        // `Header::paint` hangs the sentence its CSS box's cap drop (~7px) below the frame's top
        let drop = layout.copy_cap_drop(&ShippedMeasure);
        let mut all: Vec<RootId> = vec![RootId::Favourites, RootId::LibraryOrder, RootId::UnderPosters, RootId::Playback, RootId::AudioSubtitles,
            RootId::Language, RootId::AutoSignIn, RootId::DetailAutoplay, RootId::Resolution, RootId::UpdateCheck, RootId::Privacy,
            RootId::Diagnostics, RootId::Legal, RootId::About];
        all.push(RootId::Plaintext(ServerMachineId("m".into())));
        for id in all {
            let text = sentence_for(Some(&id));
            let view = TextView::new(&text, theme::size::LABEL, theme::TEXT_READING)
                .leading(theme::size::LABEL as f32 + theme::space::XS)
                .max_lines(plx_ui::follow_copy::FOLLOW_LINES + 1)
                .with_measure(&ShippedMeasure);
            let lines = (view.measure_h(layout.narrative.w) / (theme::size::LABEL as f32 + theme::space::XS)).round() as usize;
            if lines > plx_ui::follow_copy::FOLLOW_LINES {
                out.push(format!("{tag} {id:?}: {lines} lines"));
            }
            if frame.y + drop + lines as f32 * (theme::size::LABEL as f32 + theme::space::XS) > layout.picture_slot().y {
                out.push(format!("{tag} {id:?}: runs into the picture slot"));
            }
        }
    }
    assert!(out.is_empty(), "{}", out.join("\n"));
}

// ---- the Diagnostics page ------------------------------------------------------------------

fn diag_key(id: DiagIdProbe) -> u32 {
    match id { DiagIdProbe::Trace => 1, DiagIdProbe::Export => 2, DiagIdProbe::Delete => 3 }
}
enum DiagIdProbe { Trace, Export, Delete }

#[test]
fn the_diagnostics_buttons_are_effects_and_the_answered_status_drives_the_switch() {
    let _serial = plx_base::testlock::serial();
    let mut page = diagnostics::DiagnosticsPage::new(EntryId(0));
    let mut present = plx_machine::present::Present::new();
    let mut out = Vec::new();
    let mut fx = Effects::new(&mut out, MachineId::Instance(InstanceId(0)), &mut present);
    page.step(&ScreenEvent::Activate(diag_key(DiagIdProbe::Trace)), &cx(None), &mut fx);
    assert!(out.iter().any(|s| matches!(s.fx, Fx::App(AppFx::PlaybackTrace(Command::Start)))));
    // a press must not claim a recording before the runner answers: pressed again, it still starts
    out.clear();
    let mut fx = Effects::new(&mut out, MachineId::Instance(InstanceId(0)), &mut present);
    page.step(&ScreenEvent::Activate(diag_key(DiagIdProbe::Trace)), &cx(None), &mut fx);
    assert!(out.iter().any(|s| matches!(s.fx, Fx::App(AppFx::PlaybackTrace(Command::Start)))));
    assert!(!out.iter().any(|s| matches!(s.fx, Fx::App(AppFx::PlaybackTrace(Command::Stop)))),
        "a press must not claim a recording before the runner answers");
    out.clear();
    let mut fx = Effects::new(&mut out, MachineId::Instance(InstanceId(0)), &mut present);
    page.step(&ScreenEvent::App(super::super::registry::AppMsg::PlaybackTrace(Status::Recording)), &cx(None), &mut fx);
    page.step(&ScreenEvent::Activate(diag_key(DiagIdProbe::Trace)), &cx(None), &mut fx);
    assert!(out.iter().any(|s| matches!(s.fx, Fx::App(AppFx::PlaybackTrace(Command::Stop)))));
    out.clear();
    let mut fx = Effects::new(&mut out, MachineId::Instance(InstanceId(0)), &mut present);
    page.step(&ScreenEvent::Activate(diag_key(DiagIdProbe::Export)), &cx(None), &mut fx);
    page.step(&ScreenEvent::Activate(diag_key(DiagIdProbe::Delete)), &cx(None), &mut fx);
    assert!(out.iter().any(|s| matches!(s.fx, Fx::App(AppFx::PlaybackTrace(Command::Export)))));
    assert!(out.iter().any(|s| matches!(s.fx, Fx::App(AppFx::PlaybackTrace(Command::Delete)))));
}

/// The one sub-line that stays in the Diagnostics table is the switch's consequence; Delete is
/// last and alone in its section, so the table's hairline stands before it.
#[test]
fn diagnostics_keeps_the_consequence_sub_line_and_delete_last() {
    let form = diagnostics::diagnostics_form(Status::Off, plx_os::tv::packet_probe::Status::Unavailable);
    let mut table = FormTable::new(super::super::registry::BAND);
    table.set(form, None);
    let rows: Vec<&plx_ui::table::Row> = table.table.sections.iter().flat_map(|s| s.rows.iter()).collect();
    assert!(!rows[0].detail.is_empty(), "the switch states its consequence");
    assert!(rows[1].detail.is_empty(), "the sentence under the title took Save diagnostic log's");
    assert!(rows[2].detail.is_empty());
    assert_eq!(table.table.n_rows(), 3);
    assert_eq!(table.table.sections.len(), 2, "Delete stands in a section of its own");
    assert_eq!(table.table.sections[1].rows.len(), 1);
    assert_eq!(table.id_at(2).map(|id| id.key().0), Some(3), "Delete is the last row");
}

fn cached_poster(title: &str) -> plx_data::pms::PmsMovie {
    plx_data::pms::PmsMovie { title: title.into(), thumb: format!("/library/metadata/{title}/thumb"), ..Default::default() }
}

/// **The Favorite libraries fan has art on entry.** Settings is entered from Home, which lists
/// shelves, not a library: the current library's listing is empty, yet the store holds posters
/// (the very ones the Under posters picture draws). The fan used to read the listing alone, so it
/// stayed empty until focus went down to Under posters, whose ask loaded the shelves, and back up.
#[test]
fn the_favorite_libraries_fan_reads_the_cache_the_picture_reads_not_the_current_listing_alone() {
    let _guard = plx_base::testlock::serial();
    let shelves = plx_data::stores::browse::DirectorySnapshot::fixture(0, 0, Vec::new())
        .with_shelf_sample(vec![cached_poster("Alpha"), cached_poster("Bravo")]);
    let titles: Vec<&str> = shelves.view().sample(PICTURE_POSTERS).map(|m| m.title.as_str()).collect();
    assert_eq!(titles, vec!["Alpha", "Bravo"], "a poster held only in a shelf is in the fan");
    let listing = plx_data::stores::browse::DirectorySnapshot::fixture(0, 0, Vec::new())
        .with_sample(vec![cached_poster("One"), cached_poster("Two"), cached_poster("Three"), cached_poster("Four"), cached_poster("Five")]);
    assert_eq!(listing.view().sample(PICTURE_POSTERS).count(), PICTURE_POSTERS, "a full fan is capped");
}

/// A root entered with nothing cached asks for the posters while Favorite libraries has focus, so
/// the fan fills on its own, and stops asking once it has one.
#[test]
fn the_root_asks_for_posters_while_favorite_libraries_has_focus_and_the_fan_is_empty() {
    use plx_data::browse::SecKind;
    use plx_data::stores::browse::{DirectorySnapshot, SectionView, SrcRow};
    use plx_machine::present::Present;
    let _g = plx_base::testlock::serial();
    let _sess = multi_user_session("root-fan-ask");
    let sid = plx_plex::plex::ServerId::from_raw(0);
    let section = |key, kind| SectionView { sid: Some(sid), key, kind, row: SrcRow { pinned: true, ..Default::default() } };
    let empty = DirectorySnapshot::fixture(7, 0, vec![section(1, SecKind::Movie), section(2, SecKind::Show)]);
    let mut root = RootPage::new(EntryId(0), empty.view(), &crate::registry::capture_fixture());
    assert_eq!(root.form.selected_id(), Some(&RootId::Favourites), "premise: the root opens on Favorite libraries");
    let focus = Some(FocusKey { entry: EntryId(0), elem: root.state.sel.0 });
    let tick = |root: &mut RootPage, snapshot: &DirectorySnapshot| {
        let mut out = Vec::new();
        let mut present = Present::new();
        let c = cx_with(focus, snapshot.view());
        root.step(&ScreenEvent::Tick(Tick::default()), &c, &mut Effects::new(&mut out, MachineId::Instance(InstanceId(0)), &mut present));
        out
    };
    let asked = |effects: Vec<Stamped<InnerHost>>| effects.iter().filter(|e| matches!(&e.fx, Fx::App(AppFx::Store(
        plx_data::stores::StoreId::Browse, plx_data::stores::StoreCmd::Browse(plx_data::stores::browse::BrowseCmd::Addressed {
            work: plx_data::stores::browse::LibraryWork::Hubs { .. }, .. }))))).count();
    assert_eq!(asked(tick(&mut root, &empty)), 2, "both kinds' shelves are asked for while the fan is empty");
    let filled = DirectorySnapshot::fixture(7, 0, vec![section(1, SecKind::Movie), section(2, SecKind::Show)])
        .with_shelf_sample(vec![cached_poster("Alpha")]);
    assert_eq!(asked(tick(&mut root, &filled)), 0, "a fan with a poster asks for nothing");
}

// ---- accessibility ids -----------------------------------------------------------------------

/// **Every row of the root and of Diagnostics names itself** with a segment the id grammar accepts, and no
/// two rows of a page share a name. A server's switch repeats, so it answers none and its position names
/// it (`row.<i>`).
#[test]
fn the_root_and_diagnostics_rows_name_themselves_with_distinct_ids() {
    let root = [
        RootId::Favourites, RootId::LibraryOrder, RootId::UnderPosters, RootId::Playback, RootId::AudioSubtitles, RootId::Language,
        RootId::AutoSignIn, RootId::DetailAutoplay, RootId::Resolution, RootId::UpdateCheck, RootId::Privacy, RootId::Diagnostics,
        RootId::Legal, RootId::About,
    ];
    let mut names: Vec<&str> = root.iter().map(|id| id.a11y().expect("a root row names itself")).collect();
    let diag = [diagnostics::DiagId::Trace, diagnostics::DiagId::Export, diagnostics::DiagId::Delete];
    let mut diag_names: Vec<&str> = diag.iter().map(|id| id.a11y().expect("a Diagnostics row names itself")).collect();
    for set in [&mut names, &mut diag_names] {
        assert!(set.iter().all(|n| plx_ui::a11y::is_name(n)), "a name outside the id grammar: {set:?}");
        let before = set.len();
        set.sort_unstable();
        set.dedup();
        assert_eq!(set.len(), before, "two rows of one page share a name");
    }
    assert_eq!(RootId::Plaintext(ServerMachineId("machine".into())).a11y(), None);
}

/// **The packet-player probe row is the runner's to show**: a page on a platform without the probe (the runner answers
/// `Unavailable`) keeps its three rows; an answer of `Idle` adds the row above Delete; pressing it asks for a Start,
/// and while the probe runs the row is disabled, the tick asks for its status and a press asks nothing.
#[test]
fn the_packet_probe_row_appears_only_where_the_runner_offers_it_and_starts_the_probe() {
    use plx_os::tv::packet_probe::{Command as Probe, Status as ProbeStatus};
    use super::super::registry::AppMsg;
    let _serial = plx_base::testlock::serial();
    let mut page = diagnostics::DiagnosticsPage::new(EntryId(0));
    let mut present = plx_machine::present::Present::new();
    // Step the page through `events`; the probe commands it pushed.
    let mut step = |page: &mut diagnostics::DiagnosticsPage, events: &[ScreenEvent<InnerHost>]| -> Vec<Probe> {
        let mut out = Vec::new();
        {
            let mut fx = Effects::new(&mut out, MachineId::Instance(InstanceId(0)), &mut present);
            for ev in events {
                page.step(ev, &cx(None), &mut fx);
            }
        }
        out.iter().filter_map(|s| match s.fx { Fx::App(AppFx::PacketProbe(c)) => Some(c), _ => None }).collect()
    };

    assert_eq!(step(&mut page, &[ScreenEvent::Mount]), [Probe::Status], "the page asks on mount");
    assert_eq!(page.form.table.n_rows(), 3, "no row before the runner answers");

    step(&mut page, &[ScreenEvent::App(AppMsg::PacketProbe(ProbeStatus::Unavailable))]);
    assert_eq!(page.form.table.n_rows(), 3, "a platform without the probe");

    step(&mut page, &[ScreenEvent::App(AppMsg::PacketProbe(ProbeStatus::Idle))]);
    assert_eq!(page.form.table.n_rows(), 4);
    assert_eq!(page.form.table.sections.len(), 3, "the probe stands in a section of its own");
    assert_eq!(page.form.id_at(2).map(|id| id.key().0), Some(4), "above Delete");
    assert_eq!(page.form.id_at(3).map(|id| id.key().0), Some(3), "Delete is still last");

    assert_eq!(step(&mut page, &[ScreenEvent::Activate(4)]), [Probe::Start]);

    assert!(!page.form.table.sections[1].rows[0].disabled);
    step(&mut page, &[ScreenEvent::App(AppMsg::PacketProbe(ProbeStatus::Running))]);
    assert!(page.form.table.sections[1].rows[0].disabled, "the row is dimmed while the probe runs");
    assert_eq!(step(&mut page, &[ScreenEvent::Activate(4)]), [], "no second start while running");
    assert_eq!(step(&mut page, &[ScreenEvent::Tick(Tick::default())]), [Probe::Status], "the tick polls while it runs");

    step(&mut page, &[ScreenEvent::App(AppMsg::PacketProbe(ProbeStatus::Done { pass: 57, fail: 6 }))]);
    assert_eq!(page.form.table.sections[1].rows[0].value.as_deref(), Some("57 passed, 6 failed"));
    assert!(!page.form.table.sections[1].rows[0].disabled, "and live again when it is done");
    assert_eq!(step(&mut page, &[ScreenEvent::Tick(Tick::default())]), [], "and stops polling when it is done");
}
