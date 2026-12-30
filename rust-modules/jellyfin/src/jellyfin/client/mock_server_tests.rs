//! The client against `tests/mock_jellyfin.py` over real HTTP: the requests `paths` builds reach a
//! server that answers them, and what it answers in Jellyfin's own shapes parses into the model.
//! The canned-answer tests in `tests.rs` prove the client's logic; these prove the wire between it
//! and a server, which the canned answers cannot.
//!
//! The transport sends through `plx_net` directly, without `CurlTransport`'s credential gate: the
//! mock listens on plaintext loopback, which the gate refuses without a grant, and the gate has its
//! own tests. Without `python3` on the PATH, or without libcurl, the tests note it and pass.

use super::*;
use crate::jellyfin::{backend::{hub_key, HubKey}, paths::{SortBy, MOVIE_TYPES}};
use plx_plex::plex::{DeleteResult, PlaylistEdit, PlaylistEntry};
use std::io::{BufRead, BufReader};
use std::process::{Child, Command, Stdio};

/// A running mock, stopped when dropped.
struct Mock {
    child: Child,
    base: String,
}

impl Drop for Mock {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn mock(args: &[&str]) -> Option<Mock> {
    // libcurl is loaded at run time; the app does this at boot.
    if !plx_net::net::global_init() {
        eprintln!("mock_server_tests: no libcurl, skipped");
        return None;
    }
    let script = concat!(env!("CARGO_MANIFEST_DIR"), "/../../tests/mock_jellyfin.py");
    let child = Command::new("python3")
        .args(["-I", script, "--port", "0"])
        .args(args)
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .spawn();
    let Ok(child) = child else {
        eprintln!("mock_server_tests: no python3, skipped");
        return None;
    };
    // Owned from here, so a mock that fails to start is stopped too.
    let mut m = Mock { child, base: String::new() };
    let mut line = String::new();
    let stdout = m.child.stdout.take().expect("the mock's stdout");
    BufReader::new(stdout).read_line(&mut line).expect("the mock's banner");
    // "mock_jellyfin: <name> at http://127.0.0.1:<port> (user mock)"
    let base = line.split(" at ").nth(1).and_then(|s| s.split(' ').next());
    m.base = base.unwrap_or_else(|| panic!("the mock did not start: {line:?}")).trim_start_matches("http://").to_string();
    Some(m)
}

struct Http;

impl Transport for Http {
    fn send(&self, url: &str, verb: Verb, headers: &[String], body: Option<&[u8]>) -> Option<Answer> {
        let mut headers = headers.to_vec();
        if body.is_some() {
            headers.push("Content-Type: application/json".into());
        }
        let r = plx_net::net::request(url, &headers, verb.as_str(), body, plx_net::net::API, false, None, None)?;
        Some(Answer { status: r.status, body: r.body })
    }
}

fn client(m: &Mock) -> JfClient {
    JfClient::new(&format!("http://{}", m.base), crate::jellyfin::backend::identity("mock-device"), Box::new(Http))
}

fn signed_in(m: &Mock) -> JfClient {
    let mut c = client(m);
    c.sign_in("mock", "mock").expect("the mock's own user signs in");
    c
}

fn section(c: &JfClient, kind: &str) -> i64 {
    let libs = c.libraries().expect("the libraries list");
    libs.directory.iter().find(|d| d.kind == kind).and_then(|d| d.key.parse().ok()).expect(kind)
}

/// The first `n` films of the movie library, by title.
fn films(c: &JfClient, n: i64) -> Vec<Metadata> {
    c.library_items(section(c, "movie"), &grid("Movie", 0, n)).unwrap().metadata
}

fn grid(item_types: &str, start: i64, size: i64) -> LibraryPage<'_> {
    LibraryPage {
        item_types,
        sort_by: SortBy::Title,
        descending: false,
        unwatched_only: false,
        genre_id: None,
        start,
        size,
    }
}

#[test]
fn the_mock_is_a_jellyfin_server_and_signs_in_with_a_password_only() {
    let Some(m) = mock(&[]) else { return };
    let mut c = client(&m);
    let info = c.probe().expect("the public description");
    assert!(!info.id.is_empty() && info.server_name.starts_with('s'), "{info:?}");
    assert_eq!(c.sign_in("mock", "wrong"), Err(SignInError::Rejected));
    let s = c.sign_in("mock", "mock").unwrap();
    assert_eq!(s.user_name, "mock");
    assert_eq!(s.server_id, crate::jellyfin::ids::normalize(&info.id));
}

