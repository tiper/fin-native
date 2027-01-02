//! **The Detail page of a title no server holds** (discussion #1659): mounted by
//! `DetailScreen::catalog_page`, read from the catalog store through [`super::Page`] (the test host
//! publishes one, [`super::tests::set_test_catalog`]). What it must never do is ask a server: no
//! metadata command, no view-state write, no play, no preview, no item menu, no server Detail.
use super::tests::{clear, cx, set_test_catalog, step, test_store, TestCatalog, TestHost};
use super::*;
use plx_data::catalog::{CatalogStatus, Load, Membership};
use plx_machine::machine::{Fx, Stamped};
use plx_plex::plex::watchlist::{CatalogCredit, CatalogItem, CatalogPage, WatchItem, WatchKind};

const HEX: &str = "0123456789abcdef01234567";

fn hex() -> [u8; 12] {
    plx_data::watchlist::decode_hex(HEX).unwrap()
}

/// A synthetic catalog record: two cast credits, a director, a coming date.
fn record() -> plx_data::catalog::CatalogRecord {
    let person = |name: &str, role: &str| CatalogCredit { name: name.into(), role: role.into(),
        thumb: format!("https://image.example/{name}.jpg"), id: "0123456789abcdef0123abcd".into() };
    let item = CatalogItem {
        item: WatchItem { hex: HEX.into(), guid: format!("plex://movie/{HEX}"), kind: Some(WatchKind::Movie),
            title: Some("Catalog Title".into()), year: Some(2027), originally_available: Some("2027-01-13".into()),
            summary: Some("A summary.".into()), thumb: Some("https://image.example/poster.jpg".into()), ..Default::default() },
        genres: vec!["Drama".into()],
        page: CatalogPage {
            art: Some("https://image.example/art.jpg".into()),
            logo: Some("https://image.example/logo.png".into()),
            cast: vec![person("Lead", "Hero"), person("Second", "Sidekick")],
            directors: vec![person("Dee", "")],
            ..Default::default()
        },
        ..Default::default()
    };
    plx_data::catalog::record_of(&item, Some("2026-12-30"))
}

fn publish(load: Load, membership: Membership) {
    set_test_catalog(Some(TestCatalog { hex: hex(), load, tile: None, membership, art_server: None, related_pending: false }));
}

fn page() -> DetailScreen {
    super::tests::bare_held(ServerId::UNSET, HEX)
}

/// Every effect a server page could make that a catalog page must not.
fn server_effect(e: &Stamped<TestHost>) -> Option<String> {
    match &e.fx {
        Fx::App(AppFx::Store(StoreId::Metadata, _)) => Some("a metadata command".into()),
        Fx::App(AppFx::Store(StoreId::ViewState, _)) => Some("a view-state write".into()),
        Fx::App(AppFx::Content(ContentReq::Play { .. })) => Some("play".into()),
        Fx::App(AppFx::Content(ContentReq::PreviewStart { .. })) => Some("preview".into()),
        Fx::App(AppFx::Content(ContentReq::ItemMenu)) => Some("item menu".into()),
        Fx::App(AppFx::Content(ContentReq::Panel(_))) => Some("panel".into()),
        Fx::App(AppFx::Content(ContentReq::Push(ContentArg::Detail { sid, .. }) | ContentReq::Present(ContentArg::Detail { sid, .. })))
            if !sid.is_set() => Some("a Detail with no server".into()),
        Fx::App(AppFx::ItemMenu(_)) => Some("an item menu write".into()),
        _ => None,
    }
}

fn done() {
    set_test_catalog(None);
    clear();
}

/// **The address is the catalog id, the item is the catalog's**: with a server item in the
/// metadata store, the catalog page reads the catalog record and nothing of the server's.
#[test]
fn the_catalog_page_reads_its_title_from_the_catalog() {
    let _guard = plx_base::testlock::serial();
    let server = plx_data::metadata::Detail { sid: ServerId::from_raw(0), rk: "42".into(), title: "Server".into(), ..Default::default() };
    plx_data::metadata::set_current_for_test(test_store().state_mut(), Some(server));
    publish(Load::Loaded(Box::new(record())), Membership::Off);
    let screen = page();
    assert_eq!(screen.catalog(), Some(hex()));
    let measure = plx_ui::fixture::FixtureMeasure;
    let meta = Page::of(&cx(&measure, None));
    let d = screen.detail(meta).expect("the catalog record");
    assert_eq!((d.title.as_str(), d.sid), ("Catalog Title", ServerId::UNSET));
    assert_eq!(d.cast.len(), 2, "the record's cast");
    assert!(!screen.failed(meta));
    publish(Load::Unreachable, Membership::Unknown);
    let meta = Page::of(&cx(&measure, None));
    assert!(screen.detail(meta).is_none() && screen.failed(meta), "a read that settled with nothing is the failed read-out");
    done();
}

