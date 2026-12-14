use super::*;
use plx_owp::json::Text;
use std::cell::RefCell;

fn item(json: &str) -> Metadata {
    let json = format!(r#"{{"MediaContainer":{{"size":1,"Metadata":[{json}]}}}}"#);
    let mut container = serde_json::from_slice::<plx_plex::plex::Envelope>(json.as_bytes()).expect("parse").media_container;
    container.metadata.remove(0)
}

fn movie_row(key: &str, versions: &[(i64, &[(i64, i64, &str)])]) -> String {
    let versions: Vec<String> = versions
        .iter()
        .map(|(id, parts)| {
            let parts: Vec<String> = parts
                .iter()
                .map(|(duration, size, file)| format!(r#"{{"id":{id}9,"duration":{duration},"size":{size},"file":"{file}"}}"#))
                .collect();
            format!(r#"{{"id":{id},"Part":[{}]}}"#, parts.join(","))
        })
        .collect();
    format!(r#"{{"ratingKey":"{key}","type":"movie","guid":"plex://movie/000000000000000000000001","title":"Example","Media":[{}]}}"#, versions.join(","))
}

fn object(members: &[(&str, Json)]) -> Json {
    Json::Object(members.iter().map(|(name, value)| (Text::new(name), value.clone())).collect())
}

fn text(value: &str) -> Json {
    Json::Str(Text::new(value))
}

fn movie_descriptor(ext: Option<Json>) -> Json {
    let mut members = vec![
        ("kind", text("movie")),
        ("title", text("Example")),
        ("year", Json::Int(2001)),
        ("ids", object(&[("imdb", text("tt0000001"))])),
    ];
    if let Some(ext) = ext {
        members.push(("ext", ext));
    }
    object(&members)
}

fn plezy(server: &str, item: &str, version: &str) -> Json {
    object(&[(PLEZY_EXT, object(&[("server", text(server)), ("item", text(item)), ("version", text(version))]))])
}

#[derive(Default)]
struct Shelf {
    servers: Vec<&'static str>,
    items: Vec<(&'static str, &'static str, String)>,
    copies: Vec<(&'static str, Option<Vec<String>>, Option<FoundBy>)>,
    asked: RefCell<Vec<String>>,
}

impl Library for Shelf {
    fn servers(&self) -> Vec<String> {
        self.servers.iter().map(|server| (*server).to_owned()).collect()
    }

    fn item(&self, machine: &str, rating_key: &str) -> Option<Metadata> {
        self.asked.borrow_mut().push(format!("item {machine} {rating_key}"));
        self.items.iter().find(|(m, key, _)| *m == machine && *key == rating_key).map(|(_, _, json)| item(json))
    }

    fn copies(&self, machine: &str, _query: &TitleQuery) -> Result<TitleCopies, GuidLookupError> {
        self.asked.borrow_mut().push(format!("copies {machine}"));
        let (_, rows, route) = self.copies.iter().find(|(m, _, _)| *m == machine).ok_or(GuidLookupError::Unanswered)?;
        let rows = rows.as_ref().ok_or(GuidLookupError::Unanswered)?;
        Ok(TitleCopies { rows: rows.iter().map(|json| item(json)).collect(), route: *route })
    }
}

fn references(resolution: &Resolution) -> Vec<String> {
    resolution.answer.as_ref().map(|found| found.iter().map(|candidate| candidate.reference.clone()).collect()).unwrap_or_default()
}

#[test]
fn the_plezy_shortcut_is_used_for_a_server_this_profile_reaches_and_leads_with_the_shared_version() {
    let shelf = Shelf {
        servers: vec!["m1"],
        items: vec![("m1", "11", movie_row("11", &[(101, &[(5_400_000, 10, "/a/Example.mkv")]), (102, &[(5_400_000, 20, "/b/Example.mkv")])]))],
        copies: vec![("m1", Some(Vec::new()), None)],
        ..Shelf::default()
    };
    let resolution = resolve(&movie_descriptor(Some(plezy("m1", "11", "102"))), &shelf);
    assert_eq!(references(&resolution), vec!["m1:11:102".to_owned(), "m1:11:101".to_owned()]);
    assert_eq!(resolution.via, Some(Via::Plezy));

    let elsewhere = resolve(&movie_descriptor(Some(plezy("m9", "11", "102"))), &shelf);
    assert!(references(&elsewhere).is_empty());
    assert!(shelf.asked.borrow().iter().all(|asked| !asked.starts_with("item m9")), "{:?}", shelf.asked.borrow());
}

#[test]
fn a_copy_found_by_the_shortcut_and_by_the_library_is_one_candidate() {
    let row = movie_row("11", &[(101, &[(5_400_000, 10, "/a/x.mkv")])]);
    let shelf = Shelf {
        servers: vec!["m1"],
        items: vec![("m1", "11", row.clone())],
        copies: vec![("m1", Some(vec![row]), Some(FoundBy::Id))],
        ..Shelf::default()
    };
    let resolution = resolve(&movie_descriptor(Some(plezy("m1", "11", "101"))), &shelf);
    assert_eq!(references(&resolution), vec!["m1:11:101".to_owned()]);
    assert_eq!(resolution.via, Some(Via::Plezy));
}

#[test]
fn a_resolution_names_the_parts_of_every_version_it_offers() {
    let shared = movie_row("11", &[(101, &[(5_400_000, 10, "/a/x.mkv")]), (102, &[(3_000_000, 10, "/b/x.cd1.mkv"), (2_400_000, 10, "/b/x.cd2.mkv")]), (103, &[])]);
    let other = movie_row("21", &[(201, &[(5_400_000, 10, "/c/x.mkv")])]);
    let shelf = Shelf {
        servers: vec!["m1"],
        items: vec![("m1", "11", shared)],
        copies: vec![("m1", Some(vec![other]), Some(FoundBy::Id))],
        ..Shelf::default()
    };
    let resolution = resolve(&movie_descriptor(Some(plezy("m1", "11", "102"))), &shelf);
    let parts: std::collections::BTreeMap<String, Vec<i64>> = resolution.parts.iter().cloned().collect();
    let mut offered = references(&resolution);
    offered.sort();
    assert_eq!(parts.keys().cloned().collect::<Vec<_>>(), offered);
    assert_eq!(parts["m1:11:101"], vec![1019]);
    assert_eq!(parts["m1:11:102"], vec![1029, 1029]);
    assert_eq!(parts["m1:21:201"], vec![2019]);
}

#[test]
fn a_shortcut_item_of_another_kind_or_a_malformed_one_is_not_read_as_the_title() {
    let shelf = Shelf {
        servers: vec!["m1"],
        items: vec![("m1", "11", movie_row("11", &[(101, &[(5_400_000, 10, "/a/x.mkv")])]).replace(r#""type":"movie""#, r#""type":"episode""#))],
        copies: vec![("m1", Some(Vec::new()), None)],
        ..Shelf::default()
    };
    assert!(references(&resolve(&movie_descriptor(Some(plezy("m1", "11", ""))), &shelf)).is_empty());
    for (server, item, version) in [("m1", "../11", ""), ("m1", "11", "a"), ("", "11", ""), ("m1", "", "")] {
        assert!(shortcut(&movie_descriptor(Some(plezy(server, item, version)))).is_none(), "{server:?} {item:?} {version:?}");
    }
}

#[test]
fn every_server_of_the_profile_is_asked_and_each_playable_version_is_a_candidate() {
    let shelf = Shelf {
        servers: vec!["m1", "m2"],
        copies: vec![
            ("m1", Some(vec![movie_row("11", &[(101, &[(5_400_000, 10, "/a/x.mkv")]), (102, &[])])]), Some(FoundBy::Id)),
            ("m2", Some(vec![movie_row("21", &[(201, &[(5_400_000, 30, "/c/x.mkv")])])]), Some(FoundBy::Title)),
        ],
        ..Shelf::default()
    };
    let resolution = resolve(&movie_descriptor(None), &shelf);
    assert_eq!(references(&resolution), vec!["m1:11:101".to_owned(), "m2:21:201".to_owned()]);
    assert_eq!(resolution.via, Some(Via::Guid));
    assert_eq!(resolution.unanswered, 0);
}

#[test]
fn a_server_that_does_not_answer_is_an_error_only_when_nothing_was_found() {
    let silent = Shelf { servers: vec!["m1", "m2"], copies: vec![("m1", None, None), ("m2", Some(Vec::new()), None)], ..Shelf::default() };
    let resolution = resolve(&movie_descriptor(None), &silent);
    assert!(resolution.answer.is_err());
    assert_eq!(resolution.unanswered, 1);
    let partial = Shelf {
        servers: vec!["m1", "m2"],
        copies: vec![("m1", None, None), ("m2", Some(vec![movie_row("21", &[(201, &[(5_400_000, 30, "/c/x.mkv")])])]), Some(FoundBy::Id))],
        ..Shelf::default()
    };
    let resolution = resolve(&movie_descriptor(None), &partial);
    assert_eq!(references(&resolution), vec!["m2:21:201".to_owned()]);
    assert_eq!(resolution.unanswered, 1);
}

#[test]
fn a_version_without_a_length_asks_for_a_probe_that_reads_the_item_again() {
    let unknown = movie_row("11", &[(101, &[(0, 10, "/a/x.mkv")]), (102, &[(0, 20, "/b/x.mkv")])]);
    let found = candidates("m1", &item(&unknown), None);
    assert_eq!(found.iter().map(|candidate| (candidate.duration_ms, candidate.probe)).collect::<Vec<_>>(), vec![(None, true), (None, true)]);
    let single = item(&movie_row("12", &[(121, &[(0, 10, "/a/x.mkv")])]).replace(r#""title":"Example""#, r#""title":"Example","duration":4000"#));
    assert_eq!(candidates("m1", &single, None)[0].duration_ms, Some(4000));
    let shelf = Shelf {
        servers: vec!["m1"],
        items: vec![("m1", "11", movie_row("11", &[(101, &[(3000, 10, "/a/x.mkv"), (2000, 10, "/a/y.mkv")]), (102, &[(0, 20, "/b/x.mkv")])]))],
        ..Shelf::default()
    };
    assert_eq!(probe("m1:11:101", &shelf), Some(5000));
    assert_eq!(probe("m1:11:102", &shelf), None);
    assert_eq!(probe("m1:11:103", &shelf), None);
}

#[test]
fn sizes_add_up_over_known_parts_and_a_name_is_given_only_for_one_part() {
    let row = item(&movie_row("11", &[
        (101, &[(1000, 10, "/a/One.mkv")]),
        (102, &[(1000, 10, "/a/Two.cd1.mkv"), (1000, 15, "/a/Two.cd2.mkv")]),
        (103, &[(1000, 0, "C:\\\\media\\\\Three.mkv")]),
    ]));
    let found = candidates("m1", &row, None);
    let facts: Vec<_> = found.iter().map(|candidate| (candidate.size_bytes, candidate.name.clone())).collect();
    assert_eq!(facts, vec![
        (Some(10), Some("One.mkv".to_owned())),
        (Some(25), None),
        (None, Some("Three.mkv".to_owned())),
    ]);
}

#[test]
fn a_descriptor_becomes_a_title_query_with_its_ids_checked_first() {
    let episode = object(&[
        ("kind", text("episode")),
        ("title", text("Pilot")),
        ("ids", object(&[("imdb", text("tt0000002")), ("plex", text("plex://episode/,"))])),
        ("series", object(&[("title", text("Example Show")), ("year", Json::Int(2010)), ("ids", object(&[("tvdb", text("70001"))]))])),
        ("season", Json::Int(1)),
        ("episode", Json::Int(2)),
    ]);
    let Some(TitleQuery::Episode { show, season, episode, ids }) = query_of(&episode) else { panic!("an episode query") };
    assert_eq!((show.title.as_str(), show.year, show.ids.tvdb.as_deref(), season, episode), ("Example Show", Some(2010), Some("70001"), 1, 2));
    assert_eq!((ids.imdb.as_deref(), ids.plex), (Some("tt0000002"), None));
    let movie = object(&[("kind", text("movie")), ("title", text("Example")), ("ids", object(&[("tmdb", text("1&x=2"))]))]);
    let Some(TitleQuery::Movie(identity)) = query_of(&movie) else { panic!("a movie query") };
    assert!(identity.ids.is_empty() && identity.year.is_none());
    assert!(query_of(&object(&[("kind", text("video")), ("title", text("Clip"))])).is_none());
    assert!(query_of(&object(&[("kind", text("episode")), ("title", text("Pilot"))])).is_none());
}

#[test]
fn references_round_trip_and_anything_else_is_refused() {
    assert_eq!(parse_reference("m1:11:102"), Some(("m1", "11", 102)));
    for reference in ["m1:abc:1", "m1:11:x", ":11:1", "11:1", "m1:11:"] {
        assert_eq!(parse_reference(reference), None, "{reference}");
    }
}

#[test]
fn log_lines_carry_counts_and_the_route_never_a_title_an_id_or_a_reference() {
    let shelf = Shelf {
        servers: vec!["f00dfeed"],
        copies: vec![("f00dfeed", Some(vec![movie_row("4321", &[(8765, &[(5_400_000, 10, "/Secret/Example.Title.mkv")])])]), Some(FoundBy::Id))],
        ..Shelf::default()
    };
    let resolution = resolve(&movie_descriptor(None), &shelf);
    let line = resolve_line(7, &resolution);
    assert_eq!(line, "watchparty: resolve #7: 1 candidate(s) via guid");
    let silent = Resolution { answer: Err(HostError::new("a server did not answer")), via: None, unanswered: 2, parts: Vec::new() };
    assert_eq!(resolve_line(8, &silent), "watchparty: resolve #8: no answer, 2 server(s) did not answer");
    for line in [line, resolve_line(8, &silent), probe_line(9, Some(5000)), probe_line(9, None)] {
        for secret in ["Example", "tt0000001", "f00dfeed", "4321", "8765", "Secret", "5400000", "5000"] {
            assert!(!line.contains(secret), "{line} has {secret}");
        }
    }
}

fn json(text: &str) -> Json {
    plx_owp::json::read(text).expect("valid JSON").value
}

#[test]
fn a_movie_is_described_with_its_ids_year_version_length_and_file_hints() {
    let row = item(
        r#"{"ratingKey":"11","type":"movie","guid":"plex://movie/000000000000000000000001","title":"Example\tTitle\u200e","year":2001,
            "Guid":[{"id":"imdb://tt0000001"},{"id":"tmdb://10001"}],
            "Media":[{"id":101,"Part":[{"id":1011,"duration":3000,"size":10,"file":"/a/Example.cd1.mkv"},{"id":1012,"duration":2000,"size":15,"file":"/a/Example.cd2.mkv"}]}]}"#,
    );
    let media = describe(&row, None, row.media.first(), Some(9)).expect("a descriptor");
    assert_eq!(
        media,
        json(r#"{"kind":"movie","title":"Example Title","year":2001,"ids":{"imdb":"tt0000001","tmdb":"10001","plex":"plex://movie/000000000000000000000001"},"durationMs":5000,"file":{"sizeBytes":25}}"#)
    );
}

#[test]
fn an_episode_is_described_through_its_show_with_no_year_and_never_the_show_length() {
    let shelf = Shelf {
        servers: vec!["m1"],
        items: vec![
            ("m1", "51", r#"{"ratingKey":"51","type":"episode","guid":"plex://episode/000000000000000000000051","title":"Pilot","year":2010,"index":2,"parentIndex":1,"grandparentRatingKey":"41","grandparentTitle":"Example Show",
                "Guid":[{"id":"imdb://tt0000020"}],"Media":[{"id":510,"Part":[{"id":5101,"size":30,"file":"/s/Example.S01E02.mkv"}]}]}"#.to_owned()),
            ("m1", "41", r#"{"ratingKey":"41","type":"show","guid":"plex://show/000000000000000000000041","title":"Example Show","year":2010,"duration":9999000,"Guid":[{"id":"tvdb://70001"}]}"#.to_owned()),
        ],
        ..Shelf::default()
    };
    let (media, reference) = describe_playing("m1", "51", 5101, Some(1_500_000), &shelf).expect("described");
    assert_eq!(reference, "m1:51:510");
    assert_eq!(
        media,
        json(r#"{"kind":"episode","title":"Pilot","ids":{"imdb":"tt0000020","plex":"plex://episode/000000000000000000000051"},"series":{"title":"Example Show","year":2010,"ids":{"tvdb":"70001","plex":"plex://show/000000000000000000000041"}},"season":1,"episode":2,"durationMs":1500000,"file":{"sizeBytes":30,"name":"Example.S01E02.mkv"}}"#)
    );
}

#[test]
fn anything_else_is_a_video_and_a_nameless_item_has_no_descriptor() {
    let clip = item(r#"{"ratingKey":"61","type":"clip","title":"Behind the scenes","year":2001}"#);
    assert_eq!(describe(&clip, None, None, Some(120_000)), Some(json(r#"{"kind":"video","title":"Behind the scenes","durationMs":120000}"#)));
    let nameless = item(r#"{"ratingKey":"62","type":"movie","title":" \u202a "}"#);
    assert_eq!(describe(&nameless, None, None, Some(120_000)), None);
}

#[test]
fn protocol_text_folds_blanks_and_drops_control_and_direction_marks() {
    assert_eq!(descriptor_text("  A \t\n B\u{200e} "), Some("A B".to_owned()));
    assert_eq!(descriptor_text("\u{202a}\u{0007}"), None);
    assert_eq!(descriptor_text("L\u{e9}on"), Some("L\u{e9}on".to_owned()));
    assert_eq!(describe_line(3, true), "watchparty: describe #3: descriptor built");
    assert_eq!(describe_line(4, false), "watchparty: describe #4: descriptor refused");
}
