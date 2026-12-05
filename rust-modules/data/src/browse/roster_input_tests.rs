//! S4 core input/publication contracts. These synthetic slots deliberately have NO clients.
use super::*;
use crate::stores::browse::BrowseStore;

fn description(name: &str, owned: bool, home: bool, owner_id: i64) -> &'static plx_plex::plex::ServerFacts {
    Box::leak(Box::new(plx_plex::plex::ServerFacts {
        name: name.into(), handle: if owned { String::new() } else { "friend".into() },
        owned, home, owner_id,
    }))
}
fn fill(keys: &mut ClientKeys, current: ServerId, facts: Option<&'static plx_plex::plex::ServerFacts>) {
    keys.refill_roster(current, 1, 1, [ServerId::from_raw(61), ServerId::from_raw(62)],
        |_| None, |_| facts, |_| None);
}
fn input<'a>(keys: &'a ClientKeys, session: &'a plx_plex::plex::session::Session) -> BrowseRosterInput<'a> {
    BrowseRosterInput { tenure: 0, keys, session, visible_generation: 0, settled: false, profile_key: "profile", seat: &plx_plex::plex::session::Seat::Unseated, live_tv_channels: 0, live_tv_source: None }
}

#[test]
fn all_registered_slots_survive_without_clients_and_missing_current_has_no_fallback() {
    let mut keys = ClientKeys::default();
    fill(&mut keys, ServerId::from_raw(99), None);
    let session = Default::default();
    let mut state = BrowseState::default();
    assert!(state.sync_roster_owned(&input(&keys, &session)).changed);
    assert_eq!(state.sources().len(), 2);
    assert!(state.sources().iter().all(|source| source.owned && source.client_key.is_none()));
    assert_eq!(state.cur_source_idx(keys.current()), None);
    let adapter = Arc::new(BrowseAdapter::default());
    let mut jobs = Vec::new();
    state.controlled_discover_owned(&adapter, &keys, &mut jobs);
    assert!(jobs.is_empty(), "no client means no admission or speculative claim");
    assert!(!adapter.src_fetching.busy());
}

#[test]
fn facts_only_capture_notices_once_reuses_strings_and_retains_old_publication() {
    let mut keys = ClientKeys::default();
    let first = description("Server long enough for reuse", false, false, 42);
    fill(&mut keys, ServerId::from_raw(61), Some(first));
    let session = Default::default();
    let mut store = BrowseStore::default();
    let mut snapshot = view::DirectorySnapshot::default();
    store.capture_directory(&mut snapshot, &input(&keys, &session));
    assert!(store.take_notice().is_some());
    let old = snapshot.clone();
    let old_name = old.view().sources()[0].1.name.clone();
    assert_eq!(old.view().sources()[0].1.handle, "friend");

    let generation = store.gen();
    store.capture_directory(&mut snapshot, &input(&keys, &session));
    assert!(store.take_notice().is_none());
    assert_eq!(store.gen(), generation);
    assert!(snapshot.same_publication(&old));
    // Same generations on purpose: actual content, not generation hints, controls publication.
    fill(&mut keys, ServerId::from_raw(61), Some(description("Server long enough for reuse", true, false, 0)));
    store.capture_directory(&mut snapshot, &input(&keys, &session));
    assert!(store.take_notice().is_some());
    assert!(!snapshot.same_publication(&old));
    assert_eq!(old.view().sources()[0].1.name, old_name);
    assert_eq!(snapshot.view().sources()[0].1.name, old_name);
    assert_eq!(old.view().sources()[0].1.handle, "friend");
    assert_eq!(snapshot.view().sources()[0].1.handle, "");
    store.capture_directory(&mut snapshot, &input(&keys, &session));
    assert!(store.take_notice().is_none());
}

#[test]
fn current_only_capture_is_a_publication_and_unchanged_capture_is_quiet() {
    let mut keys = ClientKeys::default();
    fill(&mut keys, ServerId::from_raw(61), None);
    let session = Default::default();
    let mut store = BrowseStore::default();
    let mut snapshot = view::DirectorySnapshot::default();
    store.capture_directory(&mut snapshot, &input(&keys, &session));
    let _ = store.take_notice();
    let old = snapshot.clone();
    fill(&mut keys, ServerId::from_raw(62), None);
    store.capture_directory(&mut snapshot, &input(&keys, &session));
    assert!(store.take_notice().is_some());
    assert!(!snapshot.same_publication(&old));
    assert_eq!(old.view().source().unwrap().0, ServerId::from_raw(61));
    assert_eq!(snapshot.view().source().unwrap().0, ServerId::from_raw(62));
    store.capture_directory(&mut snapshot, &input(&keys, &session));
    assert!(store.take_notice().is_none());
}