#[test]
fn a_logout_ends_the_token_on_the_server() {
    let Some(m) = mock(&[]) else { return };
    let c = signed_in(&m);
    assert!(c.libraries().is_some(), "the token works before it");
    assert!(c.log_out(), "the server took the logout");
    assert!(c.libraries().is_none(), "the server refuses the ended token");
    assert!(signed_in(&m).libraries().is_some(), "a new sign-in works again");
}

#[test]
fn quick_connect_completes_once_the_code_is_approved() {
    let Some(m) = mock(&["--quick-connect-polls", "2"]) else { return };
    let mut c = client(&m);
    let start = c.quick_connect_start().unwrap();
    assert_eq!(start.code, "123456");
    assert_eq!(c.quick_connect_poll(&start.secret), Ok(None), "not approved on the first poll");
    assert!(c.quick_connect_poll(&start.secret).unwrap().is_some(), "approved on the second");
}

#[test]
fn libraries_grids_and_home_read_the_servers_answers() {
    let Some(m) = mock(&[]) else { return };
    let c = signed_in(&m);
    let movies = section(&c, "movie");
    let shows = section(&c, "show");

    let first = c.library_items(movies, &grid("Movie", 0, 5)).unwrap();
    assert_eq!((first.metadata.len(), first.total_size), (5, 12));
    let rest = c.library_items(movies, &grid("Movie", 5, 40)).unwrap();
    assert_eq!(rest.metadata.len(), 7);
    let titles: Vec<_> = first.metadata.iter().chain(&rest.metadata).map(|m| m.title.clone()).collect();
    let mut sorted = titles.clone();
    sorted.sort();
    assert_eq!(titles, sorted, "sorted by title across pages");

    let series = c.library_items(shows, &grid("Series", 0, 40)).unwrap();
    assert_eq!(series.metadata.len(), 3);
    let seasons = c.children(&series.metadata[0], 0, 40).unwrap();
    assert_eq!(seasons.metadata.len(), 2);
    let episodes = c.children(&seasons.metadata[0], 0, 40).unwrap();
    assert_eq!(episodes.metadata.len(), 4);
    assert!(episodes.metadata.iter().all(|e| e.kind == "episode"), "{:?}", episodes.metadata[0].kind);

    let home = c.home_hubs().unwrap();
    assert!(home.hub.iter().any(|h| !h.metadata.is_empty()), "Home has a recently-added shelf");
}

/// `query`'s letters, each with the grid title its jump lands on (`name` reads what the letter is of).
fn jumps(c: &JfClient, section_key: i64, query: &LibraryPage<'_>, name: fn(&Metadata) -> &str) -> Vec<String> {
    let rows = c.library_items(section_key, query).unwrap().metadata;
    let letters = c.library_letters(section_key, query).unwrap().directory;
    assert_eq!(letters.iter().map(|l| l.size).sum::<i64>(), rows.len() as i64, "every title is counted");
    let mut start = 0;
    letters
        .iter()
        .map(|l| {
            let landed = format!("{} {}", l.title, name(&rows[start]));
            start += l.size as usize;
            landed
        })
        .collect()
}

#[test]
fn a_letter_starts_where_the_grid_lists_its_first_title() {
    const TITLES: &str = "9 Lanes,Zebra,ábaco,Bridge,[Rec],Eagle,Édito,edge,Bay,Ørsted,Pine,東";
    let Some(m) = mock(&["--titles", TITLES]) else { return };
    let c = signed_in(&m);
    let movies = section(&c, "movie");
    let all = grid("Movie", 0, 100);
    let title: fn(&Metadata) -> &str = |m| &m.title;
    assert_eq!(jumps(&c, movies, &all, title), ["# 9 Lanes", "A ábaco", "B Bay", "E Eagle", "O Ørsted", "P Pine", "Z Zebra", "東 東"]);

    for genre in c.library_genres(movies, "Movie").unwrap().directory {
        jumps(&c, movies, &LibraryPage { genre_id: Some(&genre.key), ..all.clone() }, title);
    }

    let bay = films(&c, 100).into_iter().find(|f| f.title == "Bay").unwrap();
    assert!(c.mark_played(&bay.rating_key));
    let unwatched = jumps(&c, movies, &LibraryPage { unwatched_only: true, ..all }, title);
    assert_eq!(unwatched[2], "B Bridge", "the watched film is not counted");

    let episodes = LibraryPage { sort_by: SortBy::Show, ..grid("Episode", 0, 200) };
    let by_show = jumps(&c, section(&c, "show"), &episodes, |m| &m.grandparent_title);
    assert_eq!(by_show[..3], ["# 9 Lanes", "B Bay", "E Eagle"], "an episode is listed under its show");
}

