use super::*;
use crate::plex::models::Envelope;
use std::cell::RefCell;

const PLEX_MOVIE: &str = "plex://movie/000000000000000000000011";

fn container(json: &str) -> MediaContainer {
    serde_json::from_slice::<Envelope>(json.as_bytes()).expect("parse").media_container
}

fn listing(rows: &[String]) -> String {
    format!(r#"{{"MediaContainer":{{"size":{},"Metadata":[{}]}}}}"#, rows.len(), rows.join(","))
}

fn hub(kind: &str, rows: &[String]) -> String {
    format!(
        r#"{{"MediaContainer":{{"size":2,"Hub":[{{"type":"person","size":0}},{{"type":"{kind}","size":{},"Metadata":[{}]}}]}}}}"#,
        rows.len(),
        rows.join(",")
    )
}

fn guid_array(ids: &[&str]) -> String {
    let ids: Vec<String> = ids.iter().map(|id| format!(r#"{{"id":"{id}"}}"#)).collect();
    format!("[{}]", ids.join(","))
}

fn row(key: &str, kind: &str, guid: &str, title: &str, year: i64, ids: &[&str]) -> String {
    format!(
        r#"{{"ratingKey":"{key}","type":"{kind}","guid":"{guid}","title":"{title}","year":{year},
            "Guid":{},"Media":[{{"id":{key}0,"duration":5400000}}]}}"#,
        guid_array(ids)
    )
}

fn bare(key: &str, kind: &str, guid: &str, title: &str) -> String {
    format!(r#"{{"ratingKey":"{key}","type":"{kind}","guid":"{guid}","title":"{title}"}}"#)
}

fn episode(key: &str, season: i64, number: i64, ids: &[&str]) -> String {
    format!(
        r#"{{"ratingKey":"{key}","type":"episode","guid":"plex://episode/0000000000000000000000{key}","title":"Episode",
            "index":{number},"parentIndex":{season},"Guid":{},"Media":[{{"id":{key}0,"duration":1500000}}]}}"#,
        guid_array(ids)
    )
}

fn ids(plex: Option<&str>, imdb: Option<&str>, tmdb: Option<&str>, tvdb: Option<&str>) -> CatalogIds {
    CatalogIds {
        plex: plex.map(str::to_owned),
        imdb: imdb.map(str::to_owned),
        tmdb: tmdb.map(str::to_owned),
        tvdb: tvdb.map(str::to_owned),
    }
}

fn movie(title: &str, year: Option<i64>, ids: CatalogIds) -> TitleQuery {
    TitleQuery::Movie(TitleIdentity { title: title.to_owned(), year, ids })
}

fn search(query: &TitleQuery, route: impl Fn(&str) -> Option<String>) -> (Result<TitleCopies, GuidLookupError>, Vec<String>) {
    let seen = RefCell::new(Vec::new());
    let found = title_copies(query, |path| {
        seen.borrow_mut().push(path.to_owned());
        route(path).map(|json| container(&json))
    });
    (found, seen.into_inner())
}

fn keys(found: Result<TitleCopies, GuidLookupError>) -> Result<Vec<String>, GuidLookupError> {
    found.map(|copies| copies.rows.into_iter().map(|row| row.rating_key).collect())
}

fn route(found: &Result<TitleCopies, GuidLookupError>) -> Option<FoundBy> {
    found.as_ref().ok().and_then(|copies| copies.route)
}

fn is_guid_lookup(path: &str, plex_type: i64) -> bool {
    path.starts_with(&format!("/library/all?type={plex_type}&guid="))
}