#[test]
fn settled_is_not_inferred_from_an_empty_session_and_description_removal_restores_browse_fallback() {
    let mut keys = ClientKeys::default();
    fill(&mut keys, ServerId::from_raw(61), Some(description("Shared", false, false, 42)));
    let session = Default::default();
    let mut state = BrowseState::default();
    let mut supplied = input(&keys, &session);
    state.sync_roster_owned(&supplied);
    assert!(!state.session_settled);
    supplied.settled = true;
    assert!(state.discovery_needs_pump(&BrowseAdapter::default(), &supplied));
    state.sync_roster_owned(&supplied);
    assert!(state.session_settled);
    fill(&mut keys, ServerId::from_raw(61), None);
    state.sync_roster_owned(&input(&keys, &session));
    assert!(state.sources().iter().all(|source| source.owned && source.household && !source.home));
}

#[test]
fn retained_source_string_capacities_do_not_move_on_unchanged_sync() {
    let mut keys = ClientKeys::default();
    fill(&mut keys, ServerId::from_raw(61), Some(description("Retained", false, false, 42)));
    let session = Default::default();
    let mut state = BrowseState::default();
    let supplied = input(&keys, &session);
    state.sync_roster_owned(&supplied);
    let source = &state.sources()[0];
    let pointers = (source.name.as_ptr(), source.handle.as_ptr(), state.sources.as_ptr());
    for _ in 0..16 {
        assert!(!state.sync_roster_owned(&supplied).changed);
        let source = &state.sources()[0];
        assert_eq!((source.name.as_ptr(), source.handle.as_ptr(), state.sources.as_ptr()), pointers);
    }
}

#[test]
fn late_household_evidence_without_fact_generation_move_regrades_the_whole_pin_table() {
    let mut keys = ClientKeys::default();
    let family = description("Family", false, false, 42);
    let outsider = description("Outsider", false, false, 99);
    keys.refill_roster(ServerId::from_raw(61), 1, 1,
        [ServerId::from_raw(61), ServerId::from_raw(62)], |_| None,
        |sid| Some(if sid == ServerId::from_raw(61) { family } else { outsider }), |_| None);
    let mut session = plx_plex::plex::session::Session::default();
    let mut state = BrowseState::default();
    state.sync_roster_owned(&input(&keys, &session));
    state.append_sections_with(0, vec![(1, "Family films".into(), SecKind::Movie)], &session, "profile");
    state.append_sections_with(1, vec![(1, "Shared films".into(), SecKind::Movie)], &session, "profile");
    assert!(!state.sources()[0].household);
    session.home_users.push(serde_json::from_value(serde_json::json!({
        "id": 42, "uuid": "household", "title": "Household", "thumb": "",
        "admin": true, "restricted": false, "protected": false
    })).unwrap());
    let mut supplied = input(&keys, &session);
    supplied.settled = true;
    assert!(state.discovery_needs_pump(&BrowseAdapter::default(), &supplied));
    assert!(state.sync_roster_owned(&supplied).changed);
    assert!(state.sources()[0].household);
    assert!(!state.sources()[1].household);
    assert!(state.sections()[0].pinned);
    assert!(!state.sections()[1].pinned, "whole-table default follows late household evidence");
    assert!(!state.sync_roster_owned(&supplied).changed);
}

// ---- Frame-0 CachedServerCatalog seeding, live reconciliation, and catalog export ------------

fn settled_input<'a>(
    keys: &'a ClientKeys,
    session: &'a plx_plex::plex::session::Session,
    profile_key: &'a str,
    seat: &'a plx_plex::plex::session::Seat,
) -> BrowseRosterInput<'a> {
    BrowseRosterInput {
        tenure: 0,
        keys,
        session,
        visible_generation: 0,
        settled: true,
        profile_key,
        seat,
        live_tv_channels: 0,
        live_tv_source: None,
    }
}