#[test]
fn an_items_page_carries_its_streams_and_people() {
    let Some(m) = mock(&[]) else { return };
    let c = signed_in(&m);
    let rk = films(&c, 1)[0].rating_key.clone();
    let item = c.metadata(&rk).unwrap();
    let part = &item.media[0].part[0];
    let kinds: Vec<_> = part.stream.iter().map(|s| s.stream_type).collect();
    assert_eq!(kinds, [1, 2, 2, 3, 3], "one video, two audio, two subtitle streams");
    assert!(!item.role.is_empty(), "the cast");
    assert!(item.duration > 0);
}

#[test]
fn release_birth_and_death_dates_do_not_move_with_the_servers_zone() {
    let dates = |offset: &str| {
        let m = mock(&["--utc-offset", offset])?;
        let c = signed_in(&m);
        let film = c.metadata(&films(&c, 1)[0].rating_key).unwrap();
        let person = c.person_profile(&film.role[0].tag_key).unwrap();
        Some([film.originally_available_at, person.born_at, person.died_at])
    };
    let Some(utc) = dates("0") else { return };
    assert!(utc.iter().all(|date| !date.is_empty()), "{utc:?}");
    assert_eq!(dates("2"), Some(utc));
}

#[test]
fn a_play_reported_stopped_part_way_is_continued_and_one_played_out_is_marked() {
    let Some(m) = mock(&[]) else { return };
    let c = signed_in(&m);
    let pair = films(&c, 2);
    let (half, whole) = (&pair[0], &pair[1]);

    let verdict = c.playback_info(&half.rating_key, None, None, None, &serde_json::json!({})).verdict().unwrap();
    assert!(verdict.direct_play && verdict.url.is_none(), "{verdict:?}");

    let report = |item: &Metadata, position_ms| {
        c.report(&PlaybackReport {
            item_id: &item.rating_key,
            play_session_id: "ps1",
            state: PlayState::Stopped,
            position_ms,
            audio_index: Some(1),
            subtitle_index: Some(-1),
        })
    };
    assert!(report(half, 600_000));
    assert!(report(whole, whole.duration));

    let deck = c.continue_watching(0, 10).unwrap();
    let ids: Vec<_> = deck.metadata.iter().map(|m| m.rating_key.as_str()).collect();
    assert_eq!(ids, [half.rating_key.as_str()], "only the half-watched film continues");
    assert_eq!(deck.metadata[0].view_offset, 600_000);
    assert!(c.metadata(&whole.rating_key).unwrap().view_count > 0, "the one played out is played");
}

#[test]
fn a_server_that_refuses_an_item_names_its_error() {
    use crate::jellyfin::playback_info::Outcome;
    let Some(m) = mock(&["--playback-error", "NotAllowed"]) else { return };
    let c = signed_in(&m);
    let rk = films(&c, 1)[0].rating_key.clone();
    assert_eq!(c.playback_info(&rk, None, None, None, &serde_json::json!({})), Outcome::Refused("NotAllowed".into()));
}

#[test]
fn a_server_that_must_convert_says_why() {
    let Some(m) = mock(&["--transcode-reasons", "AudioCodecNotSupported"]) else { return };
    let c = signed_in(&m);
    let rk = films(&c, 1)[0].rating_key.clone();
    let v = c.playback_info(&rk, None, None, None, &serde_json::json!({})).verdict().unwrap();
    assert!(!v.direct_play && v.audio_encode && !v.video_encode, "{v:?}");
    assert_eq!(v.reasons, ["AudioCodecNotSupported"]);
}