#[test]
fn the_exact_plex_guid_comes_first_and_a_row_sharing_no_id_is_dropped() {
    let query = movie("Example", Some(2001), ids(Some(PLEX_MOVIE), Some("tt0000001"), None, None));
    let (found, seen) = search(&query, |path| {
        if is_guid_lookup(path, 1) {
            return Some(listing(&[
                row("12", "movie", "plex://movie/000000000000000000000012", "Example", 2001, &["imdb://tt0000001"]),
                bare("11", "movie", PLEX_MOVIE, "Esempio"),
                row("13", "movie", "plex://movie/000000000000000000000013", "Example", 2001, &["imdb://tt0000009"]),
            ]));
        }
        path.starts_with("/hubs/search?").then(|| hub("movie", &[]))
    });
    assert_eq!(route(&found), Some(FoundBy::Id));
    assert_eq!(keys(found), Ok(vec!["11".to_owned(), "12".to_owned()]));
    let lookup = seen.iter().find(|path| is_guid_lookup(path, 1)).expect("a guid lookup");
    assert!(lookup.contains("guid=plex%3A%2F%2Fmovie%2F000000000000000000000011,"), "{lookup}");
}

#[test]
fn a_tv_search_takes_shows_only_from_the_show_hub() {
    let query = TitleQuery::Episode {
        show: TitleIdentity { title: "Example Show".to_owned(), year: None, ids: CatalogIds::default() },
        season: 1,
        episode: 1,
        ids: CatalogIds::default(),
    };
    let (found, seen) = search(&query, |path| {
        if path.starts_with("/hubs/search?") {
            return Some(format!(
                r#"{{"MediaContainer":{{"size":2,"Hub":[{{"type":"episode","size":1,"Metadata":[{}]}},{{"type":"show","size":1,"Metadata":[{}]}}]}}}}"#,
                bare("91", "episode", "plex://episode/000000000000000000000091", "Example Show"),
                bare("41", "show", "plex://show/000000000000000000000041", "Example Show"),
            ));
        }
        path.contains("show.id=41&").then(|| listing(&[episode("51", 1, 1, &[])]))
    });
    assert_eq!(route(&found), Some(FoundBy::Title));
    assert_eq!(keys(found), Ok(vec!["51".to_owned()]));
    assert!(seen.iter().all(|path| !path.contains("show.id=91&")), "{seen:?}");
}

#[test]
fn a_legacy_library_is_asked_by_a_terminated_prefix_and_a_copy_counts_once() {
    let query = movie("Example", Some(2001), ids(None, Some("tt0000001"), Some("10001"), None));
    let (found, seen) = search(&query, |path| {
        if is_guid_lookup(path, 1) {
            return Some(listing(&[bare("21", "movie", "com.plexapp.agents.imdb://tt0000001?lang=en", "Example")]));
        }
        path.starts_with("/hubs/search?").then(|| {
            hub("movie", &[
                row("21", "movie", "com.plexapp.agents.imdb://tt0000001?lang=en", "Example", 2001, &["imdb://tt0000001"]),
                row("22", "movie", "plex://movie/000000000000000000000022", "Example", 2001, &["imdb://tt0000002"]),
            ])
        })
    });
    assert_eq!(keys(found), Ok(vec!["21".to_owned()]));
    let lookup = seen.iter().find(|path| is_guid_lookup(path, 1)).expect("a guid lookup");
    assert!(lookup.contains("guid=com.plexapp.agents.imdb%3A%2F%2Ftt0000001%3F,com.plexapp.agents.themoviedb%3A%2F%2F10001%3F&"), "{lookup}");
}

#[test]
fn without_an_id_match_the_fallback_folds_the_title_and_allows_one_year_apart() {
    let query = movie("The Example: Part II!", Some(2003), ids(None, Some("tt0000001"), None, None));
    let (found, seen) = search(&query, |path| {
        if is_guid_lookup(path, 1) {
            return Some(listing(&[]));
        }
        path.starts_with("/hubs/search?").then(|| {
            hub("movie", &[
                row("31", "movie", "plex://movie/000000000000000000000031", "the example part ii", 2004, &[]),
                row("32", "movie", "plex://movie/000000000000000000000032", "The Example: Part II", 2001, &[]),
                row("33", "movie", "plex://movie/000000000000000000000033", "Example Part II", 2003, &[]),
                row("34", "movie", "plex://movie/000000000000000000000034", "The Example Part II", 2003, &["imdb://tt0000002"]),
                bare("35", "movie", "plex://movie/000000000000000000000035", "The Example - Part II"),
            ])
        })
    });
    assert_eq!(route(&found), Some(FoundBy::Title));
    assert_eq!(keys(found), Ok(vec!["31".to_owned(), "35".to_owned()]));
    assert_eq!(seen.iter().filter(|path| path.starts_with("/hubs/search?")).count(), 1, "{seen:?}");
}