fn seated_owner(session: &plx_plex::plex::session::Session, user: &str) -> plx_plex::plex::session::Seat {
    plx_plex::plex::session::Seat::Seated {
        user: user.to_owned(),
        stamp: plx_plex::plex::session::account_stamp(session),
    }
}

fn keys_with_machine(machine_id: &str) -> ClientKeys {
    use plx_plex::plex::{ClientFacts, ClientKey};
    ClientKeys::captured(
        ServerId::from_raw(61),
        1,
        1,
        [(
            ServerId::from_raw(61),
            Some(ClientKey { instance: 1, token: 1, grant: 1 }),
            ClientFacts {
                machine_id: machine_id.to_owned(),
                described: None,
                source: None,
                stream_allowed: true,
            },
        )],
    )
}

#[test]
fn sync_roster_seeds_sections_from_cached_server_catalog_on_frame_zero_and_still_queries_pms() {
    use plx_plex::plex::session::prefs::put_own_server_catalog;
    use plx_plex::plex::session::{CachedSection, CachedServerCatalog, Session};

    let mut session = Session { client_id: "cid".into(), account_token: "acct".into(), ..Default::default() };
    let stamp = plx_plex::plex::session::account_stamp(&session);
    assert!(put_own_server_catalog(
        &mut session.prefs.profile_prefs,
        "",
        &stamp,
        vec![CachedServerCatalog {
            machine_id: "m1".into(),
            sections: vec![
                CachedSection { key: 1, title: "Movies".into(), kind: "movie".into() },
                CachedSection { key: 2, title: "TV Shows".into(), kind: "show".into() },
            ],
            live_tv_channels: Some(12),
        }],
    ));
    let keys = keys_with_machine("m1");
    let mut store = BrowseStore::default();
    let mut snapshot = view::DirectorySnapshot::default();
    let seat = seated_owner(&session, "");
    let inp = settled_input(&keys, &session, "", &seat);

    store.capture_directory(&mut snapshot, &inp);
    let view = snapshot.view();
    assert_eq!(view.section_count(), 2, "Frame 0 seeds both cached sections");
    assert!(view.preferred(SecKind::Movie).is_some());
    assert!(view.preferred(SecKind::Show).is_some());

    let mut state = BrowseState::default();
    let sync = state.sync_roster_owned(&inp);
    assert!(sync.changed);
    assert!(!state.sources()[0].sections_done, "Rule Zero: seed never marks sections_done");

    let adapter = Arc::new(BrowseAdapter::default());
    assert!(state.discovery_needs_pump(&adapter, &inp));
    let mut jobs = Vec::new();
    state.controlled_discover_owned(&adapter, &keys, &mut jobs);
    assert!(!jobs.is_empty(), "Rule Zero: live sections discovery still emits a job");
}

#[test]
fn live_sections_matching_seed_do_not_bump_sections_gen_and_transient_failure_keeps_seed() {
    use plx_plex::plex::session::prefs::put_own_server_catalog;
    use plx_plex::plex::session::{CachedSection, CachedServerCatalog, Session};

    let mut session = Session { client_id: "cid".into(), account_token: "acct".into(), ..Default::default() };
    let stamp = plx_plex::plex::session::account_stamp(&session);
    put_own_server_catalog(
        &mut session.prefs.profile_prefs,
        "",
        &stamp,
        vec![CachedServerCatalog {
            machine_id: "m1".into(),
            sections: vec![
                CachedSection { key: 1, title: "Movies".into(), kind: "movie".into() },
                CachedSection { key: 2, title: "TV Shows".into(), kind: "show".into() },
            ],
            live_tv_channels: None,
        }],
    );
    let keys = keys_with_machine("m1");
    let mut state = BrowseState::default();
    let seat = seated_owner(&session, "");
    state.sync_roster_owned(&settled_input(&keys, &session, "", &seat));
    let sec_gen_after_seed = state.sections_gen();
    let tabs_gen_after_seed = state.tabs_gen();

    // Transient failure (None) preserves seeded sections and leaves sections_done = false.
    state.reconcile_sections_for_test(0, None, &session, "");
    assert_eq!(state.sections().len(), 2);
    assert_eq!(state.sections_gen(), sec_gen_after_seed);

    // Matching live landing leaves sections_gen and tabs_gen unmoved.
    state.reconcile_sections_for_test(
        0,
        Some(vec![(1, "Movies".into(), SecKind::Movie), (2, "TV Shows".into(), SecKind::Show)]),
        &session,
        "",
    );
    assert_eq!(state.sections().len(), 2);
    assert_eq!(state.sections_gen(), sec_gen_after_seed, "matching live landing emits zero section/tab churn");
    assert_eq!(state.tabs_gen(), tabs_gen_after_seed);
}