#[test]
fn a_verdict_is_for_the_audio_track_it_was_read_for() {
    use crate::jellyfin::{playback_info::Encoders, transcode, translate::stream_id};
    use plx_plex::plex::{AudioEnhancements, EncodeContract, TranscodeDelivery, TranscodeOffset, TranscodeSource, TranscodeSpec, TranscodeSubtitles};
    let Some(m) = mock(&["--transcode-reasons", "AudioCodecNotSupported"]) else { return };
    let c = signed_in(&m);
    let film = films(&c, 1).remove(0);
    let verdict = c.playback_info(&film.rating_key, None, Some(1), None, &serde_json::json!({})).verdict().unwrap();
    assert!(verdict.url.as_deref().is_some_and(|u| u.contains("AudioStreamIndex=1")), "{verdict:?}");
    let caps = plx_os::devcaps::Caps::assumed();
    let no_audio = |_: &str, _: i64, _: i64| false;
    let dev = transcode::Device { caps: &caps, audio_target: "ac3", audio_ok: &no_audio, force_video_encode: false, force_audio_encode: true, encoders: Encoders::ALL };
    let planned = |audio: i64| {
        let spec = TranscodeSpec {
            caps: &caps,
            source: TranscodeSource::Library(&film.rating_key),
            session: "s1",
            encoder_session: "s1",
            contract: EncodeContract { remux: false, delivery: TranscodeDelivery::ProgressiveMkv, no_video_copy: false, ceiling: None, audio: AudioEnhancements::NONE },
            media_index: 0,
            audio_stream_id: audio,
            subtitles: TranscodeSubtitles::None,
            offset: TranscodeOffset::Fresh,
        };
        transcode::plan(films(&c, 1).remove(0), &spec, &dev).unwrap()
    };
    assert!(verdict.is_for_audio(planned(stream_id(1)).audio_index), "the track it was read for");
    assert!(!verdict.is_for_audio(planned(stream_id(2)).audio_index), "the other track");
}

/// The films in the order they came out, which is the order the mock hands them to its collections.
fn films_by_release(c: &JfClient) -> Vec<Metadata> {
    let mut films = films(c, 100);
    films.sort_by_key(|f| f.year);
    films
}

/// The rating keys of `rows`, in order.
fn rks(rows: &[Metadata]) -> Vec<String> {
    rows.iter().map(|r| r.rating_key.clone()).collect()
}

#[test]
fn a_films_collection_is_the_first_with_company_and_its_link_finds_it() {
    use plx_plex::plex::collections::{related_collection_hub, resolve_tag};
    let Some(m) = mock(&[]) else { return };
    let c = signed_in(&m);
    let films = films_by_release(&c);
    let collections = c.library_items(section(&c, "movie"), &grid("BoxSet", 0, 100)).unwrap().metadata;
    // The films of the shelf on film `n`'s page, having opened the collection its heading links to.
    let shelf = |n: usize| {
        let hub = c.collection_hub(&films[n].rating_key)?;
        let (section, tag) = related_collection_hub(&hub.hub_identifier, &hub.key).expect("a collection hub");
        assert!(c.library_kind(section).is_some(), "the link names a library: {}", hub.key);
        let linked = resolve_tag(&collections, tag, "").expect("the link names a collection");
        assert_eq!(rks(&hub.metadata), rks(&c.children(linked, 0, 100).unwrap().metadata), "the link opens what the shelf lists");
        assert_eq!((hub.title.as_str(), hub.total_size), (linked.title.as_str(), linked.child_count));
        Some(hub.metadata.iter().map(|r| films.iter().position(|f| f.rating_key == r.rating_key).unwrap()).collect::<Vec<_>>())
    };
    assert_eq!(shelf(0), Some(vec![0, 1, 2, 3]));
    assert_eq!(shelf(4), None, "the only film of its collection");
    assert_eq!(shelf(5), Some(vec![5, 6]), "its first collection holds it alone");
    assert_eq!((shelf(7), shelf(9)), (Some(vec![7, 8]), Some(vec![9, 10])), "two collections of one name");
    assert_eq!(shelf(11), None, "in no collection");
}

#[test]
fn a_server_without_the_collections_route_has_no_collection_shelf() {
    let Some(m) = mock(&["--server-version", "10.11.5"]) else { return };
    let c = signed_in(&m);
    assert!(c.collection_hub(&films_by_release(&c)[0].rating_key).is_none());
}

/// The collection whose members the shelf `hub` lists.
fn collection_of(hub: &Hub) -> Option<&str> {
    match hub_key(&hub.key) {
        Some(HubKey::Collection(id)) => Some(id),
        _ => None,
    }
}

/// Home's shelves of favourite collections.
fn collection_shelves(c: &JfClient) -> Vec<Hub> {
    let home = c.home_hubs().unwrap().hub;
    home.into_iter().filter(|h| collection_of(h).is_some()).collect()
}