/// **One control, the Watchlist pill**: no Play, Restart, watched toggle, versions, tracks, Also
/// available, More or Go to Show, whatever the record carries.
#[test]
fn the_catalog_page_row_is_the_watchlist_pill_alone() {
    let _guard = plx_base::testlock::serial();
    publish(Load::Loaded(Box::new(record())), Membership::Off);
    let screen = page();
    let measure = plx_ui::fixture::FixtureMeasure;
    let set = screen.hero_set(Page::of(&cx(&measure, None)));
    assert!(set.is_catalog());
    let (ctls, n) = hero::hero_ctls(set);
    assert_eq!(&ctls[..n], &[hero::HeroCtl::Watchlist]);
    let stops = hero::Stops::default();
    assert_eq!(hero::default_stop(set, stops), None, "the one stop writes, so the page never seats itself on it");
    assert_eq!(hero::visible_ctls(set, stops).1, 1);
    let server = super::tests::bare_held(ServerId::from_raw(0), "42");
    assert!(!server.hero_set(Page::of(&cx(&measure, None))).is_catalog(), "a server page's row is never the catalog row");
    done();
}

/// **The pill writes the membership by catalog id**, the request the catalog page always made
/// (`AppFx::Catalog`): Add on an outline face, Remove on the filled one, nothing before the record
/// has landed.
#[test]
fn the_pill_writes_the_membership_and_reads_its_face_from_the_watchlist() {
    let _guard = plx_base::testlock::serial();
    let writes = |m: Membership| {
        publish(Load::Loaded(Box::new(record())), m);
        let mut screen = page();
        screen.set_watchlist(m);
        let (_, out) = step(&mut screen, &ScreenEvent::Activate(hero::ELEM_WATCHLIST), Some(hero::ELEM_WATCHLIST));
        out.iter().filter_map(|e| match &e.fx { Fx::App(AppFx::Catalog(w)) => Some(*w), _ => None }).collect::<Vec<_>>()
    };
    use crate::registry::CatalogOut;
    assert_eq!(writes(Membership::Off), [CatalogOut::Add { hex: hex() }]);
    assert_eq!(writes(Membership::Unknown), [CatalogOut::Add { hex: hex() }], "the add is idempotent");
    assert_eq!(writes(Membership::On), [CatalogOut::Remove { hex: hex() }]);
    publish(Load::Loading, Membership::Off);
    let mut screen = page();
    let (_, out) = step(&mut screen, &ScreenEvent::Activate(hero::ELEM_WATCHLIST), Some(hero::ELEM_WATCHLIST));
    assert!(!out.iter().any(|e| matches!(e.fx, Fx::App(AppFx::Catalog(_)))), "no record, no write");
    assert_eq!(hero::catalog_pill_label(Membership::On).to_str().unwrap(), plx_os::i18n::msg::watchlist_action_on_list());
    done();
}

/// **A catalog page asks no server anything**, over a whole life: mount, enter, ticks, every hero
/// press, *Try again*, closing and teardown.
#[test]
fn a_catalog_page_never_asks_a_server() {
    let _guard = plx_base::testlock::serial();
    for load in [Load::Loading, Load::Loaded(Box::new(record())), Load::NotFound, Load::Unreachable] {
        publish(load.clone(), Membership::Off);
        let mut screen = page();
        let mut seen = Vec::new();
        let mut run = |screen: &mut DetailScreen, ev: ScreenEvent<TestHost>, focus: Option<u32>| {
            let (_, out) = step(screen, &ev, focus);
            seen.extend(out.iter().filter_map(server_effect));
        };
        run(&mut screen, ScreenEvent::Mount, None);
        run(&mut screen, ScreenEvent::Enter(plx_ui::screen::Enter::Fresh { focus: plx_ui::screen::FocusTarget::ContainerGroup(plx_machine::machine::GroupId(0)) }), None);
        for ms in 0..240 {
            run(&mut screen, ScreenEvent::Tick(plx_machine::machine::Tick { ms: ms * 16, dt_us: 16_667 }), Some(hero::ELEM_WATCHLIST));
        }
        for ctl in [hero::HeroCtl::Play, hero::HeroCtl::Restart, hero::HeroCtl::Trailer, hero::HeroCtl::MarkWatched,
                    hero::HeroCtl::MarkUnwatched, hero::HeroCtl::Version, hero::HeroCtl::AudioSubtitles,
                    hero::HeroCtl::More, hero::HeroCtl::GoToShow, hero::HeroCtl::Alt] {
            run(&mut screen, ScreenEvent::Activate(ctl.elem()), Some(ctl.elem()));
        }
        run(&mut screen, ScreenEvent::Activate(failed::RETRY_ELEM), Some(failed::RETRY_ELEM));
        run(&mut screen, ScreenEvent::Closing, None);
        run(&mut screen, ScreenEvent::Unmount, None);
        assert!(seen.is_empty(), "{load:?}: {seen:?}");
    }
    done();
}