#[test]
fn live_sections_reconcile_renames_additions_and_stale_deletions_cleanly() {
    use plx_plex::plex::session::prefs::put_own_server_catalog;
    use plx_plex::plex::session::{CachedSection, CachedServerCatalog, Session};

    let mut session = Session { client_id: "cid".into(), account_token: "acct".into(), ..Default::default() };
    let stamp = plx_plex::plex::session::account_stamp(&session);
    put_own_server_catalog(
        &mut session.prefs.profile_prefs,
        "",
        &stamp,
        vec![CachedServerCatalog {
            machine_id: "m1".into(),
            sections: vec![
                CachedSection { key: 1, title: "Movies".into(), kind: "movie".into() },
                CachedSection { key: 2, title: "OldShows".into(), kind: "show".into() },
                CachedSection { key: 3, title: "Stale".into(), kind: "movie".into() },
            ],
            live_tv_channels: None,
        }],
    );
    let keys = keys_with_machine("m1");
    let mut state = BrowseState::default();
    let seat = seated_owner(&session, "");
    state.sync_roster_owned(&settled_input(&keys, &session, "", &seat));
    state.set_cur(1); // OldShows (will be deleted); left will contain index 0 (key 1).
    let gen_before = state.sections_gen();

    state.reconcile_sections_for_test(
        0,
        Some(vec![(1, "Films".into(), SecKind::Movie), (4, "Anime".into(), SecKind::Show)]),
        &session,
        "",
    );
    assert_eq!(state.sections().len(), 2);
    assert_eq!(state.states().len(), 2);
    assert_eq!(state.sections()[0].key, 1);
    assert_eq!(state.sections()[0].title, "Films");
    assert_eq!(state.sections()[1].key, 4);
    assert_eq!(state.sections()[1].title, "Anime");
    assert!(state.cur() < state.sections().len());
    assert!(state.sections_gen() != gen_before);
}

#[test]
fn export_server_catalog_merges_settled_halves_prunes_removed_servers_and_deduplicates() {
    use plx_plex::plex::session::{CachedSection, CachedServerCatalog, Session};
    use plx_plex::plex::{ClientFacts, ClientKey};

    let s0 = ServerId::from_raw(61);
    let s1 = ServerId::from_raw(62);
    let make_keys = |with_s1: bool| {
        let mut entries = vec![(
            s0,
            Some(ClientKey { instance: 1, token: 1, grant: 1 }),
            ClientFacts { machine_id: "m-alpha".into(), described: None, source: None, stream_allowed: true },
        )];
        if with_s1 {
            entries.push((
                s1,
                Some(ClientKey { instance: 2, token: 1, grant: 1 }),
                ClientFacts { machine_id: "m-zeta".into(), described: None, source: None, stream_allowed: true },
            ));
        }
        ClientKeys::captured(s0, 1, 1, entries)
    };

    let session = Session { client_id: "cid".into(), account_token: "acct".into(), ..Default::default() };
    let existing = vec![
        CachedServerCatalog {
            machine_id: "m-alpha".into(),
            sections: vec![CachedSection { key: 1, title: "Cached Movies".into(), kind: "movie".into() }],
            live_tv_channels: Some(12),
        },
        CachedServerCatalog {
            machine_id: "m-removed".into(),
            sections: vec![CachedSection { key: 9, title: "Gone".into(), kind: "show".into() }],
            live_tv_channels: None,
        },
    ];

    let mut state = BrowseState::default();
    let keys_two = make_keys(true);
    let seat = seated_owner(&session, "");
    state.sync_roster_owned(&settled_input(&keys_two, &session, "", &seat));

    // Before sections_done: preserves cached sections + removed server, updates landed Live TV count only.
    assert_eq!(state.export_server_catalog(&[], &existing), None, "nothing changed yet");
    let after_live = state.export_server_catalog(&[(s0, 15)], &existing).expect("updated channel count");
    assert_eq!(after_live.len(), 2, "unsettled sections_done must not prune m-removed yet");
    assert_eq!(after_live[0].sections[0].title, "Cached Movies");
    assert_eq!(after_live[0].live_tv_channels, Some(15));

    // Mark s0 sections_done with live sections -> replaces s0's sections while keeping live_tv_channels from existing,
    // and prunes m-removed since all active sources have machine_id and at least one has sections_done!
    state.reconcile_sections_for_test(0, Some(vec![(1, "Movies".into(), SecKind::Movie)]), &session, "");
    let settled = state.export_server_catalog(&[(s0, 15)], &after_live).expect("sections landed and removed server pruned");
    assert_eq!(settled.len(), 1);
    assert_eq!(settled[0].machine_id, "m-alpha");
    assert_eq!(settled[0].sections[0].title, "Movies");
    assert_eq!(settled[0].live_tv_channels, Some(15));
    assert_eq!(state.export_server_catalog(&[(s0, 15)], &settled), None, "equal export deduplicates to None");

    // Also verify BrowseStore forwarding.
    let mut store = BrowseStore::default();
    let mut snap = view::DirectorySnapshot::default();
    store.capture_directory(&mut snap, &settled_input(&keys_two, &session, "", &seat));
    assert_eq!(store.export_server_catalog(&[(s0, 15)], &existing), Some(after_live));
}