#[test]
fn home_lists_the_favourite_collections_by_name_and_pages_them_as_their_page_does() {
    let Some(m) = mock(&["--favorite-collections", "3,0,60"]) else { return };
    let c = signed_in(&m);
    let shelves = collection_shelves(&c);
    let mut sizes: Vec<_> = shelves.iter().map(|h| (h.metadata.len(), h.total_size)).collect();
    sizes.sort();
    assert_eq!(sizes, [(3, 3), (24, 60)], "the empty one has no shelf");
    assert!(shelves.is_sorted_by_key(|h| &h.title), "by name");

    let big = shelves.iter().find(|h| h.total_size == 60).and_then(collection_of).unwrap();
    let paged: Vec<_> = (0..60).step_by(24).flat_map(|at| rks(&c.collection_page(big, at, 24).unwrap().metadata)).collect();
    assert_eq!(paged.len(), 60);
    assert_eq!(paged, rks(&c.children_of(big, 0, 100).unwrap().metadata), "the shelf goes on as the collection's page lists it");
}

#[test]
fn the_favorites_tab_lists_every_favourite_collection_with_its_size() {
    let Some(m) = mock(&["--favorite-collections", "3,0"]) else { return };
    let c = signed_in(&m);
    let film = &films(&c, 1)[0].rating_key;
    assert!(c.set_favorite(film, true));
    let mut listed: Vec<_> = c.favorite_titles(0, 0).unwrap().metadata.into_iter().map(|m| (m.kind, m.child_count)).collect();
    listed.sort();
    assert_eq!(listed, [("collection".into(), 0), ("collection".into(), 3), ("movie".into(), 0)], "the empty one too");
}

#[test]
fn a_collection_marked_or_unmarked_joins_or_leaves_home() {
    let Some(m) = mock(&[]) else { return };
    let c = signed_in(&m);
    let collection = &c.library_items(section(&c, "movie"), &grid("BoxSet", 0, 100)).unwrap().metadata[0].rating_key;
    assert!(collection_shelves(&c).is_empty());
    assert!(c.set_favorite(collection, true));
    assert_eq!(collection_shelves(&c).iter().map(collection_of).collect::<Vec<_>>(), [Some(collection.as_str())]);
    assert!(c.set_favorite(collection, false));
    assert!(collection_shelves(&c).is_empty());
}

#[test]
fn a_playlist_is_made_filled_reordered_renamed_and_deleted() {
    let Some(m) = mock(&[]) else { return };
    let c = signed_in(&m);
    let seeded = c.playlists().unwrap().len();
    let three = films(&c, 3);
    let rk = |n: usize| three[n].rating_key.clone();

    assert!(c.edit_playlist(&PlaylistEdit::Create { title: "s0000aaaa".into(), items: vec![rk(0), rk(1)] }));
    let made = c.playlists().unwrap().into_iter().find(|p| p.title == "s0000aaaa").expect("the new playlist");
    assert_eq!(made.count, 2);
    let playlist = made.rk.clone();
    assert!(c.edit_playlist(&PlaylistEdit::Add { playlist: playlist.clone(), items: vec![rk(2)] }));
    let entries = c.playlist_entries(&playlist).unwrap();
    let order = |entries: &[PlaylistEntry]| entries.iter().map(|e| e.item.rating_key.clone()).collect::<Vec<_>>();
    assert_eq!(order(&entries), [rk(0), rk(1), rk(2)]);

    let last = PlaylistEdit::Move { playlist: playlist.clone(), entry: entries[2].entry.clone(), to: 0 };
    assert!(c.edit_playlist(&last));
    let entries = c.playlist_entries(&playlist).unwrap();
    assert_eq!(order(&entries), [rk(2), rk(0), rk(1)]);
    assert!(c.edit_playlist(&PlaylistEdit::Remove { playlist: playlist.clone(), entry: entries[1].entry.clone() }));
    assert_eq!(order(&c.playlist_entries(&playlist).unwrap()), [rk(2), rk(1)]);

    assert!(c.edit_playlist(&PlaylistEdit::Rename { playlist: playlist.clone(), title: "s0000bbbb".into() }));
    assert!(c.playlists().unwrap().iter().any(|p| p.rk == playlist && p.title == "s0000bbbb"));
    assert!(c.edit_playlist(&PlaylistEdit::Delete { playlist: playlist.clone() }));
    assert_eq!(c.playlists().unwrap().len(), seeded, "only the seeded playlists are left");
}

