use super::*;

fn outside() -> PartyView {
    PartyView { name: "Sam".to_owned(), notice_due: true, ..PartyView::default() }
}

fn keys(form: &Form<RowId, Act, SettingsPage>) -> Vec<RowId> {
    [RowId::Create, RowId::Join, RowId::Relay, RowId::Leave].into_iter().filter(|id| form.contains(id)).collect()
}

#[test]
fn outside_a_room_the_page_offers_create_and_join_and_neither_while_connecting() {
    assert_eq!(keys(&party_form(&outside(), "")), [RowId::Create, RowId::Join, RowId::Relay]);
    let connecting = PartyView { phase: Phase::Connecting, ..outside() };
    assert_eq!(keys(&party_form(&connecting, "")), [], "the rows stay drawn but take no focus");
    let ended = PartyView { phase: Phase::Ended(plx_appkit::watch_party::Ending::Expired), ..outside() };
    assert_eq!(keys(&party_form(&ended, "")), [RowId::Create, RowId::Join, RowId::Relay]);
}

#[test]
fn in_a_room_the_page_offers_leave() {
    for phase in [Phase::Room, Phase::Reconnecting] {
        assert_eq!(keys(&party_form(&PartyView { phase, ..outside() }, "")), [RowId::Leave]);
    }
}

#[test]
fn the_sentence_says_what_the_page_is_doing() {
    assert_eq!(sentence(&outside()), msg::watch_party_copy());
    assert_eq!(sentence(&PartyView { phase: Phase::Connecting, ..outside() }), msg::watch_party_connecting());
    let full = Some(Failure { asked: Asked::Create, refusal: Refusal::RelayFull });
    assert_eq!(sentence(&PartyView { failure: full, ..outside() }), msg::watch_party_refused_relay_full());
    let joined = Some(Failure { asked: Asked::Join, refusal: Refusal::NotFound });
    assert_eq!(sentence(&PartyView { failure: joined, ..outside() }), msg::watch_party_copy(), "the join page says its own");
    assert_eq!(sentence(&PartyView { failure: full, phase: Phase::Room, ..outside() }), msg::watch_party_room_copy_guest(), "a refused create says nothing in a room");
}

#[test]
fn a_relay_that_could_not_be_saved_is_said_on_every_row_outside_a_room() {
    let unsaved = Some(Failure { asked: Asked::Relay, refusal: Refusal::Other });
    let view = PartyView { failure: unsaved, ..outside() };
    assert_eq!(sentence(&view), msg::settings_playback_save_failed());
    assert_eq!(row_sentence(&view, Some(RowId::Relay)), None, "its own row does not cover it");
    assert_eq!(row_sentence(&outside(), Some(RowId::Relay)).as_deref(), Some(msg::watch_party_relay_sentence()));
    assert_eq!(sentence(&PartyView { phase: Phase::Room, ..view }), msg::watch_party_room_copy_guest());
}

#[test]
fn each_refusal_has_its_words() {
    assert_eq!(create_refusal(Refusal::Unreachable), msg::watch_party_refused_unreachable());
    assert_eq!(create_refusal(Refusal::Other), msg::watch_party_refused_create());
    assert_eq!(join_refusal(Refusal::NotFound), msg::watch_party_refused_not_found());
    assert_eq!(join_refusal(Refusal::Full), msg::watch_party_refused_full());
    assert_eq!(join_refusal(Refusal::Locked), msg::watch_party_refused_locked());
    assert_eq!(join_refusal(Refusal::InvalidCode), msg::watch_party_refused_invalid());
    assert_eq!(join_refusal(Refusal::RelayFull), msg::watch_party_refused_unreachable());
    assert_eq!(join_refusal(Refusal::Other), msg::watch_party_refused_join());
}

#[test]
fn the_notice_names_who_the_others_will_see() {
    let paragraphs = notice_paragraphs("Sam");
    assert_eq!(paragraphs.len(), 3);
    assert_eq!(paragraphs[0], msg::watch_party_notice_body());
    assert!(paragraphs[1].contains("Sam"));
    assert!(paragraphs[2].contains("openwatch.party/privacy"));
}

#[test]
fn outside_a_room_the_left_column_names_the_profile_and_the_relays() {
    let named = facts::outside(&outside());
    let pairs: Vec<(&str, &str)> = named.iter().map(|fact| (fact.label, fact.value.as_str())).collect();
    assert_eq!(pairs, [(msg::watch_party_fact_name(), "Sam"), (msg::watch_party_fact_relay(), msg::watch_party_relay_public())]);
    assert!(named.iter().all(|fact| !fact.dot && fact.ink == theme::TEXT_SECONDARY));
    let relay = |own: &str| facts::outside(&PartyView { relay: Some(own.to_owned()), ..outside() })[1].value.clone();
    assert_eq!(relay("https://relay.example.com:8443/owp"), "relay.example.com", "an own relay is its host");
    assert_eq!(relay("http://192.168.1.20:8080"), "192.168.1.20");
    assert_eq!(relay("not an address"), "not an address", "a stored address that cannot be used is not passed off as the public relays");
    let nameless = facts::outside(&PartyView::default());
    assert_eq!(nameless.iter().map(|fact| fact.label).collect::<Vec<_>>(), [msg::watch_party_fact_relay()], "no empty name line");
}

#[test]
fn outside_a_room_no_rule_sits_above_the_first_line() {
    let pitch = facts::line_h();
    assert_eq!(facts::Facts(facts::outside(&outside())).rules_at(100.0), [100.0 + pitch, 100.0 + 2.0 * pitch]);
    let block = room::CodeBlock::of(&room_page::room(true, plx_appkit::watch_party::Here::Away));
    let top = room::CodeBlock::facts_top(100.0);
    assert_eq!(block.rules_at(100.0), [top, top + pitch, top + 2.0 * pitch], "in a room a rule still parts the code from Role");
    assert!(facts::rules(0, 0.0, true).is_empty());
}