/// ***Try again* on a catalog page reads the record again** (`CatalogOut::Reread`), not a server.
#[test]
fn try_again_on_a_catalog_page_reads_the_record_again() {
    let _guard = plx_base::testlock::serial();
    publish(Load::Unreachable, Membership::Unknown);
    let mut screen = page();
    let (_, out) = step(&mut screen, &ScreenEvent::Activate(failed::RETRY_ELEM), Some(failed::RETRY_ELEM));
    assert!(out.iter().any(|e| matches!(e.fx, Fx::App(AppFx::Catalog(crate::registry::CatalogOut::Reread { hex: h })) if h == hex())));
    done();
}

/// **A catalog page that could not read its title blames the catalog, not the server**: the page
/// reads Plex's catalog (the Watchlist's plex.tv home), so its failure is "Can't reach your
/// Watchlist", as the catalog page it replaced said. A server page keeps its own wording.
#[cfg(not(feature = "finnative"))] // FinNative reads "your favorites" here, and never mounts a catalog page
#[test]
fn a_catalog_pages_failure_says_the_catalog_could_not_be_reached() {
    let _guard = plx_base::testlock::serial();
    let _lang = plx_os::i18n::language_on_this_thread_for_test(plx_os::i18n::Preference::En);
    let text = |catalog: bool| {
        let runs = plx_ui::draw_census::capture_runs(|| {
            failed::overlay_for(catalog).draw_measured(&plx_ui::Env::inert(), plx_ui::Painter::recording(),
                &plx_ui::fixture::FixtureMeasure);
        });
        runs.iter().map(|r| r.text.clone()).collect::<Vec<_>>().join(" | ")
    };
    let catalog = text(true);
    assert!(catalog.contains("Watchlist") && !catalog.contains("server"), "{catalog}");
    let server = text(false);
    assert!(server.contains("server"), "a server page keeps its wording: {server}");
}

/// **The status the catalog reports** (the tile's, else the record's date rule): a dated title
/// still ahead is coming, one past it is on no server.
#[test]
fn the_status_follows_the_tile_and_else_the_date() {
    let _guard = plx_base::testlock::serial();
    let load = Load::Loaded(Box::new(record()));
    let view = |tile| plx_data::catalog::CatalogView { hex: Some(hex()), load: &load, tile, membership: Membership::Off, art_server: None, related_pending: false };
    assert_eq!(view(None).status(&hex()), CatalogStatus::ComingSoon, "2027-01-13 is after 2026-12-30");
    assert_eq!(view(Some(CatalogStatus::ServerOffline)).status(&hex()), CatalogStatus::ServerOffline, "the tile wins");
    done();
}

/// **A cast credit on a catalog page opens its person by plex.tv's person id, with no server**: the
/// press pushes `ContentArg::Person` with `sid` UNSET, the credit's `guid` (its `tagKey`) and its name,
/// and no server `personId`. The person store then asks no server as UNSET (each registered one finds
/// its own id by the name: `person::tests::a_person_opened_from_a_catalog_title_asks_no_server_as_unset`).
#[test]
fn a_cast_credit_on_a_catalog_page_opens_its_person_by_guid() {
    let _guard = plx_base::testlock::serial();
    publish(Load::Loaded(Box::new(record())), Membership::Off);
    let mut screen = page();
    let measure = plx_ui::fixture::FixtureMeasure;
    screen.sync_keys(Page::of(&cx(&measure, None)));
    let local = cast::elem(0).expect("the first credit's element");
    let key = screen.engine_key(local).expect("the credit is interned");
    // Stepped with the catalog view in hand, as the page always is (the `step` helper re-interns
    // through the metadata view alone, which knows no catalog record).
    let context = cx(&measure, Some(key));
    let mut out = Vec::new();
    let mut present = plx_machine::present::Present::new();
    {
        let mut sink = plx_machine::machine::Effects::new(&mut out,
            plx_machine::machine::MachineId::Instance(plx_machine::machine::InstanceId(1)), &mut present);
        plx_machine::machine::Machine::<TestHost>::step(&mut screen, &ScreenEvent::Activate(key), &context, &mut sink);
    }
    let pushed: Vec<_> = out.iter().filter_map(|e| match &e.fx {
        Fx::App(AppFx::Content(ContentReq::Push(ContentArg::Person { sid, key, guid, name, .. }))) =>
            Some((*sid, key.clone(), guid.clone(), name.clone())),
        _ => None,
    }).collect();
    assert_eq!(pushed, vec![(ServerId::UNSET, "0123456789abcdef0123abcd".to_string(),
        "0123456789abcdef0123abcd".to_string(), "Lead".to_string())], "the credit opens its person by guid, no server");
    assert!(out.iter().all(|e| server_effect(e).is_none()), "the press asks no server");
    done();
}

