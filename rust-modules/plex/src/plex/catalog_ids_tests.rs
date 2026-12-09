use super::CatalogIds;
use crate::plex::models::Envelope;

fn ids_of(row: &str) -> CatalogIds {
    let json = format!(r#"{{"MediaContainer":{{"size":1,"Metadata":[{row}]}}}}"#);
    let container = serde_json::from_slice::<Envelope>(json.as_bytes()).expect("parse").media_container;
    CatalogIds::of(&container.metadata[0])
}

fn ids(plex: Option<&str>, imdb: Option<&str>, tmdb: Option<&str>, tvdb: Option<&str>) -> CatalogIds {
    CatalogIds {
        plex: plex.map(str::to_owned),
        imdb: imdb.map(str::to_owned),
        tmdb: tmdb.map(str::to_owned),
        tvdb: tvdb.map(str::to_owned),
    }
}

#[test]
fn a_modern_row_reads_its_plex_guid_and_every_catalogue_id() {
    let movie = ids_of(
        r#"{"ratingKey":"101","type":"movie","guid":"plex://movie/000000000000000000000001",
            "Guid":[{"id":"imdb://tt0000001"},{"id":"tmdb://10001"},{"id":"tvdb://20001"}]}"#,
    );
    assert_eq!(movie, ids(Some("plex://movie/000000000000000000000001"), Some("tt0000001"), Some("10001"), Some("20001")));
    let episode = ids_of(
        r#"{"ratingKey":"102","type":"episode","guid":"plex://episode/000000000000000000000002",
            "grandparentGuid":"plex://show/000000000000000000000003","index":2,"parentIndex":1,
            "Guid":[{"id":"imdb://tt0000002"},{"id":"tvdb://20002"}]}"#,
    );
    assert_eq!(episode, ids(Some("plex://episode/000000000000000000000002"), Some("tt0000002"), None, Some("20002")));
}

#[test]
fn a_legacy_agent_guid_fills_only_what_the_guid_array_left_empty() {
    let with_array = ids_of(
        r#"{"ratingKey":"201","type":"show","guid":"com.plexapp.agents.thetvdb://30001?lang=it",
            "Guid":[{"id":"imdb://tt0000003"},{"id":"tvdb://30009"}]}"#,
    );
    assert_eq!(with_array, ids(None, Some("tt0000003"), None, Some("30009")), "the array wins per field");
    let bare = ids_of(r#"{"ratingKey":"202","type":"show","guid":"com.plexapp.agents.thetvdb://30001?lang=it"}"#);
    assert_eq!(bare, ids(None, None, None, Some("30001")));
    let imdb = ids_of(r#"{"ratingKey":"203","type":"movie","guid":"com.plexapp.agents.imdb://tt0000004?lang=en"}"#);
    assert_eq!(imdb, ids(None, Some("tt0000004"), None, None));
    let tmdb = ids_of(r#"{"ratingKey":"204","type":"movie","guid":"com.plexapp.agents.themoviedb://40001?lang=en"}"#);
    assert_eq!(tmdb, ids(None, None, Some("40001"), None));
}

#[test]
fn a_legacy_episode_guid_names_its_show_so_it_yields_no_id() {
    let episode = ids_of(
        r#"{"ratingKey":"205","type":"episode","guid":"com.plexapp.agents.thetvdb://30001/1/2?lang=it",
            "grandparentGuid":"com.plexapp.agents.thetvdb://30001?lang=it","index":2,"parentIndex":1}"#,
    );
    assert!(episode.is_empty(), "{episode:?}");
}

#[test]
fn malformed_and_unknown_ids_are_dropped() {
    let row = ids_of(
        r#"{"ratingKey":"301","type":"movie","guid":"local://301",
            "Guid":[{"id":"imdb://nm0000001"},{"id":"imdb://tt"},{"id":"tmdb://10x"},{"id":"tvdb://"},
                    {"id":"anidb://5"},{"id":"tmdb"},{"id":""},{"id":"imdb://TT0000005"}]}"#,
    );
    assert_eq!(row, ids(None, Some("tt0000005"), None, None));
    let unknown_agent = ids_of(r#"{"ratingKey":"302","type":"movie","guid":"com.plexapp.agents.none://302?lang=xn"}"#);
    assert!(unknown_agent.is_empty(), "{unknown_agent:?}");
}

#[test]
fn legacy_prefixes_end_with_a_question_mark_so_a_longer_id_never_matches() {
    assert_eq!(
        ids(Some("plex://movie/000000000000000000000001"), Some("tt0000001"), Some("10001"), Some("20001")).legacy_prefixes(),
        vec![
            "com.plexapp.agents.imdb://tt0000001?".to_owned(),
            "com.plexapp.agents.themoviedb://10001?".to_owned(),
            "com.plexapp.agents.thetvdb://20001?".to_owned(),
        ]
    );
    assert!(ids(Some("plex://movie/000000000000000000000001"), None, None, None).legacy_prefixes().is_empty());
}

#[test]
fn ids_are_shared_or_contradicted_only_where_both_sides_hold_the_same_catalogue() {
    let wanted = ids(Some("plex://movie/000000000000000000000001"), Some("tt0000001"), None, Some("20001"));
    assert!(wanted.shares_an_id(&ids(None, Some("tt0000001"), Some("10001"), None)));
    assert!(!wanted.contradicts(&ids(None, Some("tt0000001"), Some("10001"), None)));
    assert!(wanted.contradicts(&ids(None, Some("tt0000001"), None, Some("20002"))));
    assert!(!wanted.shares_an_id(&ids(Some("plex://movie/000000000000000000000001"), None, Some("10001"), None)));
    assert!(!wanted.contradicts(&CatalogIds::default()));
    assert!(wanted.has_catalogue_id());
    assert!(!ids(Some("plex://movie/000000000000000000000001"), None, None, None).has_catalogue_id());
}

#[test]
fn ids_from_outside_are_kept_only_in_the_shapes_plex_writes_them() {
    assert_eq!(
        CatalogIds::from_untrusted(Some("plex://show/00000000000000000000000a"), Some("TT0000001"), Some("10001"), Some("20001")),
        ids(Some("plex://show/00000000000000000000000a"), Some("tt0000001"), Some("10001"), Some("20001"))
    );
    for guid in [
        "plex://movie/00000000000000000000000",
        "plex://movie/0000000000000000000000001,",
        "plex://track/000000000000000000000001",
        "plex://movie/00000000000000000000000g",
        "com.plexapp.agents.imdb://tt0000001?lang=en",
        "plex://movie/",
    ] {
        assert_eq!(CatalogIds::from_untrusted(Some(guid), None, None, None).plex, None, "{guid}");
    }
    assert!(CatalogIds::from_untrusted(None, Some("tt1,tt2"), Some("1?x=1"), Some("../2")).is_empty());
}

#[test]
fn a_row_without_a_guid_array_or_with_a_null_one_has_no_catalogue_ids() {
    assert!(ids_of(r#"{"ratingKey":"401","type":"movie"}"#).is_empty());
    assert!(ids_of(r#"{"ratingKey":"402","type":"movie","Guid":null}"#).is_empty());
}
