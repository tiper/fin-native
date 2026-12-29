//! Classification of `/library/sections` rows into [`SecKind`] (#599).
//!
//! Plex serves an "Other Videos" library with `type: "movie"`, distinguished from a Movies
//! library by its `agent` (`tv.plex.agents.none` / `com.plexapp.agents.none`) and `scanner`
//! (`Plex Video Files` / `Plex Video Files Scanner`).

use super::*;

fn project(json: &str) -> Vec<(i64, String, SecKind)> {
    let env: plx_plex::plex::Envelope = serde_json::from_str(json).expect("sections json parses");
    project_sections(&env.media_container)
}

fn one_movie_type_section(agent: &str, scanner: &str) -> SecKind {
    let json = format!(
        r#"{{"MediaContainer":{{"Directory":[{{"key":"3","type":"movie","title":"Clips","agent":"{agent}","scanner":"{scanner}"}}]}}}}"#
    );
    let rows = project(&json);
    assert_eq!(rows.len(), 1);
    rows[0].2
}

/// Only the pair of a "none" agent AND the Video Files scanner classifies a movie-type section as
/// Other Videos; either half alone stays Movies.
#[test]
fn only_the_none_agent_and_video_files_scanner_pair_projects_as_other_videos() {
    assert_eq!(one_movie_type_section("tv.plex.agents.none", "Plex Video Files"), SecKind::Video);
    assert_eq!(one_movie_type_section("tv.plex.agents.none", "Plex Movie"), SecKind::Movie);
    assert_eq!(one_movie_type_section("tv.plex.agents.movie", "Plex Video Files"), SecKind::Movie);
}

/// An older server, or a shared token's answer, may send neither field: every `movie` section is a
/// Movies library, as before.
#[test]
fn an_answer_without_agent_stays_movies() {
    let json = r#"{"MediaContainer":{"Directory":[
      {"key":"1","type":"movie","title":"Movies"},
      {"key":"2","type":"show","title":"TV Shows"},
      {"key":"3","type":"movie","title":"Clips","scanner":"Plex Video Files"}]}}"#;
    assert_eq!(
        project(json).into_iter().map(|(_, _, kind)| kind).collect::<Vec<_>>(),
        [SecKind::Movie, SecKind::Show, SecKind::Movie],
    );
}

/// Both spellings of both halves are Other Videos, and only that pair is (the exhaustive rule table
/// is `LibrarySection::is_other_videos`'s own test; this is its projection).
#[test]
fn the_current_and_the_legacy_spellings_both_project_as_other_videos() {
    assert_eq!(one_movie_type_section("tv.plex.agents.none", "Plex Video Files"), SecKind::Video);
    assert_eq!(one_movie_type_section("com.plexapp.agents.none", "Plex Video Files Scanner"), SecKind::Video);
    assert_eq!(one_movie_type_section("TV.PLEX.AGENTS.NONE", " plex video files "), SecKind::Video);
}

/// Types the product has no level for are still dropped, and a Plex type that happens to spell the
/// app's own code for the new kind (`"video"`) is not a library of it.
#[test]
fn types_without_a_level_are_dropped_and_the_apps_own_code_is_not_a_plex_type() {
    let json = r#"{"MediaContainer":{"Directory":[
      {"key":"1","type":"artist","title":"Music","agent":"tv.plex.agents.music","scanner":"Plex Music"},
      {"key":"2","type":"photo","title":"Photos"},
      {"key":"3","type":"video","title":"Odd"},
      {"key":"x","type":"movie","title":"Unkeyed","agent":"tv.plex.agents.none","scanner":"Plex Video Files"}]}}"#;
    assert!(project(json).is_empty());
}

/// An Other Videos library's wire-type `movie` items must not populate the Movie preview slot in
/// Settings > Under posters (`DirectoryView::kind_poster(KIND_MOVIE)`).
#[test]
fn other_videos_posters_do_not_fill_the_movie_preview_slot() {
    let _g = plx_base::testlock::serial();
    let mut state = BrowseState::default();
    state.sources = vec![a_source("own", "", true)];
    state.append_sections_for_test(0, vec![(3, "Home Clips".into(), SecKind::Video)]);
    seed_items_for_owner_test(&mut state, 2);
    let mut keys = plx_plex::plex::ClientKeys::default();
    keys.refill_roster(
        ServerId::UNSET,
        0,
        0,
        state.sources().iter().map(|s| s.sid),
        |_| None,
        |_| None,
        |_| None,
    );
    let mut snapshot = view::DirectorySnapshot::default();
    snapshot.capture_from(&mut state, &keys);
    assert!(
        snapshot.view().kind_poster(crate::pms::KIND_MOVIE).is_none(),
        "an Other Videos clip must not fill the Movie preview slot"
    );
    assert!(
        snapshot.view().preferred(SecKind::Video).is_some(),
        "Other Videos is projected as a favourite tab by default"
    );
    assert_eq!(snapshot.view().tab_count(), 1);
    assert_eq!(snapshot.view().tab_kind(0), Some(SecKind::Video));
}

/// Frame-0 server catalog persistence (`export_server_catalog` -> `normalize_server_catalog` ->
/// `sync_roster_owned`) must keep `SecKind::Video` sections so the `Videos` pill is ready on Frame 0
/// instead of popping in after live discovery.
#[test]
fn other_videos_sections_round_trip_through_frame0_server_catalog() {
    let _g = plx_base::testlock::serial();
    let mut state = BrowseState::default();
    state.session_settled = true;
    state.sources = vec![a_source("own-video-only", "", true)];
    state.sources[0].sections_done = true;
    state.append_sections_for_test(0, vec![(3, "Home Clips".into(), SecKind::Video)]);

    let exported = state
        .export_server_catalog(&[], &[])
        .expect("definitive video-only server exports");
    assert_eq!(exported.len(), 1, "video-only server must not be dropped by normalize_server_catalog");
    assert_eq!(exported[0].sections.len(), 1);
    assert_eq!(
        (exported[0].sections[0].key, exported[0].sections[0].title.as_str(), exported[0].sections[0].kind.as_str()),
        (3, "Home Clips", "video"),
    );

    let json = serde_json::to_string(&exported).expect("serialize server catalog");
    let decoded: Vec<plx_plex::plex::session::CachedServerCatalog> =
        serde_json::from_str(&json).expect("deserialize server catalog");
    let normalized = plx_plex::plex::session::normalize_server_catalog(decoded);
    assert_eq!(normalized, exported);
    assert_eq!(SecKind::from_wire(&normalized[0].sections[0].kind), Some(SecKind::Video));
}