/// **The About card on a catalog page opens the catalog sheet** (#1952 review): `ContentPanel::About`
/// reads `metadata::current()`, which under this page is some other title's or none, so the page
/// asks for `ContentPanel::CatalogAbout`, the same sheet over its catalog record
/// (`about_panel::tests::the_catalog_sheet_reads_the_catalog_record_and_never_the_metadata_item`).
#[test]
fn the_about_card_on_a_catalog_page_opens_the_catalog_sheet() {
    let _guard = plx_base::testlock::serial();
    publish(Load::Loaded(Box::new(record())), Membership::Off);
    let mut screen = page();
    let measure = plx_ui::fixture::FixtureMeasure;
    screen.sync_keys(Page::of(&cx(&measure, None)));
    let key = screen.engine_key(about::CARD_ELEM).expect("the About card is interned");
    let context = cx(&measure, Some(key));
    let mut out = Vec::new();
    let mut present = plx_machine::present::Present::new();
    {
        let mut sink = plx_machine::machine::Effects::new(&mut out,
            plx_machine::machine::MachineId::Instance(plx_machine::machine::InstanceId(1)), &mut present);
        plx_machine::machine::Machine::<TestHost>::step(&mut screen, &ScreenEvent::Activate(key), &context, &mut sink);
    }
    let panels: Vec<&ContentPanel> = out.iter().filter_map(|e| match &e.fx {
        Fx::App(AppFx::Content(ContentReq::Panel(panel))) => Some(panel),
        _ => None,
    }).collect();
    assert!(matches!(panels.as_slice(), [ContentPanel::CatalogAbout]), "the catalog sheet, once: {}", panels.len());
    done();
}

/// **A catalog page's images go through the ranked art server, never `UNSET`**: the backdrop, the title
/// logo and every cast headshot are absolute catalog URLs, rendered by the catalog view's art server
/// (the Watchlist's `art_server`: current, then owned, then roster order). With no server reachable no
/// image is asked for at all: the page stands on its ground, the title is set in type and the faces
/// draw without a photo.
#[test]
fn a_catalog_pages_images_follow_the_art_server_and_never_ask_unset() {
    let _guard = plx_base::testlock::serial();
    let measure = plx_ui::fixture::FixtureMeasure;
    let art = ServerId::from_raw(3);
    for (server, expect) in [(Some(art), Some(art)), (None, None)] {
        set_test_catalog(Some(TestCatalog { hex: hex(), load: Load::Loaded(Box::new(record())), tile: None,
            membership: Membership::Off, art_server: server, related_pending: false }));
        let screen = page();
        let meta = Page::of(&cx(&measure, None));
        let d = screen.detail(meta).expect("the record");
        assert_eq!(screen.image_source(meta), expect, "{server:?}");
        let (sid, path) = screen.art_identity_on(Some(d), meta);
        let (logo_sid, logo) = screen.logo_identity(d, meta);
        match expect {
            Some(art) => {
                assert_eq!((sid, path), (art, "https://image.example/art.jpg"), "the backdrop");
                assert_eq!((logo_sid, logo), (art, "https://image.example/logo.png"), "the logo");
            }
            None => {
                assert_eq!(path, "", "no server: no backdrop is asked for");
                assert_eq!(logo, "", "no server: the title is set in type");
            }
        }
        let cards = screen.cards(cards::Which::Cast, d).images_from(screen.image_source(meta));
        for i in 0..2 {
            match plx_ui::cards::CardSource::<TestHost>::art(&cards, i) {
                plx_ui::widgets::Art::Person { sid, key, .. } => match expect {
                    Some(art) => assert_eq!((sid, key), (art.raw(), d.credit(i).unwrap().thumb.as_str()), "headshot {i}"),
                    None => assert_eq!(key, "", "no server: headshot {i} asks for nothing"),
                },
                _ => panic!("a credit is a person tile"),
            }
        }
        // whatever it draws, nothing is asked of the unset server
        for (s, p) in [(sid, path), (logo_sid, logo)] {
            assert!(s.is_set() || p.is_empty(), "{server:?}: an image asked of UNSET: {p:?}");
        }
    }
    done();
}