#[test]
fn a_deleted_film_leaves_the_library() {
    let Some(m) = mock(&[]) else { return };
    let c = signed_in(&m);
    let before = films(&c, 100);
    let doomed = before[0].rating_key.clone();
    assert_eq!(c.delete_media(&doomed, &mut || true), DeleteResult::Deleted);
    let after = films(&c, 100);
    assert_eq!(after.len(), before.len() - 1);
    assert!(after.iter().all(|f| f.rating_key != doomed));
    assert_eq!(c.delete_media(&doomed, &mut || true), DeleteResult::Missing);
}

#[test]
fn a_watch_party_room_is_listed_joined_and_left_on_the_server() {
    use crate::jellyfin::syncplay::{Answer as Said, Request};
    let Some(m) = mock(&["--syncplay-room", "s0000cafe"]) else { return };
    let c = signed_in(&m);
    let Said::Groups(Some(groups)) = c.syncplay(&Request::List) else { panic!("no list") };
    let [room] = groups.as_slice() else { panic!("one seeded room: {groups:?}") };
    assert_eq!((room.name.as_str(), room.people.len()), ("s0000cafe", 1));
    assert_eq!(c.syncplay(&Request::Join { group: room.id.clone() }), Said::Done(Some(204)));
    let Said::Groups(Some(groups)) = c.syncplay(&Request::List) else { panic!("no list") };
    assert_eq!(groups[0].people.len(), 2, "the app is in the room");
    let Said::Time(Some(ms)) = c.syncplay(&Request::Time) else { panic!("no server time") };
    assert!(ms > 1_700_000_000_000, "{ms}");
    assert_eq!(c.syncplay(&Request::Leave), Said::Done(Some(204)));
}

/// A token signed in by an older install is recorded under another device. The socket carries only
/// the token, so the server files it under that device; the group's messages reach it only if the
/// requests are filed there too, which they are when they leave the device to the token.
#[test]
fn a_group_joined_with_a_token_from_an_older_install_is_heard_on_the_socket() {
    use crate::jellyfin::syncplay::{Answer as Said, Request};
    let Some(m) = mock(&["--syncplay-room", "s0000cafe", "--token-device", "older-install"]) else { return };
    let c = signed_in(&m);
    let Said::Groups(Some(groups)) = c.syncplay(&Request::List) else { panic!("no list") };
    assert_eq!(c.syncplay(&Request::Join { group: groups[0].id.clone() }), Said::Done(Some(204)));
    let state = Http.send(&format!("http://{}/_mock/syncplay?do=state", m.base), Verb::Post, &[], None).expect("the mock answers");
    let state: serde_json::Value = serde_json::from_slice(&state.body).expect("json");
    assert_eq!(state["Heard"], true, "the join is filed under the socket's session: {state}");
}

/// Have the mock fail the next `n` requests whose address holds `path` (`-1`: every one, `0`: none).
fn fail(m: &Mock, path: &str, n: i32) {
    Http.send(&format!("http://{}/_mock/fail?path={path}&n={n}", m.base), Verb::Post, &[], None).expect("the mock answers");
}

fn shelf_ids(c: &JfClient) -> Option<Vec<String>> {
    Some(c.home_hubs()?.hub.iter().map(|h| h.hub_identifier.clone()).collect())
}

#[test]
fn a_refresh_that_loses_a_shelf_fails_and_the_next_one_recovers_it() {
    let Some(m) = mock(&["--favorite-collections", "3"]) else { return };
    let c = signed_in(&m);
    let shown = shelf_ids(&c).unwrap();
    assert!(shown.iter().any(|id| id == "home.movies.recent"), "Recently Added is a shelf: {shown:?}");

    fail(&m, "items/latest", -1);
    assert_eq!(shelf_ids(&c), None, "Home keeps the shelves it shows");
    fail(&m, "items/latest", 0);
    assert_eq!(shelf_ids(&c), Some(shown));
}

#[test]
fn a_shelf_that_keeps_failing_is_left_out_after_a_few_refusals() {
    let Some(m) = mock(&[]) else { return };
    let c = signed_in(&m);
    let shown = shelf_ids(&c).unwrap();
    fail(&m, "items/latest", -1);
    for _ in 0..3 {
        assert_eq!(shelf_ids(&c), None);
    }
    let left = shelf_ids(&c).expect("Home goes on without it");
    assert!(left.len() < shown.len() && !left.iter().any(|id| id == "home.movies.recent"), "{left:?}");
}