#[test]
fn typing_keeps_the_code_letters_and_the_sixth_joins_once() {
    let commit = |text: &str| TextEdit::Commit(text.into());
    assert_eq!(typed("", &commit("k7m"), false, None), Typed { code: "K7M".to_owned(), send: None });
    assert_eq!(typed("K7MQ", &commit("2"), false, None), Typed { code: "K7MQ2".to_owned(), send: None }, "five letters wait for the sixth");
    assert_eq!(typed("K7MQ2", &commit("x"), false, None), Typed { code: "K7MQ2X".to_owned(), send: Some("K7MQ2X".to_owned()) });
    assert_eq!(typed("K7", &commit("k7m-q2x"), false, None).code, "K7MQ2X", "a prediction replaces the word typed so far");
    assert_eq!(typed("K7MQ2X", &commit("9"), false, Some("K7MQ2X")), Typed { code: "K7MQ2X".to_owned(), send: None });
    assert_eq!(typed("K7MQ2", &commit("x"), false, Some("K7MQ2X")), Typed { code: "K7MQ2X".to_owned(), send: None });
    assert_eq!(typed("K7MQ2X", &TextEdit::Backspace, false, Some("K7MQ2X")).code, "K7MQ2");
    assert_eq!(typed("K7MQ2Z", &commit("a"), true, None), Typed { code: "A".to_owned(), send: None }, "a key after an error starts over");
    assert_eq!(typed("", &commit("ab0o1il"), false, None).code, "AB");
}

#[test]
fn a_number_key_of_the_remote_types_its_digit() {
    assert_eq!(digit_edit(u32::from(b'7'), 0), Some(TextEdit::Commit("7".into())));
    assert_eq!(digit_edit(0, u32::from(b'3')), Some(TextEdit::Commit("3".into())));
    assert_eq!(digit_edit(u32::from(b'a'), 0), None);
}

#[test]
fn every_row_fits_its_column_and_the_code_fits_the_table_in_every_language() {
    use plx_base::fontcov::advances::ShippedMeasure;
    use plx_machine::machine::Measure;
    use plx_os::i18n::{language_on_this_thread_for_test, SHIPPED};
    let layout = RouteLayout::screen();
    let frame_w = layout.sectioned_table().w;
    let column = layout.narrative.w;
    assert!(code_boxes::WIDTH <= frame_w, "the six boxes fit the table column");
    let mut out = Vec::new();
    for language in SHIPPED {
        let _guard = language_on_this_thread_for_test(language);
        let mut crowded = room_page::room(true, plx_appkit::watch_party::Here::Away);
        crowded.people[1].name = "W".repeat(32);
        let slot = layout.picture_under_copy(true, msg::watch_party_title(), &sentences(&crowded), &ShippedMeasure);
        assert!(room::CodeBlock::facts_top(slot.y) + 2.0 * facts::line_h() + 2.0 <= slot.y + slot.h, "{}: the code and its two lines fit the slot", language.tag());
        let entry = layout.picture_under_copy(true, msg::watch_party_title(), &sentences(&outside()), &ShippedMeasure);
        assert!(entry.y + 2.0 * facts::line_h() + 2.0 <= entry.y + entry.h, "{}: the two lines fit the slot", language.tag());
        let reconnecting = PartyView { phase: Phase::Reconnecting, ..room_page::room(false, plx_appkit::watch_party::Here::Away) };
        let lines = facts::outside(&outside()).into_iter().chain(facts::in_room(&room_page::room(true, plx_appkit::watch_party::Here::Away))).chain(facts::in_room(&reconnecting));
        for fact in lines {
            let width = fact.width(&ShippedMeasure);
            assert!(width <= slot.w, "{}: {:?} {:?} is {width}px in a {}px column", language.tag(), fact.label, fact.value, slot.w);
        }
        let rooms = [room_page::room(true, plx_appkit::watch_party::Here::Mismatch { delta_ms: -134_000 }), room_page::room(false, plx_appkit::watch_party::Here::Away)];
        let own = PartyView { relay: Some("https://relay.example.com".to_owned()), ..outside() };
        for view in [outside(), own, PartyView { phase: Phase::Room, ..outside() }].into_iter().chain(rooms) {
            let mut form = FormTable::page(BAND);
            form.set(party_form(&view, "1:23:45"), None);
            out.extend(form.table.app_fit_failures(frame_w, language.tag()));
        }
        for title in [msg::watch_party_title(), msg::watch_party_join_title()] {
            for word in title.split_whitespace() {
                let width = ShippedMeasure.width_str(word, plx_ui::theme::size::HERO, true);
                assert!(width <= column, "{}: title word {word:?} is {width}px in a {column}px column", language.tag());
            }
        }
    }
    plx_ui::table::assert_no_fit_failures(&out);
}

#[test]
fn every_sentence_the_page_can_show_is_one_the_left_column_hangs_under() {
    use plx_appkit::watch_party::Here;
    let refusals = [
        Refusal::NotFound,
        Refusal::Full,
        Refusal::Locked,
        Refusal::InvalidCode,
        Refusal::RelayFull,
        Refusal::Unreachable,
        Refusal::Busy,
        Refusal::NotAllowed,
        Refusal::Other,
    ];
    let mut views = vec![outside(), PartyView { phase: Phase::Connecting, ..outside() }];
    views.extend(refusals.map(|refusal| PartyView { failure: Some(Failure { asked: Asked::Create, refusal }), ..outside() }));
    views.push(PartyView { failure: Some(Failure { asked: Asked::Relay, refusal: Refusal::Other }), ..outside() });
    for host in [true, false] {
        for here in [Here::NoMedia, Here::Looking, Here::Watching, Here::Away, Here::Mismatch { delta_ms: -134_000 }, Here::NoCopy] {
            views.push(room_page::room(host, here));
            views.push(PartyView { phase: Phase::Reconnecting, ..room_page::room(host, here) });
        }
    }
    for why in [
        WebAddressError::Form,
        WebAddressError::Malformed,
        WebAddressError::NoHost,
        WebAddressError::Userinfo,
        WebAddressError::BadPort,
        WebAddressError::HttpNotPrivate,
    ] {
        assert!(sentences(&outside()).contains(&relay_refusal(why).to_owned()), "{why:?}");
    }
    for view in views {
        let mut table = FormTable::page(BAND);
        table.set(party_form(&view, "7:26"), None);
        let said = sentences(&view);
        let ids: Vec<Option<RowId>> = (0..table.table.n_rows() as usize).map(|i| table.id_at(i).copied()).chain([None]).collect();
        for id in ids {
            let shown = row_sentence(&view, id).unwrap_or_else(|| sentence(&view).to_owned());
            assert!(said.contains(&shown), "{shown:?} on {id:?} is not measured");
        }
    }
}