#[test]
fn reconcile_prune_preserves_unpinned_current_section() {
    use plx_plex::plex::session::prefs::put_own_server_catalog;
    use plx_plex::plex::session::{CachedSection, CachedServerCatalog, HomePins, PinnedLib, Session};

    let mut session = Session {
        client_id: "cid".into(),
        account_token: "acct".into(),
        home_pins: vec![HomePins {
            user: String::new(),
            asked: true,
            on: vec![
                PinnedLib { machine_id: "m1".into(), key: 1, ..Default::default() },
                PinnedLib { machine_id: "m1".into(), key: 3, ..Default::default() },
            ],
            off: vec![PinnedLib { machine_id: "m1".into(), key: 2, ..Default::default() }],
            ..Default::default()
        }],
        ..Default::default()
    };
    let stamp = plx_plex::plex::session::account_stamp(&session);
    put_own_server_catalog(
        &mut session.prefs.profile_prefs,
        "",
        &stamp,
        vec![CachedServerCatalog {
            machine_id: "m1".into(),
            sections: vec![
                CachedSection { key: 1, title: "Movies".into(), kind: "movie".into() },
                CachedSection { key: 2, title: "Unpinned Films".into(), kind: "movie".into() },
                CachedSection { key: 3, title: "Stale Shows".into(), kind: "show".into() },
            ],
            live_tv_channels: None,
        }],
    );
    let keys = keys_with_machine("m1");
    let mut state = BrowseState::default();
    let seat = seated_owner(&session, "");
    state.sync_roster_owned(&settled_input(&keys, &session, "", &seat));
    state.set_cur(1);
    assert!(!state.sections()[1].pinned);

    // Pruning unrelated key=3 preserves visiting the surviving unpinned Movies section key=2
    // because the Movies tab remains pinned (`tab_has_favorite(SecKind::Movie) == true`).
    state.reconcile_sections_for_test(
        0,
        Some(vec![
            (1, "Movies".into(), SecKind::Movie),
            (2, "Unpinned Films".into(), SecKind::Movie),
        ]),
        &session,
        "",
    );
    assert_eq!(state.cur(), 1);
    assert_eq!(state.sections()[state.cur()].key, 2);
}

#[test]
fn unseated_boot_does_not_seed_owner_server_catalog() {
    use plx_plex::plex::session::prefs::put_own_server_catalog;
    use plx_plex::plex::session::{CachedSection, CachedServerCatalog, Seat, Session};

    let mut session = Session { client_id: "cid".into(), account_token: "acct".into(), ..Default::default() };
    let stamp = plx_plex::plex::session::account_stamp(&session);
    assert!(put_own_server_catalog(
        &mut session.prefs.profile_prefs,
        "",
        &stamp,
        vec![CachedServerCatalog {
            machine_id: "m1".into(),
            sections: vec![
                CachedSection { key: 1, title: "Owner Movies".into(), kind: "movie".into() },
                CachedSection { key: 2, title: "Owner Shows".into(), kind: "show".into() },
            ],
            live_tv_channels: Some(9),
        }],
    ));
    let keys = keys_with_machine("m1");
    let adapter = Arc::new(BrowseAdapter::default());
    let mut state = BrowseState::default();

    // Unseated boot with empty profile_key and settled=true must NOT fabricate owner Seat::Seated.
    let unseated_inp = settled_input(&keys, &session, "", &Seat::Unseated);
    let sync = state.sync_roster_owned(&unseated_inp);
    assert!(sync.changed);
    assert!(state.sections().is_empty(), "unseated boot must seed zero sections from owner's cache");

    // Once actually seated as owner (same profile_key=""), discovery_needs_pump wakes and seeds.
    let seat = seated_owner(&session, "");
    let seated_inp = settled_input(&keys, &session, "", &seat);
    assert!(state.discovery_needs_pump(&adapter, &seated_inp));
    state.sync_roster_owned(&seated_inp);
    assert_eq!(state.sections().len(), 2, "seated owner must seed both cached sections");
}