#[test]
fn a_shelf_that_never_answered_is_left_out_and_the_rest_stays() {
    let Some(m) = mock(&[]) else { return };
    fail(&m, "items/latest", -1);
    let c = signed_in(&m);
    let shown = shelf_ids(&c).unwrap();
    assert!(!shown.iter().any(|id| id == "home.movies.recent"), "{shown:?}");
    assert!(!shown.is_empty());
}

/// The mock's deck: the next episode of a show whose first one was played out.
fn deck_with_next_up(m: &Mock) -> JfClient {
    let c = signed_in(m);
    let show = c.library_items(section(&c, "show"), &grid("Series", 0, 1)).unwrap().metadata.remove(0);
    let season = c.children_of(&show.rating_key, 0, 1).unwrap().metadata.remove(0);
    let first = c.children_of(&season.rating_key, 0, 1).unwrap().metadata.remove(0);
    assert!(c.report(&PlaybackReport {
        item_id: &first.rating_key,
        play_session_id: "ps1",
        state: PlayState::Stopped,
        position_ms: first.duration,
        audio_index: None,
        subtitle_index: None,
    }));
    c.forget_recent();
    c
}

#[test]
fn a_deck_whose_next_up_fails_is_not_read_as_having_none() {
    let Some(m) = mock(&[]) else { return };
    let c = deck_with_next_up(&m);
    let before = c.deck(0, 20).unwrap().metadata.len();
    assert!(before > 0, "the next episode is up");

    c.forget_recent();
    fail(&m, "shows/nextup", -1);
    assert!(c.deck(0, 20).is_none(), "the deck it showed stays");
    fail(&m, "shows/nextup", 0);
    assert_eq!(c.deck(0, 20).map(|d| d.metadata.len()), Some(before));
}

#[test]
fn a_deck_that_never_had_its_next_up_still_continues() {
    let Some(m) = mock(&[]) else { return };
    let c = deck_with_next_up(&m);
    fail(&m, "shows/nextup", -1);
    assert_eq!(c.deck(0, 20).map(|d| d.metadata.len()), Some(0));
}

/// Home and music video libraries are the app's Videos, and their videos are listed, continued, kept as
/// favourites and credited to their actors as films are.
#[test]
fn videos_are_listed_continued_and_favourites_as_films_are() {
    let Some(m) = mock(&["--home-videos", "2", "--music-videos", "2"]) else { return };
    let c = signed_in(&m);
    let libs = c.libraries().unwrap().directory;
    let videos: Vec<i64> = libs.iter().filter(|l| l.is_other_videos()).map(|l| l.key.parse().unwrap()).collect();
    assert_eq!((libs.len(), videos.len()), (4, 2));
    let home = shelf_ids(&c).unwrap();
    assert_eq!(home.iter().filter(|id| *id == "home.movies.recent").count(), 1, "the films' alone: {home:?}");
    for key in videos {
        assert!(home.contains(&format!("movie.recentlyadded.{key}")), "{home:?}");
        let rows = c.library_items(key, &grid(MOVIE_TYPES, 0, 9)).unwrap().metadata;
        assert_eq!(rows.iter().map(|r| r.kind.as_str()).collect::<Vec<_>>(), ["movie", "movie"]);
        let rk = rows[0].rating_key.as_str();
        let actor = c.metadata(rk).unwrap().role[0].tag_key.clone();
        assert!(c.set_favorite(rk, true));
        assert!(c.report(&PlaybackReport {
            item_id: rk,
            play_session_id: "ps1",
            state: PlayState::Stopped,
            position_ms: 60_000,
            audio_index: Some(1),
            subtitle_index: Some(-1),
        }));
        for (what, list) in [
            ("its Favorites row", c.favorites_in(key, 0, 9)),
            ("the Favorites tab", c.favorite_titles(0, 9)),
            ("Continue Watching", c.continue_watching_in(key, 0, 9)),
            ("Recently Added", c.latest(key, 9)),
            ("its actor's titles", c.person_media(&actor)),
        ] {
            assert!(list.unwrap().metadata.iter().any(|r| r.rating_key == rk), "{what}");
        }
    }
}