#[test]
fn with_known_ids_the_fallback_checks_only_the_first_hits_and_without_any_it_keeps_every_same_title() {
    let hits: Vec<String> = (1..=7).map(|n| bare(&format!("4{n}"), "movie", "local://1", "Example")).collect();
    let route = |path: &str| {
        if is_guid_lookup(path, 1) {
            return Some(listing(&[]));
        }
        path.starts_with("/hubs/search?").then(|| hub("movie", &hits))
    };
    let (known, _) = search(&movie("Example", None, ids(None, None, Some("10001"), None)), route);
    assert_eq!(keys(known).map(|keys| keys.len()), Ok(TITLE_FALLBACK_CHECKS));
    let (unknown, seen) = search(&movie("Example", None, CatalogIds::default()), route);
    assert_eq!(keys(unknown).map(|keys| keys.len()), Ok(7));
    assert!(seen.iter().all(|path| !path.starts_with("/library/all")), "no ID means no guid lookup: {seen:?}");
}

#[test]
fn an_episode_is_found_through_every_copy_of_its_show_and_a_contradicting_one_is_dropped() {
    let query = TitleQuery::Episode {
        show: TitleIdentity { title: "Example Show".to_owned(), year: Some(2010), ids: ids(None, None, None, Some("70001")) },
        season: 1,
        episode: 2,
        ids: ids(None, Some("tt0000020"), None, None),
    };
    let (found, seen) = search(&query, |path| {
        if is_guid_lookup(path, 2) {
            return Some(listing(&[bare("42", "show", "com.plexapp.agents.thetvdb://70001?lang=it", "Example Show")]));
        }
        if path.starts_with("/hubs/search?") {
            return Some(hub("show", &[row("41", "show", "plex://show/000000000000000000000041", "Example Show", 2010, &["tvdb://70001"])]));
        }
        if path.contains("show.id=42&") {
            return Some(listing(&[bare("61", "episode", "com.plexapp.agents.thetvdb://70001/1/2?lang=it", "Episode")
                .replace(r#""title":"Episode""#, r#""title":"Episode","index":2,"parentIndex":1,"Media":[{"id":610}]"#)]));
        }
        path.contains("show.id=41&").then(|| {
            listing(&[
                episode("51", 1, 2, &["imdb://tt0000020"]),
                episode("52", 1, 2, &["imdb://tt0000099"]),
                episode("53", 1, 3, &["imdb://tt0000020"]),
                episode("54", 2, 2, &["imdb://tt0000020"]),
            ])
        })
    });
    assert_eq!(route(&found), Some(FoundBy::Id));
    assert_eq!(keys(found), Ok(vec!["61".to_owned(), "51".to_owned()]));
    assert!(seen.iter().any(|path| path == "/library/all?type=4&show.id=41&season.index=1&episode.index=2&includeGuids=1"), "{seen:?}");
}

#[test]
fn a_server_that_does_not_answer_is_unanswered_never_absent() {
    let query = movie("Example", None, ids(None, Some("tt0000001"), None, None));
    let (no_lookup, _) = search(&query, |path| path.starts_with("/hubs/search?").then(|| hub("movie", &[])));
    assert!(matches!(no_lookup, Err(GuidLookupError::Unanswered)));
    let (no_search, _) = search(&query, |path| is_guid_lookup(path, 1).then(|| listing(&[])));
    assert!(matches!(no_search, Err(GuidLookupError::Unanswered)));
    let episode_query = TitleQuery::Episode {
        show: TitleIdentity { title: "Example Show".to_owned(), year: None, ids: ids(None, None, None, Some("70001")) },
        season: 1,
        episode: 1,
        ids: CatalogIds::default(),
    };
    let (no_episodes, _) = search(&episode_query, |path| {
        if is_guid_lookup(path, 2) {
            return Some(listing(&[bare("42", "show", "com.plexapp.agents.thetvdb://70001?lang=it", "Example Show")]));
        }
        path.starts_with("/hubs/search?").then(|| hub("show", &[]))
    });
    assert!(matches!(no_episodes, Err(GuidLookupError::Unanswered)));
}

#[test]
fn a_copy_that_came_without_versions_is_read_again_and_kept_when_the_read_fails() {
    let query = movie("Example", None, ids(Some(PLEX_MOVIE), None, None, None));
    let lookup = |path: &str| is_guid_lookup(path, 1).then(|| listing(&[bare("71", "movie", PLEX_MOVIE, "Example")]));
    let (read, seen) = search(&query, |path| {
        lookup(path).or_else(|| {
            path.starts_with("/library/metadata/71?").then(|| listing(&[row("71", "movie", PLEX_MOVIE, "Example", 2001, &[])]))
        })
    });
    let read = read.expect("answered");
    assert_eq!(read.rows.iter().map(|row| row.media.len()).collect::<Vec<_>>(), vec![1]);
    assert!(seen.iter().any(|path| path.starts_with("/library/metadata/71?") && path.contains("skipRefresh=1")), "{seen:?}");
    let (failed, _) = search(&query, lookup);
    assert_eq!(keys(failed), Ok(vec!["71".to_owned()]));
}

#[test]
fn the_requests_carry_guids_types_and_search_kinds() {
    let guids = vec![PLEX_MOVIE.to_owned(), "com.plexapp.agents.imdb://tt0000001?".to_owned()];
    assert_eq!(
        guid_copies_path(GuidKind::Movie, &guids),
        "/library/all?type=1&guid=plex%3A%2F%2Fmovie%2F000000000000000000000011,com.plexapp.agents.imdb%3A%2F%2Ftt0000001%3F&includeGuids=1"
    );
    assert!(guid_copies_path(GuidKind::Show, &guids).starts_with("/library/all?type=2&"));
    let search = title_search_path(GuidKind::Show, "A & B");
    assert!(search.starts_with("/hubs/search?query=A%20%26%20B&"), "{search}");
    assert!(search.ends_with("&searchTypes=tv&includeGuids=1&limit=50"), "{search}");
    assert!(title_search_path(GuidKind::Movie, "A").contains("&searchTypes=movies&"));
    assert_eq!(catalogue_item_path("7"), "/library/metadata/7?includeGuids=1&skipRefresh=1");
}

#[test]
fn nothing_found_has_no_route() {
    let query = movie("Example", None, ids(None, Some("tt0000001"), None, None));
    let (found, _) = search(&query, |path| {
        if is_guid_lookup(path, 1) {
            return Some(listing(&[]));
        }
        path.starts_with("/hubs/search?").then(|| hub("movie", &[]))
    });
    assert_eq!(route(&found), None);
    assert_eq!(keys(found), Ok(Vec::new()));
}

#[test]
fn titles_fold_to_letters_and_digits_and_years_agree_within_one() {
    assert_eq!(fold_title("Léon: The Professional (Director's Cut)"), "léontheprofessionaldirectorscut");
    assert_eq!(fold_title("WALL·E"), fold_title("wall-e"));
    assert_eq!(fold_title(" !? "), "");
    for (wanted, found, agree) in [
        (Some(2001), Some(2001), true),
        (Some(2001), Some(2002), true),
        (Some(2001), Some(2000), true),
        (Some(2001), Some(2003), false),
        (Some(2001), Some(1999), false),
        (None, Some(1999), true),
        (Some(2001), None, true),
    ] {
        assert_eq!(years_agree(wanted, found), agree, "{wanted:?} {found:?}");
    }
}