/// **The facts line carries the catalog status as its last clause** (v3: "2024 · 2h 47m · Not on your
/// servers"), behind a dot of its own: the date and length first, then the status words. A server
/// page's facts line carries none, and a catalog title with nothing to say adds nothing.
#[test]
fn the_facts_line_ends_with_the_catalog_status() {
    let _guard = plx_base::testlock::serial();
    let _language = plx_os::i18n::language_on_this_thread_for_test(plx_os::i18n::Preference::En);
    let measure = plx_ui::widgets::LegacyMeasure;
    let words = |load: Load, tile: Option<CatalogStatus>| {
        set_test_catalog(Some(TestCatalog { hex: hex(), load, tile, membership: Membership::Off, art_server: None, related_pending: false }));
        let screen = page();
        let fixture = plx_ui::fixture::FixtureMeasure;
        let meta = Page::of(&cx(&fixture, None));
        let d = screen.detail(meta).cloned().expect("the record");
        let clause = screen.catalog_clause(meta);
        let mut runs = plx_ui::draw_census::capture_runs(|| {
            hero::draw_facts(plx_ui::Painter::recording(), &d, &[], true, clause.as_ref(), 50.0, &measure);
        });
        runs.sort_by(|a, b| a.at.x.total_cmp(&b.at.x));
        (clause, runs.into_iter().map(|r| r.text).collect::<Vec<_>>())
    };
    let (clause, line) = words(Load::Loaded(Box::new(record())), None);
    assert_eq!(clause.map(|c| c.icon), Some(plx_ui::icons::Icon::Clock), "a dated title not out yet");
    assert_eq!(line.last().map(String::as_str), Some("Coming 13 January"), "{line:?}");
    assert!(line.iter().any(|t| t == "\u{b7}"), "the clause stands behind its own dot: {line:?}");
    let (clause, line) = words(Load::Loaded(Box::new(record())), Some(CatalogStatus::NotOnAnyServer));
    assert_eq!(clause.map(|c| c.icon), Some(plx_ui::icons::Icon::CircleSlash));
    assert_eq!(line.last().map(String::as_str), Some("Not on your servers"), "the tile's word wins: {line:?}");
    let (clause, line) = words(Load::Loaded(Box::new(record())), Some(CatalogStatus::None));
    assert!(clause.is_none() && !line.iter().any(|t| t.contains("servers") || t.starts_with("Coming")),
        "nothing to say adds nothing: {line:?}");
    set_test_catalog(None);
    let server = super::tests::bare_held(ServerId::from_raw(0), "42");
    let fixture = plx_ui::fixture::FixtureMeasure;
    assert!(server.catalog_clause(Page::of(&cx(&fixture, None))).is_none(), "a server page has no catalog clause");
    done();
}

/// **The catalog page's ids** (`ContentArg::Catalog`; the a11y coverage table calls this): the page
/// projects its one hero control as `hero.watchlist`, a Button labelled with the face it wears, whose
/// subject is the title's catalog id (`tools/a11y.py` presses it only by naming that id), and each
/// state with no record projects no hero control at all.
pub(crate) fn catalog_page_conforms() -> plx_ui::a11y::Namespaces {
    use plx_os::i18n::{language_on_this_thread_for_test, Preference};
    use plx_ui::a11y::{conform, A11yPath, Role};
    let _guard = plx_base::testlock::serial();
    let _language = language_on_this_thread_for_test(Preference::En);
    let mut namespaces = Vec::new();
    let measure = plx_ui::fixture::FixtureMeasure;
    for (membership, label) in [(Membership::Off, "Add to Watchlist"), (Membership::On, "On Watchlist")] {
        publish(Load::Loaded(Box::new(record())), membership);
        let mut screen = page();
        screen.set_watchlist(membership);
        let cx = cx(&measure, None);
        // the landing's interning, as the page's own step does with the catalog view in hand
        screen.sync_keys(Page::of(&cx));
        namespaces.push(conform::<TestHost, _>(&screen, &cx));
        let rel = A11yPath::parse_relative("hero.watchlist").expect("a well-formed id");
        let elem = Focusable::<TestHost>::a11y_find(&screen, &rel, &cx).expect("the pill is found by its id");
        assert_eq!(elem, hero::ELEM_WATCHLIST);
        let a = Focusable::<TestHost>::a11y(&screen, &elem, &cx).expect("the pill projects");
        assert_eq!(a.role, Role::Button);
        assert_eq!(a.label.as_deref(), Some(label), "{membership:?}");
        assert_eq!(a.subject.as_deref(), Some(HEX), "the pill names the title it writes, by its catalog id");
    }
    for load in [Load::Loading, Load::NotFound, Load::Unreachable] {
        publish(load, Membership::Off);
        let screen = page();
        let cx = cx(&measure, None);
        namespaces.push(conform::<TestHost, _>(&screen, &cx));
        assert!(Focusable::<TestHost>::a11y(&screen, &hero::ELEM_WATCHLIST, &cx).is_none(), "no record: no pill");
    }
    done();
    namespaces
}