mod room_page {
    use super::*;
    use plx_appkit::watch_party::{Here, Person, RoomClock, RoomMedia, Status};

    fn person(name: &str, you: bool, host: bool, status: Option<Status>) -> Person {
        Person { peer: name.to_lowercase(), name: name.to_owned(), you, host, status }
    }

    pub(super) fn room(host: bool, here: Here) -> PartyView {
        PartyView {
            phase: Phase::Room,
            code: "K7M-Q2X".to_owned(),
            host,
            people: vec![
                person("Sam", true, host, Some(Status::NotWatching)),
                person("Anna", false, !host, Some(Status::Playing)),
                person("Ben", false, false, Some(Status::Joining)),
            ],
            media: Some(RoomMedia { title: "Sintel".to_owned(), year: Some(2010), episode: None, duration_ms: Some(888_000) }),
            here,
            clock: Some(RoomClock { position_ms: 446_000, running: false, rate: 1.0, at_tick: 0 }),
            ..PartyView::default()
        }
    }

    fn ids(view: &PartyView) -> Vec<RowId> {
        let mut table = FormTable::page(BAND);
        table.set(party_form(view, "7:26"), None);
        (0..table.table.n_rows() as usize).filter_map(|i| table.id_at(i).copied()).collect()
    }

    #[test]
    fn a_guest_sees_the_way_back_the_people_and_leave_only() {
        assert_eq!(ids(&room(false, Here::Away)), [RowId::Watch, RowId::Person(0), RowId::Person(1), RowId::Leave]);
        assert_eq!(ids(&room(false, Here::Watching)), [RowId::Person(0), RowId::Person(1), RowId::Leave]);
        assert_eq!(ids(&room(false, Here::Mismatch { delta_ms: -134_000 })), [RowId::Mismatch, RowId::Person(0), RowId::Person(1), RowId::Leave]);
        assert_eq!(ids(&room(false, Here::NoCopy)), [RowId::SearchAgain, RowId::Person(0), RowId::Person(1), RowId::Leave]);
    }

    #[test]
    fn the_host_also_has_the_room_switches_and_end_last() {
        assert_eq!(
            ids(&room(true, Here::Watching)),
            [RowId::Person(0), RowId::Person(1), RowId::Control, RowId::Lock, RowId::Leave, RowId::End]
        );
    }

    #[test]
    fn end_room_carries_a_cross() {
        let mut table = FormTable::page(BAND);
        table.set(party_form(&room(true, Here::Watching), "7:26"), None);
        let rows: Vec<&Row> = table.table.sections.iter().flat_map(|section| section.rows.iter()).collect();
        let end = table.index_of(&RowId::End).expect("the host ends the room");
        assert_eq!(rows[end].licon, Some(plx_ui::icons::Icon::Close));
        assert!(rows[end].danger);
    }

    #[test]
    fn the_host_makes_host_only_of_another_person_who_is_in() {
        let host = room(true, Here::Watching);
        let flags: Vec<bool> = host.people.iter().map(|p| room::makes_host(&host, p)).collect();
        assert_eq!(flags, [false, true, false]);
        let guest = room(false, Here::Watching);
        assert!(guest.people.iter().all(|p| !room::makes_host(&guest, p)));
        assert_eq!(row_sentence(&host, Some(RowId::Person(1))), Some(msg::watch_party_make_host_sentence("Anna")));
        assert_eq!(row_sentence(&guest, Some(RowId::Person(1))), None);
        assert_eq!(row_sentence(&host, Some(RowId::End)).as_deref(), Some(msg::watch_party_end_sentence()));
    }

    #[test]
    fn the_switches_ask_for_the_opposite_of_the_room_s_rule() {
        let open = room(true, Here::Watching);
        assert_eq!(request_of(Act::Control, &open), Some(WatchPartyReq::EveryoneControls(true)));
        assert_eq!(request_of(Act::Lock, &open), Some(WatchPartyReq::Lock(true)));
        let set = PartyView { everyone_controls: true, locked: true, ..open };
        assert_eq!(request_of(Act::Control, &set), Some(WatchPartyReq::EveryoneControls(false)));
        assert_eq!(request_of(Act::Lock, &set), Some(WatchPartyReq::Lock(false)));
        assert_eq!(request_of(Act::SearchAgain, &set), Some(WatchPartyReq::SearchAgain));
        assert_eq!(request_of(Act::Mismatch, &set), None, "asked first");
        assert_eq!(request_of(Act::End, &set), Some(WatchPartyReq::End));
        assert_eq!(request_of(Act::Watch, &set), None, "the loop opens the copy");
        assert_eq!(request_of(Act::MakeHost(1), &set), None, "asked first");
    }

    #[test]
    fn the_page_opens_on_the_room_s_way_back_or_on_leave() {
        assert_eq!(room::opening_row(&room(false, Here::Away)), RowId::Watch);
        assert_eq!(room::opening_row(&room(false, Here::Mismatch { delta_ms: 1 })), RowId::Mismatch);
        assert_eq!(room::opening_row(&room(false, Here::NoCopy)), RowId::SearchAgain);
        assert_eq!(room::opening_row(&room(false, Here::Watching)), RowId::Leave);
        assert_eq!(room::opening_row(&room(true, Here::Watching)), RowId::Control, "a host never opens one Down from End room");
        assert_eq!(room::opening_row(&room(true, Here::Looking)), RowId::Control);
        assert_eq!(room::opening_row(&room(true, Here::Away)), RowId::Watch);
    }