#[test]
fn export_orders_household_first_normalizes_bounds_and_keeps_catalog_stamp_stable() {
    use plx_plex::plex::session::prefs::put_own_server_catalog;
    use plx_plex::plex::session::{CachedServerCatalog, Session};
    use plx_plex::plex::{ClientFacts, ClientKey, ServerFacts};

    let mut session = Session { client_id: "cid".into(), account_token: "acct".into(), ..Default::default() };
    let shared_sid = ServerId::from_raw(61);
    let owned_sid = ServerId::from_raw(62);
    static SHARED_FACTS: ServerFacts = ServerFacts {
        name: String::new(),
        handle: String::new(),
        owned: false,
        home: false,
        owner_id: 2,
    };
    static OWNED_FACTS: ServerFacts = ServerFacts {
        name: String::new(),
        handle: String::new(),
        owned: true,
        home: true,
        owner_id: 1,
    };
    // Deliberately make shared machine_id sort alphabetically BEFORE household machine_id.
    let keys = ClientKeys::captured(
        owned_sid,
        1,
        1,
        [
            (
                shared_sid,
                Some(ClientKey { instance: 1, token: 1, grant: 1 }),
                ClientFacts {
                    machine_id: "a-shared".into(),
                    described: Some(&SHARED_FACTS),
                    source: None,
                    stream_allowed: true,
                },
            ),
            (
                owned_sid,
                Some(ClientKey { instance: 2, token: 1, grant: 1 }),
                ClientFacts {
                    machine_id: "z-household".into(),
                    described: Some(&OWNED_FACTS),
                    source: None,
                    stream_allowed: true,
                },
            ),
        ],
    );

    let mut state = BrowseState::default();
    let seat = seated_owner(&session, "");
    state.sync_roster_owned(&settled_input(&keys, &session, "", &seat));

    // Oversized title (> 96B) normalizes on export so storing it once yields None on the next check.
    let long_title = "A".repeat(140);
    state.reconcile_sections_for_test(0, Some(vec![(1, "Shared".into(), SecKind::Movie)]), &session, "");
    state.reconcile_sections_for_test(1, Some(vec![(2, long_title, SecKind::Show)]), &session, "");

    let exported = state
        .export_server_catalog(&[(owned_sid, 12)], &[])
        .expect("normalized export should be emitted");
    assert_eq!(exported.len(), 2);
    assert_eq!(exported[0].machine_id, "z-household", "household server must come before shared server");
    assert_eq!(exported[1].machine_id, "a-shared");
    assert!(
        exported[0].sections[0].title.len() <= plx_plex::plex::session::prefs::SERVER_CATALOG_TITLE_MAX_BYTES,
        "exported title must match normalized storage cap"
    );

    let stamp = plx_plex::plex::session::account_stamp(&session);
    assert!(put_own_server_catalog(&mut session.prefs.profile_prefs, "", &stamp, exported));
    let stored: &[CachedServerCatalog] = plx_plex::plex::session::stored_server_catalog(&session, &seat);
    assert_eq!(
        state.export_server_catalog(&[(owned_sid, 12)], stored),
        None,
        "export must match normalized stored catalog and not re-trigger IO"
    );

    // Query/section navigation changes (`set_cur` bumps `self.gen`) must NOT bust `catalog_stamp()`.
    let stamp_before = state.catalog_stamp();
    state.set_cur(1);
    assert_eq!(state.catalog_stamp(), stamp_before, "section switch/query gen must not change catalog_stamp");
}