#[test]
fn the_catalog_page_projects_its_pill_by_the_titles_catalog_id() {
    assert!(!catalog_page_conforms().is_empty());
}


/// **DOWN from the pill reaches Cast & Crew once the catalog record lands.** A catalog page's title
/// lands from the catalog store, so that store's notice must intern the cast cards' keys the way a
/// metadata landing interns a server page's; before, the shelf was drawn with no key to focus and
/// DOWN from the pill went nowhere (seen on the simulator). Driven by the page's own
/// `StoreChanged`, not by a test helper that syncs the keys itself.
#[test]
fn down_from_the_catalog_pill_reaches_the_cast_after_the_record_lands() {
    use plx_ui::focus::{FocusEngine, Outcome};
    let _guard = plx_base::testlock::serial();
    publish(Load::Loading, Membership::Off);
    let mut screen = page();
    let measure = plx_ui::fixture::FixtureMeasure;
    publish(Load::Loaded(Box::new(record())), Membership::Off);
    let landing = ScreenEvent::StoreChanged(plx_data::stores::StoreId::Catalog.ord(), 1);
    {
        let c = cx(&measure, None);
        let mut out = Vec::new();
        let mut present = plx_machine::present::Present::new();
        let mut fx = plx_machine::machine::Effects::new(&mut out, plx_machine::machine::MachineId::Instance(plx_machine::machine::InstanceId(1)), &mut present);
        Machine::<TestHost>::step(&mut screen, &landing, &c, &mut fx);
    }
    let owner = plx_machine::machine::InputOwner::Entry(EntryId(7));
    let mut engine = FocusEngine::new();
    let key = |elem| FocusKey { entry: EntryId(7), elem };
    engine.set(owner, key(hero::HeroCtl::Watchlist.elem()), Some(hero::HERO_GROUP), By::Restore);
    let context = Cx { focus: engine.read(owner), ..cx(&measure, None) };
    let mut links = Vec::new();
    Screen::<TestHost>::links(&screen, &mut links);
    match engine.move_dir(owner, &screen, &links, Dir::Down, &context) {
        Outcome::Moved { to, .. } => {
            let page = super::source::Page::of::<TestHost>(&context);
            assert!(matches!(screen.locate(to.elem, page), Some(Located::Cast(0))), "DOWN lands on the first cast card");
            assert_eq!(Focusable::<TestHost>::group_of(&screen, &to.elem, &context), Some(cast::CAST_GROUP));
        }
        other => panic!("DOWN from the pill must reach Cast & Crew, got {other:?}"),
    }
    done();
}

const LIKE: &str = "bbbbbbbbbbbbbbbbbbbbbb01";

/// The record with its Related shelves on (discussion #1659): the collection (the page's own title, a
/// catalog card, then a sequel server 1 holds) and the Related row (a title no server holds, then
/// one server 2 holds).
fn related_record() -> plx_data::catalog::CatalogRecord {
    use plx_data::pms::PmsMovie;
    let catalog = |hex: &str, title: &str| PmsMovie { sid: ServerId::UNSET, rk: hex.into(), title: title.into(),
        guid: plx_data::watchlist::decode_hex(hex), thumb: format!("https://image.example/{hex}.jpg"), ..Default::default() };
    let held = |sid: u16, rk: &str, title: &str| PmsMovie { sid: ServerId::from_raw(sid), rk: rk.into(), title: title.into(),
        thumb: format!("/library/metadata/{rk}/thumb"), watched: true, ..Default::default() };
    let mut r = record();
    r.set_related(plx_data::metadata::RelatedRows {
        collection: Some(plx_data::metadata::CollectionShelf { title: "Saga Collection".into(), section: 0, tag: 0,
            members: vec![catalog(HEX, "Catalog Title"), held(1, "42", "Sequel")], count: 2 }),
        related: vec![catalog(LIKE, "Like"), held(2, "7", "Held")],
        tail: Default::default(),
    });
    r
}