    #[test]
    fn someone_leaving_keeps_the_focus_among_the_people() {
        let mut view = room(false, Here::Watching);
        assert_eq!(room::survivor(RowId::Person(2), &view), Some(RowId::Person(2)));
        view.people.pop();
        assert_eq!(room::survivor(RowId::Person(2), &view), Some(RowId::Person(1)), "the last person left, not Leave room");
        view.people.clear();
        assert_eq!(room::survivor(RowId::Person(0), &view), None);
        assert_eq!(room::survivor(RowId::Leave, &view), Some(RowId::Leave));
        assert_eq!(room::survivor(RowId::Watch, &view), None, "a way back that went away");
    }

    #[test]
    fn in_a_room_the_left_column_says_the_role_and_the_link() {
        let host = facts::in_room(&room(true, Here::Watching));
        assert_eq!((host[0].label, host[0].value.as_str(), host[0].dot), (msg::watch_party_fact_role(), msg::watch_party_role_host(), false));
        assert_eq!((host[1].label, host[1].value.as_str(), host[1].ink, host[1].dot), (msg::watch_party_fact_status(), msg::watch_party_connected(), theme::PRESENCE_ON, true));
        let guest = facts::in_room(&PartyView { phase: Phase::Reconnecting, ..room(false, Here::Watching) });
        assert_eq!(guest[0].value, msg::watch_party_role_guest());
        assert_eq!((guest[1].value.as_str(), guest[1].ink, guest[1].dot), (msg::watch_party_reconnecting(), theme::PRESENCE_WAIT, true));
        assert_eq!(room::CodeBlock::of(&room(true, Here::Watching)).facts, host);
    }

    #[test]
    fn the_lines_say_where_the_room_is_and_how_the_copy_differs() {
        assert_eq!(room::here_text(&room(false, Here::Away)), msg::watch_party_here_ready());
        assert_eq!(room::delta_text(-134_000), msg::watch_party_here_shorter("2:14"));
        assert_eq!(room::delta_text(134_000), msg::watch_party_here_longer("2:14"));
        assert_eq!(room_time(&room(false, Here::Away), 5_000), "7:26");
        assert_eq!(room::media_line(&room(false, Here::Away)).as_deref(), Some("Sintel"));
        let episode = plx_appkit::watch_party::Episode { show: "Pioneer One".to_owned(), season: Some(1), episode: Some(2) };
        let mut series = room(false, Here::Away);
        series.media = Some(RoomMedia { title: "The Man".to_owned(), year: Some(2010), episode: Some(episode), duration_ms: None });
        assert_eq!(room::media_line(&series).as_deref(), Some("Pioneer One · The Man"));
        assert_eq!(room::card_line(&series, "7:26"), format!("{} · 7:26", msg::watch_party_here_ready()), "an episode's year says nothing");
        assert_eq!(room::person_label(&room(false, Here::Away).people[0]), msg::watch_party_you("Sam"));
    }

    #[test]
    fn the_host_carries_a_star_in_the_icon_column() {
        assert_eq!(room::person_label(&room(false, Here::Away).people[1]), "Anna");
        let mut table = FormTable::page(BAND);
        table.set(party_form(&room(false, Here::Away), "7:26"), None);
        let rows: Vec<&plx_ui::table::Row> = table.table.sections.iter().flat_map(|section| section.rows.iter()).collect();
        let icon_of = |label: &str| rows.iter().find(|row| row.label == label).map(|row| row.licon);
        assert_eq!(icon_of("Anna"), Some(Some(plx_ui::icons::Icon::Star)));
        assert_eq!(icon_of(&msg::watch_party_you("Sam")), Some(None));
        assert!(rows.iter().all(|row| row.badges.is_empty()), "no row carries a badge");
    }

    fn card(view: &PartyView) -> (Option<RowId>, String, String, Option<plx_ui::icons::Icon>, bool) {
        let mut table = FormTable::page(BAND);
        table.set(party_form(view, "7:26"), None);
        let row = &table.table.sections[0].rows[0];
        (table.id_at(0).copied(), row.label.clone(), row.detail.clone(), row.licon, row.selectable())
    }

    #[test]
    fn now_playing_is_one_card_that_does_its_own_action() {
        use plx_ui::icons::Icon;
        let year_and = |part: &str, time: bool| if time { format!("2010 · {part} · 7:26") } else { format!("2010 · {part}") };
        assert_eq!(
            card(&room(false, Here::Away)),
            (Some(RowId::Watch), "Sintel".to_owned(), year_and(msg::watch_party_here_ready(), true), Some(Icon::Play), true)
        );
        assert_eq!(
            card(&room(false, Here::Mismatch { delta_ms: 20_000 })),
            (Some(RowId::Mismatch), "Sintel".to_owned(), year_and(&msg::watch_party_here_longer("0:20"), true), Some(Icon::Play), true)
        );
        assert_eq!(
            card(&room(false, Here::NoCopy)),
            (Some(RowId::SearchAgain), "Sintel".to_owned(), format!("2010 · {} · {}", msg::watch_party_here_no_copy(), msg::watch_party_search_again()), Some(Icon::Search), true)
        );
        assert_eq!(
            card(&room(false, Here::Watching)),
            (None, "Sintel".to_owned(), year_and(msg::watch_party_here_watching(), false), None, false),
            "nothing to do while it plays here: an inert row, no stop"
        );
        let nothing = PartyView { media: None, ..room(true, Here::NoMedia) };
        assert_eq!(card(&nothing), (None, msg::watch_party_here_nothing_host().to_owned(), String::new(), None, false));
    }
}

mod join_page {
    use super::*;
    use plx_appkit::watch_party::Here;
    use plx_machine::machine::{FocusRead, PressRead, Tick};
    use plx_machine::present::Present;
    use plx_ui::fixture::FixtureMeasure;