/// The page with the record landed the way the page hears it: the catalog store's own notice.
fn landed(art_server: Option<ServerId>) -> DetailScreen {
    set_test_catalog(Some(TestCatalog { hex: hex(), load: Load::Loaded(Box::new(related_record())), tile: None,
        membership: Membership::Off, art_server, related_pending: false }));
    let mut screen = page();
    let measure = plx_ui::fixture::FixtureMeasure;
    let c = cx(&measure, None);
    let mut out = Vec::new();
    let mut present = plx_machine::present::Present::new();
    let mut fx = plx_machine::machine::Effects::new(&mut out, plx_machine::machine::MachineId::Instance(plx_machine::machine::InstanceId(1)), &mut present);
    Machine::<TestHost>::step(&mut screen, &ScreenEvent::StoreChanged(StoreId::Catalog.ord(), 1), &c, &mut fx);
    screen
}

/// What OK on the card at `local` pushes.
fn pushed_by(screen: &mut DetailScreen, local: u32) -> Vec<ContentArg> {
    let measure = plx_ui::fixture::FixtureMeasure;
    let key = screen.engine_key(local).expect("the card is interned by the landing");
    let context = cx(&measure, Some(key));
    let mut out = Vec::new();
    let mut present = plx_machine::present::Present::new();
    {
        let mut sink = plx_machine::machine::Effects::new(&mut out,
            plx_machine::machine::MachineId::Instance(plx_machine::machine::InstanceId(1)), &mut present);
        Machine::<TestHost>::step(screen, &ScreenEvent::Activate(key), &context, &mut sink);
    }
    assert!(out.iter().all(|e| server_effect(e).is_none()), "OK on a card asks no server of the page");
    out.iter().filter_map(|e| match &e.fx {
        Fx::App(AppFx::Content(ContentReq::Push(arg))) => Some(arg.clone()),
        _ => None,
    }).collect()
}

/// **A title a server holds opens its server's Detail page; one no server holds opens its catalog
/// page** (the owner's rule on #1659), from the Related row and the collection shelf alike.
#[test]
fn a_catalog_pages_cards_open_a_held_title_on_its_server_and_any_other_as_its_catalog_page() {
    let _guard = plx_base::testlock::serial();
    let mut screen = landed(None);
    let like = plx_data::watchlist::decode_hex(LIKE).unwrap();
    for (local, want) in [
        (related::elem(0).unwrap(), ContentArg::Catalog { hex: like }),
        (related::elem(1).unwrap(), ContentArg::Detail { sid: ServerId::from_raw(2), rk: "7".into() }),
        (collection::elem(1).unwrap(), ContentArg::Detail { sid: ServerId::from_raw(1), rk: "42".into() }),
        (collection::elem(0).unwrap(), ContentArg::Catalog { hex: hex() }),
    ] {
        assert_eq!(pushed_by(&mut screen, local), [want.clone()], "{want:?}");
    }
    done();
}

/// **The collection heading of a catalog page is a plain shelf heading**: nothing shows Plex's own
/// collection, so it is no focus stop, declares no group, projects no id and opens nothing, while its
/// members are cards as on a server page, whose heading stays the link it was.
#[test]
fn a_catalog_pages_collection_heading_is_plain_and_takes_no_focus() {
    use plx_ui::a11y::A11yPath;
    let _guard = plx_base::testlock::serial();
    let screen = landed(None);
    let measure = plx_ui::fixture::FixtureMeasure;
    let c = cx(&measure, None);
    let d = screen.detail(Page::of(&c)).expect("the record");
    assert!(d.collection.is_some() && !collection::linked(d) && collection::target(d).is_none());
    let find = |id: &str| Focusable::<TestHost>::a11y_find(&screen, &A11yPath::parse_relative(id).unwrap(), &c);
    assert_eq!(find("collection.heading"), None, "no heading to focus");
    assert!(find("collection.card.1").is_some(), "the members are cards");
    assert!(Focusable::<TestHost>::a11y(&screen, &collection::HEADING_ELEM, &c).is_none());
    let mut groups = Vec::new();
    Focusable::<TestHost>::groups(&screen, &c, &mut groups);
    assert!(groups.iter().all(|g| g.id != collection::HEADING_GROUP), "the heading declares no group");
    assert!(groups.iter().any(|g| g.id == collection::COLLECTION_GROUP), "the members' group is declared");
    let server = plx_data::metadata::Detail { sid: ServerId::from_raw(1), rk: "42".into(), collection: d.collection.clone(), ..Default::default() };
    assert!(collection::linked(&server) && collection::target(&server).is_some(), "a server page's heading is a link");
    done();
}

/// **A card no server holds is drawn through the page's image server**: its poster is the service's
/// absolute URL, rendered by the catalog view's art server, and with none reachable it asks for no
/// picture at all (never of `UNSET`). A server's card is its server's, whichever server renders the rest.
#[test]
fn a_catalog_pages_cards_no_server_holds_draw_through_the_art_server() {
    let _guard = plx_base::testlock::serial();
    let measure = plx_ui::fixture::FixtureMeasure;
    let art = ServerId::from_raw(3);
    for server in [Some(art), None] {
        let screen = landed(server);
        let meta = Page::of(&cx(&measure, None));
        let d = screen.detail(meta).expect("the record");
        let cards = screen.cards(cards::Which::Related, d).images_from(screen.image_source(meta));
        let poster = |i: usize| match plx_ui::cards::CardSource::<TestHost>::art(&cards, i) {
            plx_ui::widgets::Art::Poster(Some(f)) => (f.src, f.thumb.to_string()),
            _ => panic!("a shelf card is a poster"),
        };
        match server {
            Some(art) => assert_eq!(poster(0), (art.raw(), format!("https://image.example/{LIKE}.jpg"))),
            None => assert_eq!(poster(0).1, "", "no server: no picture is asked for"),
        }
        assert_eq!(poster(1), (2, "/library/metadata/7/thumb".to_string()), "the held copy's own server");
    }
    done();
}

/// The catalog store's notice, as the page hears a landing.
fn land(screen: &mut DetailScreen) {
    let measure = plx_ui::fixture::FixtureMeasure;
    let c = cx(&measure, None);
    let mut out = Vec::new();
    let mut present = plx_machine::present::Present::new();
    let mut fx = plx_machine::machine::Effects::new(&mut out, plx_machine::machine::MachineId::Instance(plx_machine::machine::InstanceId(1)), &mut present);
    Machine::<TestHost>::step(screen, &ScreenEvent::StoreChanged(StoreId::Catalog.ord(), 1), &c, &mut fx);
}

/// **BACK onto a catalog page seats the card the viewer left, not the section above it** (#1659
/// review): the page's shelves land from their own read after its record, so a restore onto the
/// Related or collection shelf waits while that read is out, then seats the card; a read that settled
/// with no such shelf lets go to the page's default, as any restore onto a section the item lost does.
#[test]
fn a_restore_onto_a_catalog_pages_shelf_waits_for_its_read_and_seats_the_card() {
    let _guard = plx_base::testlock::serial();
    let measure = plx_ui::fixture::FixtureMeasure;
    let publish_with = |record: plx_data::catalog::CatalogRecord, related_pending: bool| {
        set_test_catalog(Some(TestCatalog { hex: hex(), load: Load::Loaded(Box::new(record)), tile: None,
            membership: Membership::Off, art_server: None, related_pending }));
    };
    let onto = |section: section::SectionId, col: i32| RestoreIntent {
        spot: plx_data::metadata::Spot { section: section.raw(), col, ..Default::default() },
        episode: None, season_requested: false, seek: Default::default(),
    };
    for (section, col, local) in [(section::SectionId::Related, 1, related::elem(1).unwrap()), (section::SectionId::Collections, 1, collection::elem(1).unwrap())] {
        publish_with(record(), true);
        let mut screen = page();
        land(&mut screen);
        screen.restore_intent = Some(onto(section, col));
        screen.return_pending = true;
        assert!(screen.return_waiting(Page::of(&cx(&measure, None))), "{section:?}: the return waits while the shelves are out");
        screen.return_pending = false;
        assert_eq!(screen.restore_focus(&cx(&measure, None)), None, "{section:?}: the record alone is not the page the viewer left");

        publish_with(related_record(), false);
        land(&mut screen);
        let card = screen.engine_key(local).expect("the card is interned by the landing");
        assert_eq!(screen.restore_focus(&cx(&measure, None)), Some(card), "{section:?}: the card the viewer left");
    }
    // A read that settled with no shelves: nothing to wait for, the section is gone.
    publish_with(record(), false);
    let mut screen = page();
    land(&mut screen);
    screen.restore_intent = Some(onto(section::SectionId::Related, 1));
    assert!(screen.restore_focus(&cx(&measure, None)).is_some(), "the restore lets go to the page's default");
    done();
}