    fn pops_over(view: PartyView, ticks: usize) -> usize {
        static MEASURE: FixtureMeasure = FixtureMeasure;
        let mut inputs = crate::registry::publication_fixture().clone();
        inputs.watch_party = std::sync::Arc::new(view);
        let inputs: &'static crate::registry::ScreenInputs = Box::leak(Box::new(inputs));
        let cx = Cx {
            views: crate::registry::InnerViews::new(plx_data::stores::browse::DirectoryView::empty_for_test(), inputs),
            tick: Tick::default(),
            measure: &MEASURE,
            press: PressRead::default(),
            modal: Default::default(),
            page_image: Default::default(),
            hold_hint: Default::default(),
            focus: FocusRead::default(),
            owner: plx_machine::machine::InputOwner::Entry(EntryId(0)),
        };
        let mut page = JoinPage::new(EntryId(0));
        let mut out = Vec::new();
        let mut present = Present::new();
        for _ in 0..ticks {
            let mut fx = Effects::new(&mut out, MachineId::Instance(InstanceId(0)), &mut present);
            page.step(&ScreenEvent::Tick(Tick { ms: 16, dt_us: 16_000 }), &cx, &mut fx);
        }
        out.iter().filter(|stamped| matches!(stamped.fx, Fx::Nav(NavOp::Pop))).count()
    }

    fn cx_of(view: PartyView) -> Cx<'static, InnerHost> {
        static MEASURE: FixtureMeasure = FixtureMeasure;
        let mut inputs = crate::registry::publication_fixture().clone();
        inputs.watch_party = std::sync::Arc::new(view);
        let inputs: &'static crate::registry::ScreenInputs = Box::leak(Box::new(inputs));
        Cx {
            views: crate::registry::InnerViews::new(plx_data::stores::browse::DirectoryView::empty_for_test(), inputs),
            tick: Tick::default(),
            measure: &MEASURE,
            press: PressRead::default(),
            modal: Default::default(),
            page_image: Default::default(),
            hold_hint: Default::default(),
            focus: FocusRead::default(),
            owner: plx_machine::machine::InputOwner::Entry(EntryId(0)),
        }
    }

    fn tick_once<M>(page: &mut M, view: PartyView) -> (Vec<plx_machine::machine::Stamped<InnerHost>>, bool)
    where
        M: Machine<InnerHost, Ev = ScreenEvent<InnerHost>>,
    {
        let cx = cx_of(view);
        let mut out = Vec::new();
        let mut present = Present::new();
        let before = present.damage_epoch();
        {
            let mut fx = Effects::new(&mut out, MachineId::Instance(InstanceId(0)), &mut present);
            page.step(&ScreenEvent::Tick(Tick { ms: 16, dt_us: 16_000 }), &cx, &mut fx);
        }
        let damaged = present.damage_epoch() != before;
        (out, damaged)
    }

    fn ticked(page: &mut PartyPage, view: PartyView) -> Vec<u32> {
        tick_once(page, view)
            .0
            .into_iter()
            .filter_map(|stamped| match stamped.fx {
                Fx::Deliver(_, Delivery::Screen(ScreenEvent::Enter(Enter::Fresh { focus: FocusTarget::Elem(key) }))) => Some(key.elem),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn the_left_column_hangs_md_under_two_lines_of_english() {
        use plx_base::fontcov::advances::ShippedMeasure;
        use plx_os::i18n::{language_on_this_thread_for_test, SHIPPED};
        let english = SHIPPED.into_iter().find(|language| language.tag() == "en").expect("English ships");
        let _guard = language_on_this_thread_for_test(english);
        let layout = RouteLayout::screen();
        let copy = layout.narrative_copy_frame(true, msg::watch_party_title(), layout.action.y, &ShippedMeasure);
        let two_lines = copy.y + 2.0 * (plx_ui::route_screen::COPY_SIZE as f32 + theme::space::XS) + theme::space::MD;
        for view in [outside(), super::room_page::room(true, Here::Away)] {
            let mut page = PartyPage::new(EntryId(0), crate::registry::publication_fixture());
            tick_once(&mut page, view);
            let slot = page.view().header.picture_slot(&ShippedMeasure);
            assert_eq!(slot.y, two_lines);
            assert!(slot.y < plx_ui::route_screen::PICTURE_TOP);
        }
    }

    #[test]
    fn watch_with_the_room_names_the_copy_it_plays() {
        let mut page = PartyPage::new(EntryId(0), crate::registry::publication_fixture());
        let view = PartyView { chosen_key: Some("11571".to_owned()), ..super::room_page::room(false, Here::Away) };
        tick_once(&mut page, view.clone());
        let cx = cx_of(view);
        let watch = row_key(&page, RowId::Watch);
        let leave = row_key(&page, RowId::Leave);
        assert_eq!(Focusable::<InnerHost>::a11y(&page, &watch, &cx).and_then(|a| a.subject).as_deref(), Some("11571"));
        assert_eq!(Focusable::<InnerHost>::a11y(&page, &leave, &cx).and_then(|a| a.subject), None, "leaving plays nothing");
    }

    #[test]
    fn the_page_repaints_when_the_room_changes_and_only_then() {
        let mut page = PartyPage::new(EntryId(0), crate::registry::publication_fixture());
        let view = super::room_page::room(false, Here::Watching);
        assert!(tick_once(&mut page, view.clone()).1, "the room arriving");
        assert!(!tick_once(&mut page, view.clone()).1, "nothing new");
        let mut later = view;
        later.people.pop();
        assert!(tick_once(&mut page, later).1, "someone left");
    }

    #[test]
    fn the_room_s_clock_does_not_scroll_the_page_back_to_the_top() {
        use plx_appkit::watch_party::{Person, Status};
        let mut page = PartyPage::new(EntryId(0), crate::registry::publication_fixture());
        let mut crowd = super::room_page::room(false, Here::Watching);
        for n in 0..14 {
            crowd.people.push(Person { peer: format!("p{n}"), name: format!("Guest {n}"), you: false, host: false, status: Some(Status::Playing) });
        }
        tick_once(&mut page, crowd.clone());
        page.form.table.sel = page.form.index_of(&RowId::Person(16)).expect("the last person") as i32;
        for _ in 0..120 {
            tick_once(&mut page, crowd.clone());
        }
        let scrolled = page.form.table.scroll_pos();
        assert!(scrolled > 0.0, "the list scrolled down to the last person");
        if let Some(clock) = crowd.clock.as_mut() {
            clock.position_ms += 1_000;
        }
        tick_once(&mut page, crowd);
        assert!((page.form.table.scroll_pos() - scrolled).abs() < 1.0, "{scrolled} then {}", page.form.table.scroll_pos());
    }

    fn step_on(page: &mut PartyPage, view: &PartyView, event: ScreenEvent<InnerHost>) -> Vec<Fx<InnerHost>> {
        let cx = cx_of(view.clone());
        let mut out = Vec::new();
        let mut present = Present::new();
        page.step(&event, &cx, &mut Effects::new(&mut out, MachineId::Instance(InstanceId(0)), &mut present));
        out.into_iter().map(|stamped| stamped.fx).collect()
    }

    fn typed_in(kind: InputKind<u32>) -> ScreenEvent<InnerHost> {
        ScreenEvent::Input(InputEvent { at: Tick::default(), source: plx_machine::machine::Source::Script, kind })
    }

    fn text(edit: TextEdit) -> ScreenEvent<InnerHost> {
        typed_in(InputKind::Text(edit))
    }

    fn press(key: Key) -> ScreenEvent<InnerHost> {
        typed_in(InputKind::Key { key, sym: 0, wcode: 0, edge: Edge::Down, at_edge: false })
    }

    fn keyboards(emitted: &[Fx<InnerHost>]) -> Vec<bool> {
        emitted.iter().filter_map(|fx| match fx { Fx::Deliver(_, Delivery::Keyboard { up }) => Some(*up), _ => None }).collect()
    }

    fn relays(emitted: &[Fx<InnerHost>]) -> Vec<Option<String>> {
        emitted
            .iter()
            .filter_map(|fx| match fx {
                Fx::App(AppFx::WatchParty(WatchPartyReq::UseRelay { base })) => Some(base.clone()),
                _ => None,
            })
            .collect()
    }

    fn relay_detail(page: &PartyPage) -> String {
        let row = page.form.index_of(&RowId::Relay).expect("the relay row");
        page.form.table.sections.iter().flat_map(|section| section.rows.iter()).nth(row).expect("its row").detail.clone()
    }

    fn page_on_relay(view: &PartyView) -> PartyPage {
        let mut page = PartyPage::new(EntryId(0), &{
            let mut inputs = crate::registry::publication_fixture().clone();
            inputs.watch_party = std::sync::Arc::new(view.clone());
            inputs
        });
        let elem = row_key(&page, RowId::Relay);
        let to = FocusKey { entry: EntryId(0), elem };
        page.form.table.sel = page.form.index_of(&RowId::Relay).expect("the relay row") as i32;
        page.state.sel = RowKey(to.elem);
        page.follow_row();
        page
    }

    #[test]
    fn the_relay_row_types_an_address_and_ok_sends_it() {
        let view = outside();
        let mut page = page_on_relay(&view);
        assert_eq!(relay_detail(&page), msg::watch_party_relay_hint());
        let row = row_key(&page, RowId::Relay);
        assert_eq!(keyboards(&step_on(&mut page, &view, ScreenEvent::Activate(row))), [true]);
        assert_eq!(relay_detail(&page), "|");
        step_on(&mut page, &view, text(TextEdit::Commit("https://relay.example.com/".into())));
        assert_eq!(relay_detail(&page), "https://relay.example.com/|");
        tick_once(&mut page, PartyView { name: "Ann".to_owned(), ..view.clone() });
        assert_eq!(relay_detail(&page), "https://relay.example.com/|", "a view that changes meanwhile keeps the text");
        let emitted = step_on(&mut page, &view, press(Key::Ok));
        assert_eq!(keyboards(&emitted), [false]);
        assert_eq!(relays(&emitted), [Some("https://relay.example.com".to_owned())]);
        let own = PartyView { relay: Some("https://relay.example.com".to_owned()), ..view };
        tick_once(&mut page, own);
        assert_eq!(relay_detail(&page), "https://relay.example.com");
    }

    #[test]
    fn an_address_that_could_not_be_saved_is_still_in_the_field_to_try_again() {
        let view = outside();
        let mut page = page_on_relay(&view);
        let row = row_key(&page, RowId::Relay);
        step_on(&mut page, &view, ScreenEvent::Activate(row));
        step_on(&mut page, &view, text(TextEdit::Commit("https://relay.example.com".into())));
        step_on(&mut page, &view, press(Key::Ok));
        let unsaved = PartyView { failure: Some(Failure { asked: Asked::Relay, refusal: Refusal::Other }), ..outside() };
        tick_once(&mut page, unsaved.clone());
        assert_eq!(page.follow.text(), msg::settings_playback_save_failed());
        assert_eq!(relay_detail(&page), msg::watch_party_relay_hint(), "the row shows what is stored");
        step_on(&mut page, &unsaved, ScreenEvent::Activate(row));
        assert_eq!(relay_detail(&page), "https://relay.example.com|");
        assert_eq!(relays(&step_on(&mut page, &unsaved, press(Key::Ok))), [Some("https://relay.example.com".to_owned())]);
    }

    #[test]
    fn an_empty_address_goes_back_to_the_public_relays() {
        let view = PartyView { relay: Some("https://relay.example.com".to_owned()), ..outside() };
        let mut page = page_on_relay(&view);
        let row = row_key(&page, RowId::Relay);
        step_on(&mut page, &view, ScreenEvent::Activate(row));
        assert_eq!(relay_detail(&page), "https://relay.example.com|", "the field opens on the address in use");
        step_on(&mut page, &view, text(TextEdit::Clear));
        assert_eq!(relays(&step_on(&mut page, &view, press(Key::Ok))), [None]);
    }

    #[test]
    fn a_refused_address_says_why_and_keeps_the_keyboard_up_to_correct_it() {
        let view = outside();
        for (typed, said) in [
            ("relay.example.com", msg::watch_party_relay_form()),
            ("http://relay.example.com", msg::settings_hud_address_lan()),
        ] {
            let mut page = page_on_relay(&view);
            let row = row_key(&page, RowId::Relay);
            step_on(&mut page, &view, ScreenEvent::Activate(row));
            step_on(&mut page, &view, text(TextEdit::Commit(typed.into())));
            let emitted = step_on(&mut page, &view, press(Key::Ok));
            assert!(keyboards(&emitted).is_empty() && relays(&emitted).is_empty(), "{typed}: nothing is stored, the field stays open");
            assert_eq!(page.relay_error.map(relay_refusal), Some(said));
            assert_eq!(relay_detail(&page), format!("{typed}|"));
            step_on(&mut page, &view, text(TextEdit::Backspace));
            assert_eq!(page.relay_error, None, "an edit clears it");
            step_on(&mut page, &view, press(Key::Ok));
            step_on(&mut page, &view, typed_in(InputKind::SystemKeyboard(false)));
            assert!(page.relay_error.is_some(), "the television's own close leaves the reason on screen");
            assert_eq!(relay_detail(&page), msg::watch_party_relay_hint());
            let create = FocusKey { entry: EntryId(0), elem: row_key(&page, RowId::Create) };
            step_on(&mut page, &view, ScreenEvent::FocusMoved { from: None, to: create, by: plx_machine::machine::By::Dir });
            assert_eq!(page.relay_error, None);
        }
    }

    #[test]
    fn an_address_is_the_viewer_s_text_and_the_hint_the_app_s() {
        use plx_ui::table::Origin;
        let origin = |page: &PartyPage| {
            let row = page.form.index_of(&RowId::Relay).expect("the relay row");
            page.form.table.sections.iter().flat_map(|section| section.rows.iter()).nth(row).expect("its row").detail_origin
        };
        let mut page = page_on_relay(&outside());
        assert_eq!(origin(&page), Origin::App);
        let row = row_key(&page, RowId::Relay);
        step_on(&mut page, &outside(), ScreenEvent::Activate(row));
        assert_eq!(origin(&page), Origin::Server);
        let own = PartyView { relay: Some("https://relay.example.com".to_owned()), ..outside() };
        assert_eq!(origin(&page_on_relay(&own)), Origin::Server);
    }

    #[test]
    fn a_pointer_press_while_typing_only_puts_the_keyboard_down() {
        let view = PartyView { notice_due: false, ..outside() };
        let mut page = page_on_relay(&view);
        let row = row_key(&page, RowId::Relay);
        let create = row_key(&page, RowId::Create);
        step_on(&mut page, &view, ScreenEvent::Activate(row));
        step_on(&mut page, &view, text(TextEdit::Commit("relay.example.com".into())));
        step_on(&mut page, &view, press(Key::Ok));
        let emitted = step_on(&mut page, &view, ScreenEvent::Activate(row));
        assert!(keyboards(&emitted).is_empty(), "the open field is not raised again");
        assert!(page.relay_error.is_some() && relay_detail(&page) == "relay.example.com|", "its text and the reason stay");
        let to = FocusKey { entry: EntryId(0), elem: create };
        step_on(&mut page, &view, ScreenEvent::FocusMoved { from: None, to, by: plx_machine::machine::By::Dir });
        let creates = |emitted: &[Fx<InnerHost>]| emitted.iter().any(|fx| matches!(fx, Fx::App(AppFx::WatchParty(WatchPartyReq::Create))));
        let emitted = step_on(&mut page, &view, ScreenEvent::Activate(create));
        assert_eq!(keyboards(&emitted), [false]);
        assert!(!creates(&emitted) && relays(&emitted).is_empty(), "no room on a relay other than the one being typed");
        assert_eq!((relay_detail(&page).as_str(), page.form.selected_id()), (msg::watch_party_relay_hint(), Some(&RowId::Create)));
        assert!(creates(&step_on(&mut page, &view, ScreenEvent::Activate(create))), "the next press creates");
    }

    #[test]
    fn back_a_page_that_goes_and_a_room_put_the_keyboard_down_and_store_nothing() {
        let view = outside();
        let room = super::room_page::room(false, Here::Away);
        type Close = fn(&mut PartyPage, &PartyView) -> Vec<Fx<InnerHost>>;
        let ways: [(&str, Close); 4] = [
            ("back", |page, view| step_on(page, view, press(Key::Back))),
            ("suspend", |page, view| step_on(page, view, ScreenEvent::Suspend)),
            ("cover", |page, view| step_on(page, view, ScreenEvent::Cover)),
            ("room", |page, view| step_on(page, view, ScreenEvent::Tick(Tick { ms: 16, dt_us: 16_000 }))),
        ];
        for (way, close) in ways {
            let mut page = page_on_relay(&view);
            let row = row_key(&page, RowId::Relay);
            step_on(&mut page, &view, ScreenEvent::Activate(row));
            step_on(&mut page, &view, text(TextEdit::Commit("https://relay.example.com".into())));
            let emitted = close(&mut page, if way == "room" { &room } else { &view });
            assert_eq!((keyboards(&emitted), relays(&emitted)), (vec![false], vec![]), "{way}");
            assert!(!page.state.relay.is_open(), "{way}");
        }
        let mut page = page_on_relay(&view);
        let row = row_key(&page, RowId::Relay);
        step_on(&mut page, &view, ScreenEvent::Activate(row));
        let emitted = step_on(&mut page, &view, typed_in(InputKind::SystemKeyboard(false)));
        assert!(keyboards(&emitted).is_empty() && !page.state.relay.is_open(), "the television's own close is not echoed back");
    }

    #[test]
    fn joining_is_painted_when_the_room_starts_to_connect() {
        let mut page = JoinPage::new(EntryId(0));
        page.sent = Some("K7MQ2X".to_owned());
        tick_once(&mut page, outside());
        let connecting = PartyView { phase: Phase::Connecting, ..outside() };
        assert!(tick_once(&mut page, connecting.clone()).1, "Joining… shows");
        assert!(!tick_once(&mut page, connecting).1);
    }

    #[test]
    fn a_refusal_from_an_earlier_visit_is_not_said_when_the_page_opens() {
        use plx_appkit::watch_party::{Asked, Failure, Refusal};
        let earlier = PartyView { failure: Some(Failure { asked: Asked::Join, refusal: Refusal::NotFound }), ..outside() };
        let mut page = JoinPage::new(EntryId(0));
        tick_once(&mut page, earlier.clone());
        assert_eq!(page.said, None);
        page.sent = Some("K7MQ2X".to_owned());
        page.asked = true;
        tick_once(&mut page, earlier);
        assert_eq!(page.said, Some(msg::watch_party_refused_not_found()), "a refusal of this visit's own join is");
    }

    fn row_key(page: &PartyPage, id: RowId) -> u32 {
        page.form.index_of(&id).and_then(|index| page.form.key_at(index)).expect("the row is on the page").0
    }

    #[test]
    fn a_copy_found_after_the_room_opened_takes_the_focus_the_page_gave() {
        let inputs = crate::registry::publication_fixture();
        let mut page = PartyPage::new(EntryId(0), inputs);
        assert!(ticked(&mut page, super::room_page::room(false, Here::Looking)).len() <= 1);
        assert_eq!(page.form.selected_id(), Some(&RowId::Leave));
        let moved = ticked(&mut page, super::room_page::room(false, Here::Away));
        assert_eq!(moved, vec![row_key(&page, RowId::Watch)], "the way back once the copy is there");
        assert_eq!(page.form.selected_id(), Some(&RowId::Watch));

        let mut moved_away = PartyPage::new(EntryId(0), inputs);
        ticked(&mut moved_away, super::room_page::room(false, Here::Looking));
        let person = moved_away.form.index_of(&RowId::Person(0)).expect("a person row");
        moved_away.form.table.sel = person as i32;
        assert!(ticked(&mut moved_away, super::room_page::room(false, Here::Away)).is_empty(), "a row the viewer chose stays");

        let mut on_anna = PartyPage::new(EntryId(0), inputs);
        let mut three = super::room_page::room(false, Here::Watching);
        three.people[2].status = Some(plx_appkit::watch_party::Status::Playing);
        ticked(&mut on_anna, three.clone());
        on_anna.form.table.sel = on_anna.form.index_of(&RowId::Person(2)).expect("Ben's row") as i32;
        three.people.pop();
        let moved = ticked(&mut on_anna, three);
        assert_eq!(moved, vec![row_key(&on_anna, RowId::Person(1))], "Ben left: the focus stays among the people");

        let mut asked = PartyPage::new(EntryId(0), inputs);
        ticked(&mut asked, super::room_page::room(true, Here::Looking));
        asked.asking = Some(Ask::MakeHost("anna".to_owned()));
        assert!(ticked(&mut asked, super::room_page::room(true, Here::Away)).is_empty(), "never from under a question");
    }

    fn sent(out: &[plx_machine::machine::Stamped<InnerHost>]) -> Vec<WatchPartyReq> {
        out.iter()
            .filter_map(|stamped| match &stamped.fx {
                Fx::App(AppFx::WatchParty(request)) => Some(request.clone()),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn the_card_of_a_copy_of_another_length_asks_before_it_plays() {
        let view = super::room_page::room(false, Here::Mismatch { delta_ms: 134_000 });
        let cx = cx_of(view.clone());
        for (yes, answer) in [(true, WatchPartyReq::AcceptMismatch), (false, WatchPartyReq::DeclineMismatch)] {
            let mut page = PartyPage::new(EntryId(0), crate::registry::publication_fixture());
            tick_once(&mut page, view.clone());
            let card = row_key(&page, RowId::Mismatch);
            let mut out = Vec::new();
            let mut present = Present::new();
            let mut fx = Effects::new(&mut out, MachineId::Instance(InstanceId(0)), &mut present);
            page.step(&ScreenEvent::Activate(card), &cx, &mut fx);
            assert_eq!(page.asking, Some(Ask::Mismatch(134_000)));
            assert!(page.prompt().is_open());
            page.answer(yes, &mut fx);
            drop(fx);
            assert_eq!(sent(&out), [answer], "one request, after the answer");
            assert!(page.asking.is_none());
        }
    }

    fn watches(out: &[plx_machine::machine::Stamped<InnerHost>]) -> usize {
        out.iter().filter(|stamped| matches!(stamped.fx, Fx::App(AppFx::Loop(crate::registry::LoopReq::WatchWithRoom)))).count()
    }

    fn answered(yes: bool) -> PartyPage {
        let asked = super::room_page::room(false, Here::Mismatch { delta_ms: 134_000 });
        let mut page = PartyPage::new(EntryId(0), crate::registry::publication_fixture());
        tick_once(&mut page, asked.clone());
        let card = row_key(&page, RowId::Mismatch);
        let mut out = Vec::new();
        let mut present = Present::new();
        let mut fx = Effects::new(&mut out, MachineId::Instance(InstanceId(0)), &mut present);
        page.step(&ScreenEvent::Activate(card), &cx_of(asked), &mut fx);
        page.answer(yes, &mut fx);
        drop(fx);
        assert_eq!(watches(&out), 0, "nothing opens before the room takes the copy");
        page
    }

    #[test]
    fn an_answer_leaves_the_opening_to_the_room() {
        for yes in [true, false] {
            let mut page = answered(yes);
            for here in [Here::Looking, Here::Away, Here::Away] {
                assert_eq!(watches(&tick_once(&mut page, super::room_page::room(false, here)).0), 0, "{yes} {here:?}");
            }
        }
    }

    #[test]
    fn landing_in_the_room_leaves_the_join_page_once_while_it_is_still_on_screen() {
        assert_eq!(pops_over(super::room_page::room(false, Here::Away), 3), 1);
        assert_eq!(pops_over(outside(), 3), 0);
    }
}
