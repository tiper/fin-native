use super::*;
use super::browse::LETTERS_PAGE;
use plx_plex::plex::PlaylistEdit;

/// Canned answers by path prefix, recording every request.
pub(crate) struct Fake {
    routes: Vec<(&'static str, u16, &'static str)>,
    pub(crate) log: Mutex<Vec<(String, Verb, Option<String>, Vec<String>)>>,
    /// The server stopped answering.
    down: std::sync::atomic::AtomicBool,
}

impl Transport for std::sync::Arc<Fake> {
    fn send(&self, url: &str, verb: Verb, headers: &[String], body: Option<&[u8]>) -> Option<Answer> {
        // Every request goes to the base, but the one to The Movie Database, kept whole.
        let path = url.strip_prefix("http://jf:8096").unwrap_or(url);
        self.log.lock().unwrap().push((
            path.to_string(),
            verb,
            body.map(|b| String::from_utf8_lossy(b).into_owned()),
            headers.to_vec(),
        ));
        if self.down.load(Ordering::Relaxed) {
            return None;
        }
        let (_, status, body) = self.routes.iter().find(|(p, ..)| path.starts_with(p))?;
        Some(Answer { status: *status, body: body.as_bytes().to_vec() })
    }
    fn send_file(&self, url: &str, headers: &[String]) -> Option<Answer> {
        let a = self.send(url, Verb::Get, headers, None);
        self.log.lock().unwrap().last_mut().unwrap().2 = Some("(file)".into());
        a
    }
}

pub(crate) fn client(routes: Vec<(&'static str, u16, &'static str)>) -> (JfClient, std::sync::Arc<Fake>) {
    let fake = std::sync::Arc::new(Fake { routes, log: Mutex::new(Vec::new()), down: Default::default() });
    let id = ClientIdentity {
        client: "FinNative".into(),
        device: "LG C1".into(),
        device_id: "dev1".into(),
        version: "0.1.0".into(),
    };
    (JfClient::new("jf:8096/", id, Box::new(fake.clone())), fake)
}

const AUTH: &str = r#"{"User":{"Id":"5F0A-11","Name":"alice"},"AccessToken":"tok","ServerId":"SRV"}"#;

/// Only the tokenless calls go out without a credential: the server's public description and
/// starting Quick Connect. The password, and everything after sign-in, is one — so the real
/// transport puts each of those through the credential authority.
#[test]
fn only_the_tokenless_calls_carry_no_credential() {
    let (mut c, fake) = client(vec![
        ("/System/Info/Public", 200, r#"{"Id":"SRV","ServerName":"Home"}"#),
        ("/QuickConnect/Initiate", 200, r#"{"Code":"123456","Secret":"s"}"#),
        ("/Users/AuthenticateByName", 200, AUTH),
        ("/UserViews", 200, r#"{"Items":[]}"#),
    ]);
    c.probe().expect("a server");
    c.quick_connect_start().expect("a code");
    c.sign_in("alice", "pw").expect("signed in");
    let _ = c.libraries();
    let log = fake.log.lock().unwrap();
    let carried: Vec<(String, bool)> = log
        .iter()
        .map(|(path, _, body, headers)| {
            (path.clone(), carries_credential(&format!("http://jf:8096{path}"), headers, body.is_some()))
        })
        .collect();
    assert_eq!(carried[0], ("/System/Info/Public".into(), false));
    assert_eq!(carried[1], ("/QuickConnect/Initiate".into(), false));
    assert_eq!(carried[2], ("/Users/AuthenticateByName".into(), true), "the password");
    assert!(carried[3..].iter().all(|(_, c)| *c), "signed in: {carried:?}");
    assert!(carries_credential("http://jf:8096/Videos/m1/stream?static=true&ApiKey=tok", &[], false));
    assert!(!carries_credential(&format!("http://jf:8096{}", c.image_path("/library/metadata/m1/thumb", 300, 450)), &[], false));
}

#[test]
fn base_addresses_are_normalized() {
    assert_eq!(normalize_base("192.168.1.20:8096/"), "http://192.168.1.20:8096");
    assert_eq!(normalize_base("192.168.1.20"), "http://192.168.1.20:8096");
    assert_eq!(normalize_base(" https://media.example/jellyfin/ "), "https://media.example:443/jellyfin");
    assert_eq!(normalize_base("HTTP://nas.local"), "http://nas.local:80");
    assert_eq!(normalize_base("http://[fd00::5]:8096"), "http://[fd00::5]:8096");
    assert_eq!(normalize_base("[fd00::5]"), "http://[fd00::5]:8096");
    assert_eq!(base_path("https://media.example:443/jellyfin"), "/jellyfin");
    assert_eq!(base_path("http://nas.local:8096"), "");
}

#[test]
fn plex_shaped_image_paths_become_jellyfin_images() {
    assert_eq!(plex_image_path("/library/metadata/abc/clearLogo").as_deref(), Some("/Items/abc/Images/Logo?quality=90"));
    assert_eq!(plex_image_path("/library/metadata/abc/art/b1").as_deref(), Some("/Items/abc/Images/Backdrop?quality=90&tag=b1"));
    assert_eq!(plex_image_path("/Items/abc/Images/Primary?tag=x"), None);
    // A tag the server gave is in the request, so a replaced image is a new request.
    image_tags::note("tagged", paths::ImageKind::Logo, "l2");
    assert_eq!(plex_image_path("/library/metadata/tagged/clearLogo").as_deref(), Some("/Items/tagged/Images/Logo?quality=90&tag=l2"));
}

#[test]
fn probe_tells_jellyfin_from_anything_else() {
    let (c, _) = client(vec![("/System/Info/Public", 200, r#"{"ServerName":"Home","Version":"10.10.7","Id":"abc"}"#)]);
    assert_eq!(c.probe().unwrap().server_name, "Home");
    let (c, _) = client(vec![("/System/Info/Public", 200, "<html>router</html>")]);
    assert_eq!(c.probe().unwrap_err(), SignInError::NotJellyfin);
    let (c, _) = client(vec![]);
    assert_eq!(c.probe().unwrap_err(), SignInError::Unreachable);
}

#[test]
fn password_sign_in_adopts_the_token_and_sends_it_after() {
    let (mut c, fake) = client(vec![
        ("/Users/AuthenticateByName", 200, AUTH),
        ("/UserViews", 200, r#"{"Items":[]}"#),
    ]);
    let s = c.sign_in("alice", "pw").unwrap();
    assert_eq!((s.user_id.as_str(), s.token.as_str(), s.server_id.as_str()), ("5f0a11", "tok", "srv"));
    c.libraries().unwrap();
    let log = fake.log.lock().unwrap();
    let (path, verb, body, headers) = &log[0];
    assert_eq!((path.as_str(), *verb), ("/Users/AuthenticateByName", Verb::Post));
    assert_eq!(body.as_deref(), Some(r#"{"Pw":"pw","Username":"alice"}"#));
    assert!(!headers[0].contains("Token="), "no token before sign-in");
    assert!(headers.contains(&"Content-Type: application/json".to_string()));
    let (path, _, _, headers) = &log[1];
    assert_eq!(path, "/UserViews?userId=5f0a11");
    assert!(headers[0].ends_with(r#"Token="tok""#), "{}", headers[0]);
}

#[test]
fn wrong_password_is_rejected_not_unreachable() {
    let (mut c, _) = client(vec![("/Users/AuthenticateByName", 401, "")]);
    assert_eq!(c.sign_in("alice", "nope").unwrap_err(), SignInError::Rejected);
    assert!(c.session().is_none());
}

#[test]
fn quick_connect_waits_then_signs_in() {
    let (c, _) = client(vec![("/QuickConnect/Initiate", 401, "")]);
    assert_eq!(c.quick_connect_start().unwrap_err(), SignInError::QuickConnectDisabled);

    let (mut c, _) = client(vec![
        ("/QuickConnect/Initiate", 200, r#"{"Secret":"s3","Code":"482913","Authenticated":false}"#),
        ("/QuickConnect/Connect", 200, r#"{"Secret":"s3","Code":"482913","Authenticated":false}"#),
    ]);
    let qc = c.quick_connect_start().unwrap();
    assert_eq!(qc.code, "482913");
    assert_eq!(c.quick_connect_poll(&qc.secret).unwrap(), None);

    let (mut c, fake) = client(vec![
        ("/QuickConnect/Connect", 200, r#"{"Secret":"s3","Code":"482913","Authenticated":true}"#),
        ("/Users/AuthenticateWithQuickConnect", 200, AUTH),
    ]);
    let s = c.quick_connect_poll("s3").unwrap().unwrap();
    assert_eq!(s.token, "tok");
    assert_eq!(fake.log.lock().unwrap()[1].2.as_deref(), Some(r#"{"Secret":"s3"}"#));
}

fn signed_in(routes: Vec<(&'static str, u16, &'static str)>) -> (JfClient, std::sync::Arc<Fake>) {
    let (mut c, f) = client(routes);
    c.session = Some(Session { user_id: "u1".into(), user_name: "t".into(), token: "tok".into(), server_id: "s".into(), ..Default::default() });
    (c, f)
}

const VIEWS: &str = r#"{"Items":[
    {"Id":"lib-m","Name":"Movies","Type":"CollectionFolder","CollectionType":"movies"},
    {"Id":"lib-t","Name":"Shows","Type":"CollectionFolder","CollectionType":"tvshows"},
    {"Id":"lib-x","Name":"Music","Type":"CollectionFolder","CollectionType":"music"}]}"#;

#[test]
fn home_has_one_recent_shelf_per_video_library_and_leaves_the_deck_to_its_own_read() {
    let (c, fake) = signed_in(vec![
        ("/UserViews", 200, VIEWS),
        ("/UserItems/Resume", 200, r#"{"Items":[{"Id":"m1","Name":"Half Watched","Type":"Movie"}],"TotalRecordCount":1}"#),
        ("/Shows/NextUp", 200, r#"{"Items":[],"TotalRecordCount":0}"#),
        ("/Items/Latest?userId=u1&parentId=libm", 200, r#"[{"Id":"m2","Name":"New Film","Type":"Movie"}]"#),
        ("/Items/Latest?userId=u1&parentId=libt", 500, ""),
    ]);
    let home = c.home_hubs().unwrap();
    let shelves: Vec<_> = home.hub.iter().map(|h| (h.hub_identifier.as_str(), h.title.as_str(), h.metadata.len())).collect();
    assert_eq!(
        shelves,
        [("home.movies.recent", "Recently Added in Movies", 1)],
        "the failing TV shelf is left out; music has no shelf"
    );
    assert_eq!(home.hub[0].metadata[0].library_section_id, 1);
    let log = fake.log.lock().unwrap();
    assert!(!log.iter().any(|(p, ..)| p.contains("parentId=libx")));
    assert!(
        !log.iter().any(|(p, ..)| p.starts_with("/UserItems/Resume") || p.starts_with("/Shows/NextUp")),
        "Continue Watching comes from its own read, never from the hub list"
    );
}

/// The user's favourite episodes are a Home shelf of their own, before the libraries; their playlists one
/// after them.
#[test]
fn home_has_a_favorites_shelf_before_the_libraries() {
    let (c, fake) = signed_in(vec![
        ("/UserViews", 200, VIEWS),
        ("/Items?userId=u1&includeItemTypes=Playlist", 200, r#"{"Items":[{"Id":"p1","Name":"Road trip","Type":"Playlist","ChildCount":3}],"TotalRecordCount":1}"#),
        ("/UserItems/Resume", 200, r#"{"Items":[]}"#),
        ("/Shows/NextUp", 200, r#"{"Items":[{"Id":"e1","Name":"Ep","Type":"Episode"}]}"#),
        ("/Items?userId=u1&includeItemTypes=Episode", 200, r#"{"Items":[{"Id":"m9","Name":"Loved","Type":"Movie","UserData":{"IsFavorite":true}}],"TotalRecordCount":30}"#),
        ("/Items/Latest?userId=u1&parentId=libm", 200, r#"[{"Id":"m2","Name":"New Film","Type":"Movie"}]"#),
        ("/Items/Latest?userId=u1&parentId=libt", 500, ""),
    ]);
    let home = c.home_hubs().unwrap();
    let shelves: Vec<_> = home.hub.iter().map(|h| (h.hub_identifier.as_str(), h.title.as_str(), h.key.as_str())).collect();
    assert_eq!(
        shelves,
        [
            ("home.favorites", "Favorites", "/hubs/jf/favorites"),
            ("home.movies.recent", "Recently Added in Movies", "/hubs/jf/latest/1"),
            ("home.jf.playlists", "Playlists", "/hubs/jf/playlists"),
        ]
    );
    let playlist = &home.hub[2].metadata[0];
    assert_eq!((playlist.kind.as_str(), playlist.collection_sort), ("collection", Some(2)), "a playlist opens as a collection, in its own order");
    assert!(plx_plex::plex::is_playlist_row(playlist), "the row says it is a playlist, so Home's shelf keeps it");
    assert_eq!(home.hub[2].kind, "mixed", "the shelf is kept as any mixed hub is");
    assert!(home.hub[0].more, "30 favourites: the shelf offers the rest");
    let log = fake.log.lock().unwrap();
    let playlists = log.iter().map(|(p, ..)| p.as_str()).find(|p| p.contains("includeItemTypes=Playlist")).expect("playlists asked for");
    assert!(playlists.contains("mediaTypes=Video"), "music playlists are left out: {playlists}");
    let asked = log.iter().map(|(p, ..)| p.as_str()).find(|p| p.contains("filters=") && !p.contains("BoxSet")).expect("favourites asked for");
    assert!(asked.contains("filters=IsFavorite"), "{asked}");
    assert!(asked.contains("includeItemTypes=Episode"), "Home's row holds the favourite episodes only: {asked}");
    assert!(!asked.contains("Movie"), "{asked}");
    assert!(asked.contains("recursive=true"), "{asked}");
}

const NO_ITEMS: &str = r#"{"Items":[],"TotalRecordCount":0}"#;

/// Each favourite collection is a Home shelf of its own after the favourite episodes and before the
/// libraries, in the server's order, its heading a link to its page. An empty one has no shelf, and one that
/// does not answer takes only its own away.
#[test]
fn home_has_a_shelf_for_each_favorite_collection() {
    use plx_plex::plex::{collections::promoted_collection_link, library_order::hub_library, ServerId};
    const SETS: &str = r#"{"Items":[{"Id":"b1","Name":"Alpha","Type":"BoxSet"},{"Id":"b2","Name":"Bravo","Type":"BoxSet"},
        {"Id":"b3","Name":"Charlie","Type":"BoxSet"},{"Id":"b4","Name":"Delta","Type":"BoxSet"},
        {"Id":"b5","Name":"Echo","Type":"BoxSet"}],"TotalRecordCount":5}"#;
    let (c, fake) = signed_in(vec![
        ("/UserViews", 200, VIEWS),
        ("/Items?userId=u1&includeItemTypes=BoxSet", 200, SETS),
        ("/Items?userId=u1&parentId=b1", 200, r#"{"Items":[{"Id":"m1","Name":"One","Type":"Movie"}],"TotalRecordCount":60}"#),
        ("/Items?userId=u1&parentId=b2", 500, ""),
        ("/Items?userId=u1&parentId=b3", 200, NO_ITEMS),
        ("/Items?userId=u1&parentId=b4", 200, r#"{"Items":[{"Id":"b9","Name":"Inner","Type":"BoxSet"},{"Id":"m4","Name":"Four","Type":"Movie"}],"TotalRecordCount":2}"#),
        ("/Items?userId=u1&parentId=b5", 200, r#"{"Items":[{"Id":"s5","Name":"Five","Type":"Series"}],"TotalRecordCount":1}"#),
        ("/Items?userId=u1&includeItemTypes=Playlist", 200, NO_ITEMS),
        ("/Items?userId=u1", 200, r#"{"Items":[{"Id":"e1","Name":"Loved","Type":"Episode"}],"TotalRecordCount":1}"#),
        ("/Items/Latest", 200, r#"[{"Id":"m2","Name":"New Film","Type":"Movie"}]"#),
    ]);
    let home = c.home_hubs().unwrap().hub;
    let shelves: Vec<_> = home.iter().map(|h| (h.hub_identifier.as_str(), h.title.as_str(), h.key.as_str())).collect();
    assert_eq!(
        shelves,
        [
            ("home.favorites", "Favorites", "/hubs/jf/favorites"),
            ("custom.collection.jf.b1.b1", "Alpha", "/hubs/jf/collections/b1"),
            ("custom.collection.jf.b4.b4", "Delta", "/hubs/jf/collections/b4"),
            ("custom.collection.jf.b5.b5", "Echo", "/hubs/jf/collections/b5"),
            ("home.movies.recent", "Recently Added in Movies", "/hubs/jf/latest/1"),
            ("home.television.recent", "Recently Added in Shows", "/hubs/jf/latest/2"),
        ]
    );
    assert!(home[1].more && home[1].total_size == 60, "the shelf offers the rest");
    assert_eq!(home[2].kind, "mixed", "a collection listed first does not cost the shelf its films");
    for shelf in &home[1..4] {
        let link = promoted_collection_link(ServerId::UNSET, &shelf.hub_identifier, &shelf.key, &shelf.title, 0).expect("a linked heading");
        assert_eq!(shelf.key, format!("/hubs/jf/collections/{}", link.rk));
        assert_eq!(hub_library(&shelf.hub_identifier, &shelf.key), None, "the shelf is no library's");
    }
    let log = fake.log.lock().unwrap();
    let asked = log.iter().map(|(p, ..)| p.as_str()).find(|p| p.contains("includeItemTypes=BoxSet")).unwrap();
    assert!(asked.contains("filters=IsFavorite") && !asked.contains("limit="), "every favourite, no cap: {asked}");
    assert!(asked.contains("fields=PrimaryImageAspectRatio&"), "Home waits for this list, so it asks for names alone: {asked}");
}

/// Any number of collections may be favourites: their shelves are asked for four at a time.
#[test]
fn favorite_collections_do_not_crowd_the_server() {
    let sets: Vec<_> = (0..10).map(|i| format!(r#"{{"Id":"b{i}","Name":"Set {i}","Type":"BoxSet"}}"#)).collect();
    let sets: &'static str = format!(r#"{{"Items":[{}],"TotalRecordCount":10}}"#, sets.join(",")).leak();
    let (mut c, fake) = signed_in(vec![
        ("/Items?userId=u1&includeItemTypes=BoxSet", 200, sets),
        ("/Items?userId=u1&parentId=b", 200, r#"{"Items":[{"Id":"m1","Name":"One","Type":"Movie"}],"TotalRecordCount":1}"#),
    ]);
    let slow = slowed(&mut c, fake);
    let titles: Vec<_> = c.favorite_collection_shelves().0.into_iter().map(|h| h.title).collect();
    assert_eq!(titles, (0..10).map(|i| format!("Set {i}")).collect::<Vec<_>>());
    assert_eq!(slow.most.load(std::sync::atomic::Ordering::SeqCst), 4);
}

/// One slow answer costs its own place, not the wait of everything after it: with two at once, the first
/// item answers only when the last has been asked for.
#[test]
fn a_slow_answer_does_not_hold_the_others_back() {
    let (last_asked, wait) = std::sync::mpsc::channel();
    let wait = std::sync::Mutex::new(wait);
    let answers = each_beside("test", 2, &[0, 1, 2, 3], |&n| match n {
        0 => wait.lock().unwrap().recv_timeout(std::time::Duration::from_secs(5)).is_ok(),
        3 => last_asked.send(()).is_ok(),
        _ => true,
    });
    assert_eq!(answers, [true; 4]);
}

/// The Favorites page lists the films, shows and collections marked as favourites across every library,
/// and a library's own row its films, shows and episodes.
#[test]
fn favorite_titles_are_films_shows_and_collections_from_every_library() {
    let (c, fake) = signed_in(vec![
        ("/UserViews", 200, VIEWS),
        ("/Items?userId=u1", 200, r#"{"Items":[{"Id":"m9","Name":"Loved","Type":"Movie","UserData":{"IsFavorite":true}}],"TotalRecordCount":1}"#),
    ]);
    let page = c.favorite_titles(0, 24).unwrap();
    assert_eq!((page.metadata.len(), page.metadata[0].kind.as_str()), (1, "movie"));
    assert!(c.favorites_in(1, 0, 24).is_some());
    let log = fake.log.lock().unwrap();
    let asked: Vec<_> = log.iter().map(|(p, ..)| p.as_str()).filter(|p| p.contains("filters=IsFavorite")).collect();
    assert!(asked[0].contains("includeItemTypes=Movie%2CSeries%2CBoxSet&") && !asked[0].contains("parentId"), "{}", asked[0]);
    assert!(asked[0].contains("sortBy=DateCreated") && asked[0].contains("sortOrder=Descending"), "newest first: {}", asked[0]);
    assert!(asked[1].contains("parentId") && asked[1].contains("includeItemTypes=Movie%2CSeries%2CEpisode&"), "{}", asked[1]);
}

/// Home follows the user's Jellyfin settings: `OrderedViews` orders the Latest shelves,
/// `LatestItemsExcludes` drops a library's, and `HidePlayedInLatest` asks for unplayed items only.
#[test]
fn home_follows_the_users_view_order_exclusions_and_hide_played() {
    let (c, fake) = signed_in(vec![
        ("/Users/u1", 200, r#"{"Id":"u1","Configuration":{"HidePlayedInLatest":true,"LatestItemsExcludes":["LIB-Y"],"OrderedViews":["lib-t","lib-m"],"MyMediaExcludes":[]}}"#),
        (
            "/UserViews",
            200,
            r#"{"Items":[
    {"Id":"lib-m","Name":"Movies","Type":"CollectionFolder","CollectionType":"movies"},
    {"Id":"lib-y","Name":"Kids","Type":"CollectionFolder","CollectionType":"movies"},
    {"Id":"lib-t","Name":"Shows","Type":"CollectionFolder","CollectionType":"tvshows"}]}"#,
        ),
        ("/UserItems/Resume", 200, r#"{"Items":[]}"#),
        ("/Shows/NextUp", 200, r#"{"Items":[]}"#),
        ("/Items/Latest?userId=u1&parentId=libm", 200, r#"[{"Id":"m2","Name":"New Film","Type":"Movie"}]"#),
        ("/Items/Latest?userId=u1&parentId=libt", 200, r#"[{"Id":"s2","Name":"New Show","Type":"Series"}]"#),
        ("/Items/Latest?userId=u1&parentId=liby", 200, r#"[{"Id":"x1","Name":"Cartoon","Type":"Movie"}]"#),
    ]);
    let ids: Vec<_> = c.home_hubs().unwrap().hub.iter().map(|h| h.hub_identifier.clone()).collect();
    assert_eq!(ids, ["home.television.recent", "home.movies.recent"], "the user's view order");
    let log = fake.log.lock().unwrap();
    let latest: Vec<_> = log.iter().map(|(p, ..)| p.as_str()).filter(|p| p.starts_with("/Items/Latest")).collect();
    assert_eq!(latest.len(), 2, "the excluded library is not asked for: {latest:?}");
    assert!(latest.iter().all(|p| p.contains("isPlayed=false")), "{latest:?}");
}

/// With `HidePlayedInLatest` off, Latest asks for played items too.
#[test]
fn latest_keeps_played_items_when_the_user_does_not_hide_them() {
    let (c, fake) = signed_in(vec![
        ("/Users/u1", 200, r#"{"Configuration":{"HidePlayedInLatest":false}}"#),
        ("/UserViews", 200, VIEWS),
        ("/Items/Latest", 200, r#"[]"#),
    ]);
    c.libraries();
    c.latest(1, 10);
    let log = fake.log.lock().unwrap();
    assert!(log.iter().any(|(p, ..)| p.starts_with("/Items/Latest") && !p.contains("isPlayed")), "{log:?}");
}

/// A transport that takes `delay` per request, counting how many are in flight at once.
struct Slow {
    inner: std::sync::Arc<Fake>,
    delay: std::time::Duration,
    now: std::sync::atomic::AtomicUsize,
    most: std::sync::atomic::AtomicUsize,
}

impl Transport for std::sync::Arc<Slow> {
    fn send(&self, url: &str, verb: Verb, headers: &[String], body: Option<&[u8]>) -> Option<Answer> {
        use std::sync::atomic::Ordering::SeqCst;
        let n = self.now.fetch_add(1, SeqCst) + 1;
        self.most.fetch_max(n, SeqCst);
        std::thread::sleep(self.delay);
        self.now.fetch_sub(1, SeqCst);
        self.inner.send(url, verb, headers, body)
    }
}

/// `c` over a [`Slow`] transport to `fake`.
fn slowed(c: &mut JfClient, fake: std::sync::Arc<Fake>) -> std::sync::Arc<Slow> {
    let slow = std::sync::Arc::new(Slow {
        inner: fake,
        delay: std::time::Duration::from_millis(50),
        now: Default::default(),
        most: Default::default(),
    });
    c.transport = Box::new(slow.clone());
    slow
}

/// Home's shelves and a page's parts go out together, not one after another.
#[test]
fn home_and_pages_ask_for_their_parts_at_once() {
    let (mut c, fake) = signed_in(vec![
        ("/UserViews", 200, VIEWS),
        ("/UserItems/Resume", 200, r#"{"Items":[]}"#),
        ("/Shows/NextUp", 200, r#"{"Items":[]}"#),
        ("/Items/Latest", 200, r#"[{"Id":"m2","Name":"New","Type":"Movie"}]"#),
        ("/Items/m1", 200, r#"{"Id":"m1","Name":"Film","Type":"Movie"}"#),
        ("/MediaSegments/m1", 200, r#"{"Items":[]}"#),
    ]);
    let slow = slowed(&mut c, fake);
    use std::sync::atomic::Ordering::SeqCst;
    assert_eq!(c.home_hubs().unwrap().hub.len(), 2, "two recently-added shelves");
    // The library list, Continue Watching and Next Up were in flight together (one after
    // another would never have more than one).
    assert!(slow.most.load(SeqCst) >= 3, "{}", slow.most.load(SeqCst));
    slow.most.store(0, SeqCst);
    assert_eq!(c.metadata("m1").unwrap().title, "Film");
    assert_eq!(slow.most.load(SeqCst), 2, "the item and its segments together");
}

/// Shelf titles are the app's, in the viewer's language, not English from this layer.
#[test]
fn home_shelf_titles_follow_the_ui_language() {
    let _pt = plx_os::i18n::language_on_this_thread_for_test(plx_os::i18n::Preference::Pt);
    let (c, _) = signed_in(vec![
        ("/UserViews", 200, VIEWS),
        ("/Items?userId=u1&includeItemTypes=Playlist", 200, r#"{"Items":[{"Id":"p1","Name":"Road trip","Type":"Playlist","ChildCount":3}],"TotalRecordCount":1}"#),
        ("/Items?userId=u1&includeItemTypes=Episode", 200, r#"{"Items":[{"Id":"m9","Name":"Loved","Type":"Movie","UserData":{"IsFavorite":true}}]}"#),
        ("/Items/Latest?userId=u1&parentId=libm", 200, r#"[{"Id":"m2","Name":"New Film","Type":"Movie"}]"#),
        ("/Items/Latest?userId=u1&parentId=libt", 500, ""),
    ]);
    let titles: Vec<_> = c.home_hubs().unwrap().hub.into_iter().map(|h| h.title).collect();
    assert_eq!(titles, ["Favoritos", "Adicionados recentemente em Movies", "Listas de reprodução"]);
}

#[test]
fn a_librarys_collections_are_listed_from_the_whole_server() {
    let (c, fake) = signed_in(vec![
        ("/UserViews", 200, VIEWS),
        ("/Items?", 200, r#"{"Items":[{"Id":"b1","Name":"Toy Story Collection","Type":"BoxSet","ChildCount":4}],"TotalRecordCount":1}"#),
    ]);
    c.libraries().unwrap();
    let page = c
        .library_items(
            2,
            &LibraryPage {
                item_types: "BoxSet",
                sort_by: SortBy::Title,
                descending: false,
                unwatched_only: false,
                genre_id: None,
                start: 0,
                size: 40,
            },
        )
        .unwrap();
    let row = &page.metadata[0];
    assert_eq!((row.kind.as_str(), row.child_count, row.library_section_id), ("collection", 4, 2));
    let log = fake.log.lock().unwrap();
    assert!(log[1].0.contains("includeItemTypes=BoxSet"), "{}", log[1].0);
    assert!(!log[1].0.contains("parentId="), "a collection is not under its members' library: {}", log[1].0);
}

#[test]
fn a_collections_count_probe_asks_for_the_total_and_no_rows() {
    let (c, fake) = signed_in(vec![
        ("/UserViews", 200, VIEWS),
        ("/Items?", 200, r#"{"Items":[],"TotalRecordCount":7}"#),
    ]);
    c.libraries().unwrap();
    let page = c
        .library_items(
            2,
            &LibraryPage {
                item_types: "BoxSet",
                sort_by: SortBy::Title,
                descending: false,
                unwatched_only: false,
                genre_id: None,
                start: 0,
                size: 0,
            },
        )
        .unwrap();
    assert_eq!(page.total_size, 7);
    let log = fake.log.lock().unwrap();
    assert!(log[1].0.ends_with("&limit=0"), "{}", log[1].0);
}

#[test]
fn a_library_page_maps_its_section_key_back_to_the_view() {
    let (c, fake) = signed_in(vec![
        ("/UserViews", 200, VIEWS),
        ("/Items?", 200, r#"{"Items":[{"Id":"s1","Name":"A Show","Type":"Series"}],"TotalRecordCount":80,"StartIndex":40}"#),
    ]);
    c.libraries().unwrap();
    let page = c
        .library_items(
            2,
            &LibraryPage {
                item_types: "Series",
                sort_by: SortBy::Title,
                descending: false,
                unwatched_only: true,
                genre_id: None,
                start: 40,
                size: 40,
            },
        )
        .unwrap();
    assert_eq!((page.total_size, page.offset, page.metadata[0].library_section_id), (80, 40, 2));
    let log = fake.log.lock().unwrap();
    assert!(log[1].0.contains("parentId=libt&includeItemTypes=Series"), "{}", log[1].0);
    assert!(log[1].0.contains("filters=IsUnplayed"), "{}", log[1].0);
    drop(log); // an unknown key lists the libraries again, through the same fake
    assert!(c.library_items(9, &LibraryPage {
        item_types: "Movie", sort_by: SortBy::Title, descending: false, unwatched_only: false,
        genre_id: None, start: 0, size: 10 }).is_none(), "a key never issued has no view");
}

#[test]
fn a_librarys_genres_are_listed_for_the_type_its_grid_shows() {
    let (c, fake) = signed_in(vec![
        ("/UserViews", 200, VIEWS),
        ("/Genres?", 200, r#"{"Items":[{"Id":"g1","Name":"Animation","Type":"Genre"},{"Id":"g2","Name":"Comedy","Type":"Genre"}],"TotalRecordCount":2}"#),
    ]);
    c.libraries().unwrap();
    let genres = c.library_genres(2, "Series").unwrap();
    let rows: Vec<_> = genres.directory.iter().map(|d| (d.key.as_str(), d.title.as_str())).collect();
    assert_eq!(rows, [("g1", "Animation"), ("g2", "Comedy")]);
    let log = fake.log.lock().unwrap();
    assert!(log[1].0.contains("/Genres?userId=u1&parentId=libt&includeItemTypes=Series"), "{}", log[1].0);
    drop(log); // an unknown key lists the libraries again, through the same fake
    assert!(c.library_genres(9, "Movie").is_none(), "a key never issued has no view");
}

#[test]
fn a_chosen_genre_narrows_the_library_page() {
    let (c, fake) = signed_in(vec![
        ("/UserViews", 200, VIEWS),
        ("/Items?", 200, r#"{"Items":[{"Id":"m1","Name":"A Film","Type":"Movie"}],"TotalRecordCount":1}"#),
    ]);
    c.libraries().unwrap();
    c.library_items(1, &LibraryPage {
        item_types: "Movie", sort_by: SortBy::Title, descending: false, unwatched_only: false,
        genre_id: Some("g 1"), start: 0, size: 40 }).unwrap();
    let log = fake.log.lock().unwrap();
    assert!(log[1].0.contains("&genreIds=g%201"), "{}", log[1].0);
}

#[test]
fn a_librarys_letters_are_counted_over_every_page_of_names() {
    let page = |names: &[&str]| {
        let items: Vec<_> = names.iter().map(|n| serde_json::json!({ "Name": n })).collect();
        serde_json::json!({ "Items": items, "TotalRecordCount": LETTERS_PAGE + 2 }).to_string()
    };
    let first = page(&vec!["Alpha"; LETTERS_PAGE as usize]);
    let second_path = format!("/Items?userId=u1&parentId=libm&includeItemTypes=Movie&recursive=true&sortBy=Name\
        &sortOrder=Ascending&filters=IsUnplayed&genreIds=g1&enableUserData=false&enableImages=false&startIndex={LETTERS_PAGE}&");
    let (c, fake) = signed_in(vec![
        ("/UserViews", 200, VIEWS),
        (second_path.leak(), 200, page(&["Amber", "Beta"]).leak()),
        ("/Items?", 200, first.leak()),
    ]);
    c.libraries().unwrap();
    let letters = c.library_letters(1, &LibraryPage {
        item_types: "Movie", sort_by: SortBy::Title, descending: false, unwatched_only: true,
        genre_id: Some("g1"), start: 0, size: 0 }).unwrap();
    let rows: Vec<_> = letters.directory.iter().map(|d| (d.key.as_str(), d.title.as_str(), d.size)).collect();
    assert_eq!(rows, [("A", "A", LETTERS_PAGE + 1), ("B", "B", 1)]);
    assert_eq!(fake.log.lock().unwrap().len(), 3, "the libraries, then two pages");
}

#[test]
fn detail_carries_skip_markers_when_the_server_has_them() {
    let (c, _) = signed_in(vec![
        ("/Items/e1?", 200, r#"{"Id":"e1","Name":"Pilot","Type":"Episode","RunTimeTicks":27000000000}"#),
        ("/MediaSegments/e1", 200, r#"{"Items":[{"Type":"Intro","StartTicks":0,"EndTicks":600000000}]}"#),
    ]);
    let m = c.metadata("e1").unwrap();
    assert_eq!((m.marker.len(), m.marker[0].kind.as_str()), (1, "intro"));

    let (c, _) = signed_in(vec![
        ("/Items/e1?", 200, r#"{"Id":"e1","Name":"Pilot","Type":"Episode"}"#),
        ("/MediaSegments/e1", 404, ""),
    ]);
    assert!(c.metadata("e1").unwrap().marker.is_empty(), "an older server just has no markers");
}

/// A show's page plays the episode the viewer is in the middle of, or else the next one: the
/// detail carries it as Plex's `OnDeck`, which Play and the opening season tab read.
#[test]
fn a_show_carries_the_episode_to_continue_as_on_deck() {
    let (c, fake) = signed_in(vec![
        ("/Items/sh1?", 200, r#"{"Id":"sh1","Name":"Show","Type":"Series"}"#),
        ("/UserItems/Resume", 200, r#"{"Items":[{"Id":"e7","Name":"Half Way","Type":"Episode","SeriesId":"sh1","ParentIndexNumber":2,"IndexNumber":3,"UserData":{"PlaybackPositionTicks":6000000000}}]}"#),
    ]);
    let m = c.metadata("sh1").unwrap();
    let deck = m.on_deck.as_ref().and_then(|d| d.metadata.as_deref()).expect("an on-deck episode");
    assert_eq!((deck.rating_key.as_str(), deck.parent_index, deck.index, deck.view_offset), ("e7", Some(2), 3, 600_000));
    assert!(fake.log.lock().unwrap().iter().any(|(p, ..)| p.starts_with("/UserItems/Resume") && p.contains("parentId=sh1")));

    // Nothing half-watched: the next episode after the last one watched.
    let (c, fake) = signed_in(vec![
        ("/Items/sh1?", 200, r#"{"Id":"sh1","Name":"Show","Type":"Series"}"#),
        ("/UserItems/Resume", 200, r#"{"Items":[]}"#),
        ("/Shows/NextUp", 200, r#"{"Items":[{"Id":"e8","Name":"Next","Type":"Episode","SeriesId":"sh1","ParentIndexNumber":2,"IndexNumber":4}]}"#),
    ]);
    let m = c.metadata("sh1").unwrap();
    assert_eq!(m.on_deck.as_ref().and_then(|d| d.metadata.as_deref()).map(|e| e.rating_key.as_str()), Some("e8"));
    assert!(fake.log.lock().unwrap().iter().any(|(p, ..)| p.starts_with("/Shows/NextUp") && p.contains("seriesId=sh1")));

    // A movie asks for neither.
    let (c, fake) = signed_in(vec![("/Items/m1?", 200, r#"{"Id":"m1","Name":"Film","Type":"Movie"}"#), ("/MediaSegments/", 404, "")]);
    assert!(c.metadata("m1").unwrap().on_deck.is_none());
    assert!(!fake.log.lock().unwrap().iter().any(|(p, ..)| p.starts_with("/UserItems/Resume") || p.starts_with("/Shows/NextUp")));
}

/// An episode plays in a queue of the rest of its show, the way Plex's continuous play queue
/// does, so the player can offer the next episode and go on to it.
#[test]
fn an_item_scrubs_with_the_narrowest_readable_thumbnails_of_its_played_version() {
    let (c, fake) = signed_in(vec![
        ("/Items/m1?", 200, r#"{"Id":"m1","Name":"Film","Type":"Movie",
            "MediaSources":[{"Id":"src1"},{"Id":"src2"}],
            "Trickplay":{
                "src2":{"320":{"Width":320,"Height":180,"TileWidth":10,"TileHeight":10,"ThumbnailCount":700,"Interval":10000}},
                "src1":{
                    "160":{"Width":160,"Height":90,"TileWidth":10,"TileHeight":10,"ThumbnailCount":600,"Interval":10000},
                    "320":{"Width":320,"Height":134,"TileWidth":10,"TileHeight":10,"ThumbnailCount":600,"Interval":10000},
                    "640":{"Width":640,"Height":268,"TileWidth":5,"TileHeight":5,"ThumbnailCount":600,"Interval":10000}}}}"#),
        ("/Videos/m1/Trickplay/320/3.jpg", 200, "JPEG"),
    ]);
    let t = c.trickplay("m1", 0).unwrap();
    assert_eq!(
        t,
        Trickplay { width: 320, height: 134, tile_cols: 10, tile_rows: 10, count: 600, interval_ms: 10_000 },
        "the first version's, at the narrowest width of at least 240"
    );
    assert!(fake.log.lock().unwrap()[0].0.contains("fields=Trickplay"));
    // 35 minutes in is picture 210: sheet 2, column 0, row 1; the last picture holds past the end.
    assert_eq!(t.index_at(35 * 60_000).map(|i| t.place(i)), Some((2, 0, 1)));
    assert_eq!(t.index_at(i64::MAX / 2), Some(599));
    assert_eq!(c.trickplay_sheet("m1", 0, &t, 3).as_deref(), Some(&b"JPEG"[..]));
    let log = fake.log.lock().unwrap();
    let sheet_req = &log.iter().find(|(p, ..)| p.starts_with("/Videos/")).unwrap().0;
    assert!(sheet_req.starts_with("/Videos/m1/Trickplay/320/3.jpg?ApiKey=tok"), "authorised: {sheet_req}");
    drop(log);

    // No thumbnails, or a layout with a zero in it, is nothing to scrub with.
    let (c, _) = signed_in(vec![("/Items/m2?", 200, r#"{"Id":"m2","Name":"Film","Type":"Movie","MediaSources":[{"Id":"m2"}]}"#)]);
    assert_eq!(c.trickplay("m2", 0), None);
    let (c, _) = signed_in(vec![("/Items/m3?", 200, r#"{"Id":"m3","Name":"Film","Type":"Movie","MediaSources":[{"Id":"m3"}],
        "Trickplay":{"m3":{"320":{"Width":320,"Height":180,"TileWidth":10,"TileHeight":10,"ThumbnailCount":0,"Interval":10000}}}}"#)]);
    assert_eq!(c.trickplay("m3", 0), None);
}

/// The person page's biography comes from the person item; a person the server has never
/// heard of is an empty profile (settled), and a failed request is `None` (retried).
#[test]
fn a_persons_biography_comes_from_the_person_item() {
    let (c, _) = signed_in(vec![
        ("/Items/p1?", 200, r#"{"Id":"p1","Name":"Ana Moreira","Type":"Person","Overview":"Actriz portuguesa.",
            "PremiereDate":"1980-02-03T00:00:00.0000000Z","EndDate":null,"ProductionLocations":["Lisboa, Portugal"]}"#),
        ("/Items/p2?", 404, ""),
        ("/Items/p3?", 500, ""),
    ]);
    let p = c.person_profile("p1").unwrap();
    assert_eq!(
        (p.title.as_str(), p.summary.as_str(), p.born_at.as_str(), p.died_at.as_str(), p.birth_place.as_str()),
        ("Ana Moreira", "Actriz portuguesa.", "1980-02-03", "", "Lisboa, Portugal")
    );
    assert!(c.person_profile("p2").is_some_and(|p| p.title.is_empty() && p.summary.is_empty()));
    assert!(c.person_profile("p3").is_none());
}

/// The Filmography page's career comes from The Movie Database, asked for by the TMDB id the
/// server keeps on the person; a title the library holds carries that item's own identity and
/// poster. No key, or no TMDB id, is an empty filmography (settled); a failure is `None`.
#[test]
fn a_persons_career_comes_from_tmdb_and_names_the_titles_the_library_holds() {
    const TMDB: &str = "https://api.themoviedb.org/3/person/31/combined_credits?api_key=KEY&language=en";
    let routes = || vec![
        ("/Items/p1?", 200, r#"{"Id":"p1","Name":"Ana Moreira","Type":"Person","ProviderIds":{"Tmdb":"31"}}"#),
        ("/Items/p2?", 200, r#"{"Id":"p2","Name":"Unknown","Type":"Person"}"#),
        ("/Items/p3?", 500, ""),
        (TMDB, 200, r#"{"cast":[
            {"id":10,"media_type":"movie","title":"Held Film","release_date":"2019-05-01","character":"Ana"},
            {"id":11,"media_type":"tv","name":"Elsewhere","first_air_date":"2021-01-01","character":"Rita"}],"crew":[]}"#),
        ("/Items?userId=u1", 200, r#"{"Items":[{"Id":"m1","Name":"Held Film","Type":"Movie",
            "ProviderIds":{"Tmdb":"10","Imdb":"tt7"},"ImageTags":{"Primary":"tag1"}}]}"#),
    ];
    let (c, fake) = signed_in(routes());
    let groups = c.person_credits_with("p1", Some("KEY")).unwrap();
    let rows: Vec<_> = groups[0].credits.iter().map(|c| c.item.as_ref().unwrap()).map(|i| (i.title.as_str(), i.rating_key.as_str(), i.thumb.is_empty())).collect();
    assert_eq!((groups.len(), groups[0].kind.as_str()), (1, "acting"));
    assert_eq!(rows, [("Held Film", "imdb://tt7", false), ("Elsewhere", "tmdb-tv-11", true)]);
    let log = fake.log.lock().unwrap();
    let (_, _, _, headers) = log.iter().find(|(p, ..)| p == TMDB).expect("TMDB was asked");
    assert!(!headers.iter().any(|h| h.contains("tok")), "the server's token never goes to TMDB");
    let held = &log.iter().find(|(p, ..)| p.starts_with("/Items?")).unwrap().0;
    assert!(held.contains("personIds=p1") && held.contains("ProviderIds"), "{held}");
    drop(log);

    assert_eq!(c.person_credits_with("p2", Some("KEY")).map(|g| g.len()), Some(0), "no TMDB id on the person");
    assert!(c.person_credits_with("p3", Some("KEY")).is_none(), "the server failed: asked again");
    let (c, fake) = signed_in(routes());
    assert_eq!(c.person_credits_with("p1", None).map(|g| g.len()), Some(0), "a build with no key");
    assert_eq!(c.person_credits_with("p1", Some("")).map(|g| g.len()), Some(0));
    assert!(fake.log.lock().unwrap().iter().all(|(p, ..)| !p.contains("themoviedb")), "and it asks nothing");
}

/// Each media source is one version, in the server's order, identified by an id taken from the
/// source itself (what upstream's *Play Version* panel asks for). The scrubbing thumbnails of a
/// version other than the first are that version's, and their sheets are asked for by its id.
#[test]
fn every_media_source_is_a_version_and_scrubs_with_its_own_thumbnails() {
    let item = r#"{"Id":"v9","Name":"Film","Type":"Movie",
        "MediaSources":[{"Id":"src1","Name":"1080p","Container":"mkv"},{"Id":"src2","Name":"2160p HDR","Container":"mkv"}],
        "Trickplay":{
            "src1":{"320":{"Width":320,"Height":134,"TileWidth":10,"TileHeight":10,"ThumbnailCount":600,"Interval":10000}},
            "src2":{"320":{"Width":320,"Height":180,"TileWidth":10,"TileHeight":10,"ThumbnailCount":700,"Interval":10000}}}}"#;
    let (c, fake) = signed_in(vec![
        ("/Items/v9?", 200, item),
        ("/Videos/v9/Trickplay/320/0.jpg?mediaSourceId=src2", 200, "JPEG"),
    ]);
    let m = c.metadata("v9").unwrap();
    assert_eq!(m.media.iter().map(|v| v.title.as_str()).collect::<Vec<_>>(), ["1080p", "2160p HDR"]);
    assert_eq!(m.media.iter().map(|v| v.id.0).collect::<Vec<_>>(), [translate::part_id("src1"), translate::part_id("src2")]);
    assert!(m.media.iter().all(|v| v.id.0 != 0), "a version with no id is never offered");
    assert_eq!(m.media_version(Some(m.media[1].id)).map(|(i, _)| i), Some(1));
    assert_eq!(c.trickplay("v9", 0).unwrap().count, 600, "the first version's thumbnails when no part is named");
    assert_eq!(c.trickplay("v9", m.media[0].id.0).unwrap().count, 600, "the first version's");
    let t = c.trickplay("v9", m.media[1].id.0).unwrap();
    assert_eq!(t.count, 700, "the playing version's thumbnails, named by its part");
    assert_eq!(c.trickplay_sheet("v9", m.media[1].id.0, &t, 0).as_deref(), Some(&b"JPEG"[..]));
    assert!(fake.log.lock().unwrap().iter().any(|(p, ..)| p.starts_with("/Videos/v9/Trickplay/320/0.jpg?mediaSourceId=src2&ApiKey=tok")));
}

/// The People tab is fed from the server's `/Persons` search: each hit is a directory tag keyed
/// by the person's id (what the person page opens), with the headshot when the server has one.
#[test]
fn people_are_searched_on_the_persons_endpoint() {
    let (c, fake) = signed_in(vec![(
        "/Persons?",
        200,
        r#"{"Items":[{"Id":"F137A2DD-21BB-C1BB-5C0F-0000000000AA","Name":"Ana Moreira","Type":"Person","ImageTags":{"Primary":"t9"}},
            {"Id":"p2","Name":"Ana Rita","Type":"Person"}],"TotalRecordCount":7,"StartIndex":2}"#,
    )]);
    let mc = c.search_people("ana", 2, 2).unwrap();
    let tags: Vec<_> = mc.search_result.iter().filter_map(|r| r.directory.as_ref()).map(|t| (t.tag.as_str(), t.tag_key.as_str())).collect();
    assert_eq!(tags, [("Ana Moreira", "f137a2dd21bbc1bb5c0f0000000000aa"), ("Ana Rita", "p2")]);
    assert!(mc.search_result.iter().all(|r| r.metadata.is_none()));
    let first = mc.search_result[0].directory.as_ref().unwrap();
    assert!(first.thumb.contains("/Images/Primary") && first.thumb.contains("tag=t9"), "{}", first.thumb);
    assert!(mc.search_result[1].directory.as_ref().unwrap().thumb.is_empty());
    assert_eq!((mc.total_size, mc.offset), (7, 2));
    let path = &fake.log.lock().unwrap()[0].0;
    for part in ["searchTerm=ana", "startIndex=2", "limit=2", "userId=u1"] {
        assert!(path.contains(part), "{part} in {path}");
    }
}

/// The People shelf of a search is the `actor` hub, whose rows are directory tags.
#[test]
fn the_people_shelf_is_an_actor_hub_of_directory_tags() {
    let (c, _) = signed_in(vec![(
        "/Persons?",
        200,
        r#"{"Items":[{"Id":"p1","Name":"Ana Moreira","Type":"Person"}],"TotalRecordCount":1}"#,
    )]);
    let hub = c.people_hub("ana", 10).unwrap();
    assert_eq!((hub.hub_identifier.as_str(), hub.kind.as_str()), ("actor", "actor"));
    assert_eq!(hub.directory.iter().map(|t| t.tag_key.as_str()).collect::<Vec<_>>(), ["p1"]);
    assert!(hub.metadata.is_empty());
}

#[test]
fn a_persons_films_and_shows_come_from_every_library() {
    let (c, fake) = signed_in(vec![(
        "/Items?userId=u1",
        200,
        r#"{"Items":[{"Id":"m1","Name":"Film","Type":"Movie"},{"Id":"s1","Name":"Show","Type":"Series"}],"TotalRecordCount":2}"#,
    )]);
    let mc = c.person_media("p1").unwrap();
    let rows: Vec<_> = mc.metadata.iter().map(|m| (m.rating_key.as_str(), m.kind.as_str())).collect();
    assert_eq!(rows, [("m1", "movie"), ("s1", "show")]);
    let path = &fake.log.lock().unwrap()[0].0;
    for part in ["personIds=p1", "includeItemTypes=Movie%2CSeries", "recursive=true", "sortOrder=Descending"] {
        assert!(path.contains(part), "{part} in {path}");
    }
}

/// Starting a playback asks for the item at each step; the item its page read seconds before is
/// used again, until a write about it (here, marking it watched) makes the next step ask anew.
#[test]
fn a_playback_reads_its_item_once_until_a_write_changes_it() {
    let (c, fake) = signed_in(vec![
        ("/Items/e1?", 200, r#"{"Id":"e1","Name":"Pilot","Type":"Episode","SeriesId":"sh1","ParentIndexNumber":1,"IndexNumber":1}"#),
        ("/Shows/sh1/Episodes", 200, r#"{"Items":[{"Id":"e1","Name":"Pilot","Type":"Episode","SeriesId":"sh1"}]}"#),
        ("/UserPlayedItems/e1", 200, ""),
    ]);
    let reads = || fake.log.lock().unwrap().iter().filter(|(p, ..)| p.starts_with("/Items/e1?")).count();
    assert_eq!(c.metadata("e1").unwrap().title, "Pilot");
    assert_eq!(c.metadata_recent("e1").unwrap().title, "Pilot");
    assert_eq!(c.play_queue("e1", true).unwrap().metadata.len(), 1);
    assert_eq!(reads(), 1, "the page's read serves the playback's steps");
    assert!(fake.log.lock().unwrap().iter().any(|(p, ..)| p.starts_with("/Shows/sh1/Episodes")), "its show from the item");
    assert!(c.metadata_recent("e2").is_none(), "another item is never served from it");
    assert!(c.mark_played("e1"));
    assert!(c.metadata_recent("e1").is_some());
    assert_eq!(reads(), 2, "a write makes the next step ask again");
}

/// An episode plays within its show: the episode before it is there for Previous, the rest after
/// it for Up Next, and it is the selected row.
#[test]
fn an_episode_plays_in_a_queue_of_its_show_around_it() {
    let (c, fake) = signed_in(vec![
        ("/Items/e2?", 200, r#"{"Id":"e2","Name":"Second","Type":"Episode","SeriesId":"sh1","ParentIndexNumber":1,"IndexNumber":2}"#),
        ("/Shows/sh1/Episodes?userId=u1&adjacentTo=e2", 200, r#"{"Items":[
            {"Id":"e1","Name":"Pilot","Type":"Episode","SeriesId":"sh1","ParentIndexNumber":1,"IndexNumber":1},
            {"Id":"e2","Name":"Second","Type":"Episode","SeriesId":"sh1","ParentIndexNumber":1,"IndexNumber":2},
            {"Id":"e3","Name":"Third","Type":"Episode","SeriesId":"sh1","ParentIndexNumber":1,"IndexNumber":3}]}"#),
        ("/Shows/sh1/Episodes", 200, r#"{"Items":[
            {"Id":"e2","Name":"Second","Type":"Episode","SeriesId":"sh1","ParentIndexNumber":1,"IndexNumber":2},
            {"Id":"e3","Name":"Third","Type":"Episode","SeriesId":"sh1","SeriesName":"Show","ParentIndexNumber":1,"IndexNumber":3,"RunTimeTicks":27000000000}]}"#),
    ]);
    let q = c.play_queue("e2", true).unwrap();
    let keys: Vec<_> = q.metadata.iter().map(|m| m.rating_key.as_str()).collect();
    assert_eq!(keys, ["e1", "e2", "e3"]);
    assert_eq!((q.play_queue_total_count, q.play_queue_selected_item_offset), (3, 1));
    assert_eq!(q.play_queue_selected_item_id, q.metadata[1].play_queue_item_id);
    assert_ne!(q.metadata[0].play_queue_item_id, q.metadata[1].play_queue_item_id);
    assert_eq!((q.metadata[2].kind.as_str(), q.metadata[2].index), ("episode", 3));
    assert!(q.play_queue_id > 0);
    assert!(fake.log.lock().unwrap().iter().any(|(p, ..)| p.starts_with("/Shows/sh1/Episodes") && p.contains("startItemId=e2")));

    // Read again (Previous, then Next back to it), the queue carries the resume point its stop
    // just reported, in the queue's order; another queue's id gets nothing.
    let (c, _) = signed_in(vec![
        ("/Items/e2?", 200, r#"{"Id":"e2","Name":"Second","Type":"Episode","SeriesId":"sh1"}"#),
        ("/Shows/sh1/Episodes?userId=u1&adjacentTo=e2", 200, r#"{"Items":[
            {"Id":"e1","Name":"Pilot","Type":"Episode","SeriesId":"sh1"},
            {"Id":"e2","Name":"Second","Type":"Episode","SeriesId":"sh1"}]}"#),
        ("/Shows/sh1/Episodes", 200, r#"{"Items":[{"Id":"e2","Name":"Second","Type":"Episode","SeriesId":"sh1"}]}"#),
        ("/Items?userId=u1&ids=e1%2Ce2", 200, r#"{"Items":[
            {"Id":"e2","Name":"Second","Type":"Episode","SeriesId":"sh1","UserData":{"PlaybackPositionTicks":6000000000}},
            {"Id":"e1","Name":"Pilot","Type":"Episode","SeriesId":"sh1"}]}"#),
    ]);
    let q = c.play_queue("e2", true).unwrap();
    let w = c.play_queue_window(&q.play_queue_id.to_string()).unwrap();
    let rows: Vec<_> = w.metadata.iter().map(|m| (m.rating_key.as_str(), m.play_queue_item_id, m.view_offset)).collect();
    assert_eq!(rows, [("e1", q.metadata[0].play_queue_item_id, 0), ("e2", q.metadata[1].play_queue_item_id, 600_000)]);
    assert_eq!(w.play_queue_id, q.play_queue_id);
    assert!(c.play_queue_window(&(q.play_queue_id + 1).to_string()).is_none());

    // Jellyfin may spell the same id another way on another endpoint: the episode is still found.
    let (c, _) = signed_in(vec![
        ("/Items/e2?", 200, r#"{"Id":"e2","Name":"Second","Type":"Episode","SeriesId":"sh1"}"#),
        ("/Shows/sh1/Episodes?userId=u1&adjacentTo=e2", 200, r#"{"Items":[
            {"Id":"E1","Name":"Pilot","Type":"Episode","SeriesId":"sh1"},
            {"Id":"E2","Name":"Second","Type":"Episode","SeriesId":"sh1"}]}"#),
        ("/Shows/sh1/Episodes", 200, r#"{"Items":[{"Id":"e2","Name":"Second","Type":"Episode","SeriesId":"sh1"}]}"#),
    ]);
    let q = c.play_queue("e2", true).unwrap();
    assert_eq!((q.metadata.len(), q.play_queue_selected_item_offset), (2, 1), "an upper-case spelling still finds it");

    // The first episode has none before it: it is the first row.
    let (c, _) = signed_in(vec![
        ("/Items/e1?", 200, r#"{"Id":"e1","Name":"Pilot","Type":"Episode","SeriesId":"sh1"}"#),
        ("/Shows/sh1/Episodes", 200, r#"{"Items":[{"Id":"e1","Name":"Pilot","Type":"Episode","SeriesId":"sh1"},
            {"Id":"e2","Name":"Second","Type":"Episode","SeriesId":"sh1"}]}"#),
    ]);
    let q = c.play_queue("e1", true).unwrap();
    assert_eq!((q.play_queue_selected_item_offset, q.metadata[0].rating_key.as_str()), (0, "e1"));

    // A movie, or a queue that is not continuous, is the item alone.
    let (c, _) = signed_in(vec![("/Items/m1?", 200, r#"{"Id":"m1","Name":"Film","Type":"Movie"}"#)]);
    let q = c.play_queue("m1", true).unwrap();
    assert_eq!((q.metadata.len(), q.play_queue_total_count), (1, 1));
    let (c, fake) = signed_in(vec![("/Items/e1?", 200, r#"{"Id":"e1","Name":"Pilot","Type":"Episode","SeriesId":"sh1"}"#)]);
    assert_eq!(c.play_queue("e1", false).unwrap().metadata.len(), 1);
    assert!(!fake.log.lock().unwrap().iter().any(|(p, ..)| p.starts_with("/Shows/")));
}

#[test]
fn season_episodes_are_listed_under_the_show() {
    let (c, fake) = signed_in(vec![("/Shows/", 200, r#"{"Items":[{"Id":"e1","Name":"Pilot","Type":"Episode"}]}"#)]);
    let season = Metadata { kind: "season".into(), rating_key: "se1".into(), parent_rating_key: "sh1".into(), ..Default::default() };
    assert_eq!(c.children(&season, 0, 50).unwrap().metadata.len(), 1);
    assert!(fake.log.lock().unwrap()[0].0.starts_with("/Shows/sh1/Episodes?userId=u1&seasonId=se1"));
}

/// Sign-in keeps the user's avatar tag, which the account chip shows (`Backend::signed_in_user`).
#[test]
fn sign_in_keeps_the_users_avatar() {
    let (mut c, _) = client(vec![(
        "/Users/AuthenticateByName",
        200,
        r#"{"User":{"Id":"5F0A-11","Name":"alice","PrimaryImageTag":"abc"},"AccessToken":"tok","ServerId":"SRV"}"#,
    )]);
    let s = c.sign_in("alice", "pw").expect("signed in");
    assert_eq!((s.user_name.as_str(), s.avatar_tag.as_deref()), ("alice", Some("abc")));
    assert_eq!(paths::user_image(&s.user_id, "abc"), "/Users/5f0a11/Images/Primary?quality=90&tag=abc");
    // No avatar set: no tag, and the chip shows the initial.
    let (mut c, _) = client(vec![("/Users/AuthenticateByName", 200, AUTH)]);
    assert_eq!(c.sign_in("alice", "pw").unwrap().avatar_tag, None);
}

/// The server's verdict: a POST carrying the device profile, and its stream re-issued under this
/// client's session and token, from the resume point.
#[test]
fn playback_info_asks_with_the_profile_and_its_stream_is_ours_to_stop() {
    let (c, fake) = signed_in(vec![(
        "/Items/e1/PlaybackInfo",
        200,
        r#"{"MediaSources":[{"Id":"ms1","SupportsDirectPlay":false,
            "TranscodingUrl":"/videos/e1/stream.mkv?DeviceId=dev1&PlaySessionId=srv&api_key=old&TranscodeReasons=SubtitleCodecNotSupported"}]}"#,
    )]);
    let profile = serde_json::json!({"Name": "test"});
    let v = c.playback_info("e1", Some("ms1"), Some(1), Some(3), &profile).verdict().unwrap();
    assert!(!v.direct_play && v.video_encode && !v.audio_encode);
    {
        // The policy read runs beside the verdict, so the log's order is not fixed.
        let log = fake.log.lock().unwrap();
        let (path, _, body, _) = log.iter().find(|(_, verb, _, _)| *verb == Verb::Post).expect("the verdict is a POST");
        assert!(path.starts_with("/Items/e1/PlaybackInfo?userId=u1&isPlayback=true"));
        assert!(path.contains("&mediaSourceId=ms1&audioStreamIndex=1&subtitleStreamIndex=3"));
        assert_eq!(serde_json::from_str::<serde_json::Value>(body.as_deref().unwrap()).unwrap()["DeviceProfile"]["Name"], "test");
    }
    let url = c.server_transcode_url(v.url.as_deref().unwrap(), "ours", 6_000_000_000);
    assert!(url.starts_with("http://jf:8096/videos/e1/stream.mkv?DeviceId=dev1"));
    assert!(url.contains("PlaySessionId=ours") && url.contains("StartTimeTicks=6000000000") && url.ends_with("ApiKey=tok"));
    assert!(!url.contains("srv") && !url.contains("api_key=old"));
    assert!(c.is_transcoding("ours"), "stopped with the rest of this client's transcodes");
}

/// The user's policy rides with the verdict: without video transcoding the server copies the
/// picture, so a video reason is not an encode.
#[test]
fn playback_info_reads_whether_the_user_may_transcode() {
    let (c, _) = signed_in(vec![
        (
            "/Items/e1/PlaybackInfo",
            200,
            r#"{"MediaSources":[{"Id":"ms1","SupportsDirectPlay":false,
                "TranscodingUrl":"/videos/e1/stream.mkv?TranscodeReasons=VideoCodecNotSupported,AudioCodecNotSupported"}]}"#,
        ),
        ("/Users/u1", 200, r#"{"Id":"u1","Policy":{"EnableVideoPlaybackTranscoding":false,"EnableAudioPlaybackTranscoding":true}}"#),
    ]);
    let v = c.playback_info("e1", Some("ms1"), None, None, &serde_json::json!({})).verdict().unwrap();
    assert!(!v.direct_play && !v.video_encode && v.audio_encode);
}

/// A user read a moment ago as allowed no video encode is asked for again: the owner may have lifted it.
#[test]
fn playback_info_asks_again_for_a_policy_that_forbids() {
    let policy = |video| format!(r#"{{"Id":"u1","Policy":{{"EnableVideoPlaybackTranscoding":{video}}}}}"#);
    let (c, _) = signed_in(vec![
        (
            "/Items/e1/PlaybackInfo",
            200,
            r#"{"MediaSources":[{"Id":"ms1","TranscodingUrl":"/videos/e1/stream.mkv?TranscodeReasons=VideoCodecNotSupported"}]}"#,
        ),
        ("/Users/u1", 200, policy(true).leak()),
    ]);
    c.remember_user(Arc::new(serde_json::from_str(&policy(false)).unwrap()));
    let v = c.playback_info("e1", Some("ms1"), None, None, &serde_json::json!({})).verdict().unwrap();
    assert!(v.video_encode);
}

/// A refusal is told apart from an ask that gave no verdict, whose HTTP status is kept for the log.
#[test]
fn playback_info_tells_a_refusal_from_no_verdict() {
    use crate::jellyfin::playback_info::Outcome;
    let ask = |routes| signed_in(routes).0.playback_info("e1", Some("ms1"), None, None, &serde_json::json!({}));
    let answered = |status, body| ask(vec![("/Items/e1/PlaybackInfo", status, body)]);
    for code in ["NotAllowed", "NoCompatibleStream", "RateLimitExceeded"] {
        let body: &'static str = format!(r#"{{"MediaSources":[],"ErrorCode":"{code}"}}"#).leak();
        assert_eq!(answered(200, body), Outcome::Refused(code.into()));
    }
    assert_eq!(ask(vec![]), Outcome::NoVerdict(None));
    assert_eq!(answered(500, ""), Outcome::NoVerdict(Some(500)));
    assert_eq!(answered(200, "not json"), Outcome::NoVerdict(Some(200)));
    assert_eq!(answered(200, r#"{"MediaSources":[],"ErrorCode":null}"#), Outcome::NoVerdict(Some(200)));
}

/// The favourite write: POST to add, DELETE to remove, on the current route, and the older
/// `/Users/{userId}/FavoriteItems/{itemId}` when a server answers 404 to it.
#[test]
fn favourites_are_written_with_a_fallback_to_the_older_route() {
    let (c, fake) = signed_in(vec![("/UserFavoriteItems/", 200, "{}")]);
    assert!(c.set_favorite("m1", true) && c.set_favorite("m1", false));
    {
        let log = fake.log.lock().unwrap();
        assert_eq!((log[0].0.as_str(), log[0].1), ("/UserFavoriteItems/m1?userId=u1", Verb::Post));
        assert_eq!((log[1].0.as_str(), log[1].1), ("/UserFavoriteItems/m1?userId=u1", Verb::Delete));
    }
    let (c, fake) = signed_in(vec![("/UserFavoriteItems/", 404, ""), ("/Users/u1/FavoriteItems/", 200, "{}")]);
    assert!(c.set_favorite("m2", true));
    assert_eq!(fake.log.lock().unwrap()[1].0, "/Users/u1/FavoriteItems/m2");
    let (c, _) = signed_in(vec![("/UserFavoriteItems/", 500, "")]);
    assert!(!c.set_favorite("m3", true), "a refusal is reported, so the mark flips back");
}

/// Reading an item records its favourite mark for the menu and the detail page.
#[test]
fn an_items_favourite_mark_is_recorded_as_it_is_read() {
    let (c, _) = signed_in(vec![("/Items/fav9", 200, r#"{"Id":"fav9","Name":"Film","Type":"Movie","UserData":{"IsFavorite":true}}"#)]);
    c.metadata("fav9").unwrap();
    assert!(crate::jellyfin::favorites::state(c.user_id(), "fav9"));
}

/// The single item's answer can be older than the listing's: the mark held stands.
#[test]
fn an_items_own_answer_does_not_undo_the_mark_a_listing_gave() {
    let (c, _) = signed_in(vec![("/Items/fav10", 200, r#"{"Id":"fav10","Name":"Film","Type":"Movie","UserData":{"IsFavorite":false}}"#)]);
    crate::jellyfin::favorites::note(c.user_id(), "fav10", true);
    c.metadata("fav10").unwrap();
    assert!(crate::jellyfin::favorites::state(c.user_id(), "fav10"));
}

#[test]
fn watched_state_writes_use_the_right_verbs() {
    let (c, fake) = signed_in(vec![("/UserPlayedItems/", 200, "{}"), ("/UserItems/", 200, "{}")]);
    assert!(c.mark_played("m1") && c.mark_unplayed("m1"));
    let log = fake.log.lock().unwrap();
    let verbs: Vec<_> = log.iter().map(|(p, v, b, _)| (p.as_str(), *v, b.clone())).collect();
    assert_eq!(verbs[0], ("/UserPlayedItems/m1?userId=u1", Verb::Post, None));
    assert_eq!(verbs[1], ("/UserPlayedItems/m1?userId=u1", Verb::Delete, None));
    assert_eq!(verbs.len(), 2);
}

/// A movie leaves Continue Watching with one write that only clears the resume point.
#[test]
fn a_movie_leaves_continue_watching_with_one_write() {
    let (c, fake) = signed_in(vec![("/UserItems/", 200, "{}")]);
    image_tags::note_kind("m2", "movie");
    assert!(c.leave_continue_watching("m2"));
    let log = fake.log.lock().unwrap();
    assert_eq!(log.len(), 1);
    assert_eq!(log[0].0, "/UserItems/m2/UserData?userId=u1");
    assert_eq!(log[0].1, Verb::Post);
    assert_eq!(log[0].2.as_deref(), Some(r#"{"PlaybackPositionTicks":0}"#));
}

/// An episode is also recorded as dismissed, and Next Up then leaves it out.
#[test]
fn a_dismissed_episode_stays_out_of_next_up() {
    let prefs = r#"{"Id":"finnative","CustomPrefs":{"dismissedNextUp":"e0"}}"#;
    let (c, fake) = signed_in(vec![
        ("/UserItems/", 200, "{}"),
        ("/DisplayPreferences/finnative", 200, prefs),
        ("/Shows/NextUp", 200, r#"{"Items":[{"Id":"e0","Name":"Gone","Type":"Episode"},{"Id":"e9","Name":"Kept","Type":"Episode"}]}"#),
    ]);
    image_tags::note_kind("e1", "episode");
    assert!(c.leave_continue_watching("e1"));
    {
        let log = fake.log.lock().unwrap();
        let write = log.iter().find(|(p, v, ..)| p.starts_with("/DisplayPreferences/") && *v == Verb::Post).unwrap();
        assert!(write.2.as_deref().unwrap().contains(r#""dismissedNextUp":"e0,e1""#), "{:?}", write.2);
    }
    let names: Vec<_> = c.next_up(0, 10).unwrap().metadata.iter().map(|m| m.title.clone()).collect();
    assert_eq!(names, ["Kept"]);
}

/// The dismissed list is read once and then reused: Home's deck reads do not ask for it again,
/// and this client's own dismissal is seen at once without another read.
#[test]
fn the_dismissed_list_is_read_once_and_kept_by_this_clients_write() {
    let prefs = r#"{"Id":"finnative","CustomPrefs":{"dismissedNextUp":"e0"}}"#;
    let (c, fake) = signed_in(vec![
        ("/UserItems/", 200, "{}"),
        ("/DisplayPreferences/finnative", 200, prefs),
        ("/Shows/NextUp", 200, r#"{"Items":[{"Id":"e0","Name":"Gone","Type":"Episode"},
            {"Id":"e1","Name":"Dismissed here","Type":"Episode"},{"Id":"e9","Name":"Kept","Type":"Episode"}]}"#),
    ]);
    let prefs_reads = || fake.log.lock().unwrap().iter()
        .filter(|(p, v, ..)| p.starts_with("/DisplayPreferences/") && *v == Verb::Get).count();
    let titles = |c: &JfClient| c.next_up(0, 10).unwrap().metadata.iter().map(|m| m.title.clone()).collect::<Vec<_>>();
    assert_eq!(titles(&c), ["Dismissed here", "Kept"]);
    assert_eq!(titles(&c), ["Dismissed here", "Kept"]);
    assert_eq!(prefs_reads(), 1, "read once for both deck reads");
    image_tags::note_kind("e1", "episode");
    assert!(c.leave_continue_watching("e1"));
    assert_eq!(prefs_reads(), 2, "the write starts from the server's record");
    assert_eq!(titles(&c), ["Kept"], "this client's write is seen at once");
    assert_eq!(prefs_reads(), 2, "without another read");
}

/// Next Up is paged after the dismissed episodes are left out: the server's own paging counts
/// them, so a second page and the total are this app's, not the server's.
#[test]
fn next_up_pages_after_the_dismissed_episodes_are_left_out() {
    let prefs = r#"{"Id":"finnative","CustomPrefs":{"dismissedNextUp":"e0"}}"#;
    let (c, fake) = signed_in(vec![
        ("/DisplayPreferences/finnative", 200, prefs),
        ("/Shows/NextUp", 200, r#"{"TotalRecordCount":3,"Items":[{"Id":"e0","Name":"Gone","Type":"Episode"},
            {"Id":"e1","Name":"First","Type":"Episode"},{"Id":"e2","Name":"Second","Type":"Episode"}]}"#),
    ]);
    let page = c.next_up(1, 1).unwrap();
    let names: Vec<_> = page.metadata.iter().map(|m| m.title.clone()).collect();
    assert_eq!(names, ["Second"]);
    assert_eq!((page.offset, page.size, page.total_size), (1, 1, 2));
    let log = fake.log.lock().unwrap();
    let reads: Vec<_> = log.iter().filter(|(p, ..)| p.starts_with("/Shows/NextUp")).map(|(p, ..)| p.as_str()).collect();
    assert!(reads.iter().all(|p| p.contains("startIndex=0&")), "read from the top: {reads:?}");
    assert!(reads[0].ends_with("&limit=2"), "beside the first read of the dismissed list, to the window's end: {}", reads[0]);
    assert!(reads[1].ends_with("&limit=3"), "then past it by the dismissed episodes: {}", reads[1]);
    drop(log);
    c.next_up(1, 1).unwrap();
    let reads = fake.log.lock().unwrap().iter().filter(|(p, ..)| p.starts_with("/Shows/NextUp")).count();
    assert_eq!(reads, 3, "a list read before sets the depth of the next read, which is then enough");
}

/// The dismissed list has no cap: it keeps every dismissed episode still in Next Up and lets go of
/// the ones Next Up has moved past.
#[test]
fn a_dismissal_keeps_every_episode_still_in_next_up() {
    let ids: Vec<String> = (0..60).map(|n| format!("e{n}")).collect();
    let prefs: &'static str = format!(r#"{{"Id":"finnative","CustomPrefs":{{"dismissedNextUp":"gone,{}"}}}}"#, ids.join(",")).leak();
    let items = ids.iter().map(|id| format!(r#"{{"Id":"{id}","Name":"Ep","Type":"Episode"}}"#)).collect::<Vec<_>>().join(",");
    let next_up: &'static str = format!(r#"{{"Items":[{items}]}}"#).leak();
    let (c, fake) = signed_in(vec![
        ("/UserItems/", 200, "{}"),
        ("/DisplayPreferences/finnative", 200, prefs),
        ("/Shows/NextUp", 200, next_up),
    ]);
    image_tags::note_kind("e99", "episode");
    assert!(c.leave_continue_watching("e99"));
    let log = fake.log.lock().unwrap();
    let write = log.iter().find(|(p, v, ..)| p.starts_with("/DisplayPreferences/") && *v == Verb::Post).unwrap();
    let want = format!(r#""dismissedNextUp":"{},e99""#, ids.join(","));
    assert!(write.2.as_deref().unwrap().contains(&want), "{:?}", write.2);
}

#[test]
fn subtitles_are_searched_in_the_servers_language_codes_and_downloaded_by_handle() {
    let (c, fake) = signed_in(vec![
        ("/Items/m1/RemoteSearch/Subtitles/por", 200, r#"[
            {"Id":"opensubtitles_1","ProviderName":"Open Subtitles","Name":"Film.2019.WEB","Format":"srt",
             "ThreeLetterISOLanguageName":"por","DownloadCount":900,"IsHashMatch":false},
            {"Id":"opensubtitles_2","ProviderName":"Open Subtitles","Name":"Film.2019.BluRay","Format":"SRT",
             "ThreeLetterISOLanguageName":"por","DownloadCount":12,"IsHashMatch":true,"HearingImpaired":true},
            {"Id":null,"Name":"no handle"}]"#),
        ("/Items/m1/RemoteSearch/Subtitles/opensubtitles_2", 204, ""),
    ]);
    let found = c.subtitle_candidates("m1", "pt").unwrap();
    let rows: Vec<_> = found.stream.iter().map(|s| (s.key.as_str(), s.stream_type, s.format.as_str(), s.hearing_impaired)).collect();
    assert_eq!(rows, [("opensubtitles_1", 3, "srt", 0), ("opensubtitles_2", 3, "srt", 1)], "a row without a handle is dropped");
    assert_eq!((found.stream[0].provider_title.as_str(), found.stream[0].language_code.as_str()), ("Open Subtitles", "por"));
    assert!(found.stream[1].score > found.stream[0].score, "a match on the file outranks downloads");
    assert!(c.download_subtitle("m1", "opensubtitles_2"));
    let log = fake.log.lock().unwrap();
    assert!(log[0].0.starts_with("/Items/m1/RemoteSearch/Subtitles/por?"), "{}", log[0].0);
    assert_eq!((log[1].0.as_str(), log[1].1), ("/Items/m1/RemoteSearch/Subtitles/opensubtitles_2", Verb::Post));
}

#[test]
fn playback_reports_start_then_progress_then_stop() {
    let (c, fake) = signed_in(vec![("/Sessions/Playing", 204, "")]);
    let r = |state, position_ms| PlaybackReport {
        item_id: "m1",
        play_session_id: "ps1",
        state,
        position_ms,
        // Stream 0 is reported like any other.
        audio_index: Some(0),
        subtitle_index: None,
    };
    assert!(c.report(&r(PlayState::Playing, 0)));
    assert!(c.report(&r(PlayState::Paused, 61_000)));
    assert!(c.report(&r(PlayState::Stopped, 62_000)));
    assert!(c.report(&r(PlayState::Playing, 0)), "a new play of the same session starts again");
    let log = fake.log.lock().unwrap();
    let paths: Vec<_> = log.iter().map(|(p, ..)| p.as_str()).collect();
    assert_eq!(paths, ["/Sessions/Playing", "/Sessions/Playing/Progress", "/Sessions/Playing/Stopped", "/Sessions/Playing"]);
    let body: serde_json::Value = serde_json::from_str(log[1].2.as_deref().unwrap()).unwrap();
    assert_eq!(body["PositionTicks"], 610_000_000);
    assert_eq!(body["IsPaused"], true);
    assert_eq!(body["AudioStreamIndex"], 0);
    assert!(body.get("SubtitleStreamIndex").is_none());
}

#[test]
fn subtitle_bytes_carry_the_token_and_report_why_not() {
    let (c, fake) = signed_in(vec![("/Videos/m1/ms/Subtitles/3/0/Stream.srt", 200, "1\n00:00:01,000 --> 00:00:02,000\nHi\n")]);
    assert!(c.get_bytes("/Videos/m1/ms/Subtitles/3/0/Stream.srt").unwrap().starts_with(b"1"));
    assert_eq!(fake.log.lock().unwrap()[0].0, "/Videos/m1/ms/Subtitles/3/0/Stream.srt?ApiKey=tok");
    assert_eq!(fake.log.lock().unwrap()[0].2.as_deref(), Some("(file)"), "a file request may wait for the server to extract it");
    let (c, _) = signed_in(vec![("/Videos/", 404, "")]);
    assert_eq!(c.get_bytes("/Videos/x").unwrap_err(), "HTTP 404 (0 bytes)");
}

#[test]
fn library_kinds_are_remembered_from_the_listing() {
    let (c, fake) = signed_in(vec![("/UserViews", 200, VIEWS)]);
    // A kind asked for before any listing lists the libraries itself, once.
    assert_eq!((c.library_kind(1).as_deref(), c.library_kind(2).as_deref()), (Some("movie"), Some("show")));
    assert_eq!(fake.log.lock().unwrap().iter().filter(|(p, ..)| p.starts_with("/UserViews")).count(), 1);
}

/// A section call made before any listing (a resumed sign-in lists nothing up front) lists the
/// libraries first and then asks for that library.
#[test]
fn a_section_call_before_any_listing_lists_the_libraries_first() {
    let (c, fake) = signed_in(vec![("/UserViews", 200, VIEWS), ("/Genres", 200, r#"{"Items":[]}"#)]);
    assert!(c.library_genres(1, "Movie").is_some());
    let log = fake.log.lock().unwrap();
    let paths: Vec<&str> = log.iter().map(|(p, ..)| p.split('?').next().unwrap_or_default()).collect();
    assert_eq!(paths, ["/UserViews", "/Genres"]);
}

#[test]
fn urls_for_the_player_and_the_image_loader() {
    let (c, _) = signed_in(vec![]);
    assert_eq!(
        c.direct_play_url("/Videos/m1/stream?static=true&mediaSourceId=ms1", Some("ps1")),
        "http://jf:8096/Videos/m1/stream?static=true&mediaSourceId=ms1&playSessionId=ps1&ApiKey=tok"
    );
    assert_eq!(
        c.image_path("/Items/m1/Images/Primary?quality=90&tag=t", 300, 450),
        "/Items/m1/Images/Primary?quality=90&tag=t&fillWidth=300&fillHeight=450"
    );
    // Before a client is made, from the saved server's base alone.
    assert_eq!(
        image_path("https://media.example:443/jellyfin", "/Items/m1/Images/Primary?quality=90", 300, 0),
        "/jellyfin/Items/m1/Images/Primary?quality=90&fillWidth=300"
    );
}

const USER: &str = r#"{"Name":"alice","Id":"u1","Policy":{"IsAdministrator":true},
    "Configuration":{"AudioLanguagePreference":"por","PlayDefaultAudioTrack":false,
    "SubtitleLanguagePreference":"eng","SubtitleMode":"Smart","DisplayMissingEpisodes":true,
    "OrderedViews":["lib-m","lib-t"],"CastReceiverId":"F007D354","SomethingNew":{"x":1}}}"#;

#[test]
fn preferences_read_the_users_configuration() {
    let (c, fake) = signed_in(vec![("/Users/u1", 200, USER)]);
    let cfg = c.language_preferences().unwrap();
    assert_eq!(
        (cfg.audio_language_preference.as_str(), cfg.play_default_audio_track),
        ("por", Some(false))
    );
    assert_eq!((cfg.subtitle_language_preference.as_str(), cfg.subtitle_mode.as_str()), ("eng", "Smart"));
    assert_eq!(fake.log.lock().unwrap()[0].0, "/Users/u1");

    let (c, _) = signed_in(vec![("/Users/u1", 200, r#"{"Name":"alice","Id":"u1","Configuration":null}"#)]);
    assert_eq!(c.language_preferences(), Err(PreferenceError::InvalidResponse));
    let (c, _) = signed_in(vec![("/Users/u1", 401, "")]);
    assert_eq!(c.language_preferences(), Err(PreferenceError::Refused));
    let (c, _) = signed_in(vec![]);
    assert_eq!(c.language_preferences(), Err(PreferenceError::Unavailable));
    let (c, fake) = client(vec![("/Users/", 200, USER)]);
    assert_eq!(c.language_preferences(), Err(PreferenceError::Unavailable), "no user signed in");
    assert!(fake.log.lock().unwrap().is_empty());
}

#[test]
fn a_save_posts_the_whole_configuration_back_with_only_its_keys_changed() {
    let (c, fake) = signed_in(vec![("/Users/Configuration", 204, ""), ("/Users/u1", 200, USER)]);
    let update = UserLanguageUpdate {
        subtitle_language_preference: Some("por".into()),
        subtitle_mode: Some("Always"),
        ..Default::default()
    };
    let saved = c.save_language_preferences(&update).unwrap();
    assert_eq!((saved.subtitle_language_preference.as_str(), saved.subtitle_mode.as_str()), ("por", "Always"));
    assert_eq!(saved.audio_language_preference, "por");

    let log = fake.log.lock().unwrap();
    let (path, verb, body, _) = &log[1];
    assert_eq!((path.as_str(), *verb), ("/Users/Configuration?userId=u1", Verb::Post));
    let posted: serde_json::Value = serde_json::from_str(body.as_deref().unwrap()).unwrap();
    let mut expected: serde_json::Value = serde_json::from_str(USER).unwrap();
    let expected = expected.get_mut("Configuration").unwrap().take();
    let mut expected = expected.as_object().unwrap().clone();
    expected.insert("SubtitleLanguagePreference".into(), "por".into());
    expected.insert("SubtitleMode".into(), "Always".into());
    assert_eq!(posted, serde_json::Value::Object(expected), "every other key goes back as it came");
}

#[test]
fn a_refused_save_says_so() {
    let (c, _) = signed_in(vec![("/Users/Configuration", 403, ""), ("/Users/u1", 200, USER)]);
    let update = UserLanguageUpdate { subtitle_mode: Some("None"), ..Default::default() };
    assert_eq!(c.save_language_preferences(&update), Err(PreferenceError::Refused));
}

/// Asking whose a saved token is tells a token the server stopped accepting from a server that did
/// not answer: a profile switch reads the first as "sign in again" and seats the second offline.
#[test]
fn whose_token_it_is_tells_a_refused_token_from_no_answer() {
    let (mut c, _) = client(vec![("/Users/Me", 200, r#"{"Id":"5F0A-11","Name":"alice","ServerId":"SRV"}"#)]);
    let me = c.who_is("tok").expect("the user");
    assert_eq!((me.user_name.as_str(), me.token.as_str()), ("alice", "tok"));
    assert_eq!(c.session().map(|s| s.token.as_str()), Some("tok"));
    for status in [401, 403] {
        let (mut c, _) = client(vec![("/Users/Me", status, "")]);
        assert_eq!(c.who_is("tok"), Err(SignInError::Rejected));
        assert!(c.session().is_none());
    }
    let (mut c, _) = client(vec![("/Users/Me", 500, "")]);
    assert_eq!(c.who_is("tok"), Err(SignInError::Server(500)));
    let (mut c, _) = client(vec![]);
    assert_eq!(c.who_is("tok"), Err(SignInError::Unreachable));
    assert!(c.who_is("tok").is_err());
}

/// A launch asks for Home's shelves, the library list and the saved user's name all at once: one
/// read of the user and one of the libraries answer every one of them.
#[test]
fn a_launch_reads_the_user_and_the_libraries_once() {
    let (c, fake) = signed_in(vec![
        ("/UserViews", 200, VIEWS),
        ("/Users/u1", 200, r#"{"Id":"u1","Name":"t","Configuration":{"OrderedViews":[]},"Policy":{}}"#),
        ("/Items?userId=u1", 200, r#"{"Items":[]}"#),
        ("/Items/Latest", 200, "[]"),
    ]);
    std::thread::scope(|s| {
        s.spawn(|| c.home_hubs());
        s.spawn(|| c.libraries_recent(FRESH));
        s.spawn(|| c.user_value(FRESH));
    });
    assert!(c.user_value(RECENT_CONFIG).is_ok(), "a play's policy reads the same user");
    let log = fake.log.lock().unwrap();
    let count = |prefix: &str| log.iter().filter(|(p, ..)| p.starts_with(prefix)).count();
    assert_eq!((count("/UserViews"), count("/Users/u1")), (1, 1));
}

/// A user this client changed, or the server says changed, is read again.
#[test]
fn a_forgotten_user_is_read_again() {
    let (c, fake) = signed_in(vec![("/Users/u1", 200, r#"{"Id":"u1","Name":"t"}"#)]);
    c.user_value(FRESH).unwrap();
    c.forget_user();
    c.user_value(FRESH).unwrap();
    assert_eq!(fake.log.lock().unwrap().len(), 2);
}

/// The last policy the server answered with outlives a failed read and a change elsewhere in the user.
#[test]
fn the_known_policy_is_the_last_one_answered() {
    for (user, may) in [
        (r#"{"Id":"u1","Name":"t","Policy":{"EnableVideoPlaybackTranscoding":false}}"#, Encoders { video: false, audio: true }),
        (r#"{"Id":"u1","Name":"t","Policy":{"EnableVideoPlaybackTranscoding":true}}"#, Encoders::ALL),
        (r#"{"Id":"u1","Name":"t"}"#, Encoders::ALL),
    ] {
        let (c, fake) = signed_in(vec![("/Users/u1", 200, user)]);
        assert_eq!(c.known_encoders(), None, "not read yet");
        assert!(fake.log.lock().unwrap().is_empty(), "asked nothing");
        assert_eq!(c.encoders(), may, "{user}");
        c.forget_user();
        assert_eq!(c.known_encoders(), Some(may), "kept until the next answer");
        fake.down.store(true, Ordering::Relaxed);
        assert!(c.user_value(FRESH).is_err());
        assert_eq!(c.encoders(), may, "a failed read keeps it");
    }
}

/// Progress keeps the item a playback's later steps read (a seek's transcode, an audio switch);
/// the end of the playback, which moved its resume point, drops it.
#[test]
fn only_a_stop_forgets_the_playing_item() {
    let (c, fake) = signed_in(vec![
        ("/Items/m1", 200, r#"{"Id":"m1","Name":"Film","Type":"Movie"}"#),
        ("/MediaSegments/m1", 200, r#"{"Items":[]}"#),
        ("/Sessions/Playing", 204, ""),
    ]);
    let r = |state| PlaybackReport { item_id: "m1", play_session_id: "ps1", state, position_ms: 1_000, audio_index: None, subtitle_index: None };
    c.metadata("m1").unwrap();
    c.report(&r(PlayState::Playing));
    c.report(&r(PlayState::Playing));
    c.metadata_recent("m1").unwrap();
    c.report(&r(PlayState::Stopped));
    c.metadata_recent("m1").unwrap();
    let log = fake.log.lock().unwrap();
    assert_eq!(log.iter().filter(|(p, ..)| p.starts_with("/Items/m1")).count(), 2, "read at the page and after the stop");
}

/// A playing item outlives the half minute a page's read is reused for: a seek's transcode or an
/// audio switch minutes in does not read it again.
#[test]
fn the_item_is_held_while_it_plays() {
    let (c, _) = signed_in(vec![
        ("/Items/m1", 200, r#"{"Id":"m1","Name":"Film","Type":"Movie"}"#),
        ("/MediaSegments/m1", 200, r#"{"Items":[]}"#),
        ("/Sessions/Playing", 204, ""),
    ]);
    let until = || c.recent_item.lock().unwrap().as_ref().map(|(_, until, ..)| *until).unwrap();
    c.metadata("m1").unwrap();
    assert!(until() <= Instant::now() + RECENT_ITEM);
    c.report(&PlaybackReport { item_id: "m1", play_session_id: "ps1", state: PlayState::Playing, position_ms: 0, audio_index: None, subtitle_index: None });
    assert!(until() > Instant::now() + RECENT_ITEM, "held past the page's reuse");
}

/// A slow transcode start can delay the first report past the page's reuse: the play decision holds.
#[test]
fn the_item_is_held_from_the_play_decision() {
    let (c, _) = signed_in(vec![
        ("/Items/m1", 200, r#"{"Id":"m1","Name":"Film","Type":"Movie"}"#),
        ("/MediaSegments/m1", 200, r#"{"Items":[]}"#),
    ]);
    c.metadata("m1").unwrap();
    c.metadata_playing("m1").unwrap();
    let until = c.recent_item.lock().unwrap().as_ref().map(|(_, until, ..)| *until).unwrap();
    assert!(until > Instant::now() + RECENT_ITEM, "held before any report");
}

/// A page lists its children right after reading the item: the item it read says what it is.
#[test]
fn children_of_a_page_just_read_ask_once() {
    let (c, fake) = signed_in(vec![
        ("/Items/s1", 200, r#"{"Id":"s1","Name":"Show","Type":"Series"}"#),
        ("/MediaSegments/s1", 200, r#"{"Items":[]}"#),
        ("/Shows/s1/Seasons", 200, r#"{"Items":[{"Id":"se1","Name":"Season 1","Type":"Season"}]}"#),
        ("/Shows/s1/NextUp", 200, r#"{"Items":[]}"#),
        ("/Shows/NextUp", 200, r#"{"Items":[]}"#),
        ("/UserItems/Resume", 200, r#"{"Items":[]}"#),
    ]);
    c.metadata("s1").unwrap();
    fake.log.lock().unwrap().clear();
    assert_eq!(c.children_of("s1", 0, 50).unwrap().metadata.len(), 1);
    let log = fake.log.lock().unwrap();
    let paths: Vec<_> = log.iter().map(|(p, ..)| p.split('?').next().unwrap_or("")).collect();
    assert_eq!(paths, ["/Shows/s1/Seasons"]);
}

/// The scrubbing thumbnails of the item a playback just read come from that read.
#[test]
fn a_played_items_thumbnails_come_from_its_page() {
    let (c, fake) = signed_in(vec![
        ("/Items/m1?", 200, r#"{"Id":"m1","Name":"Film","Type":"Movie","MediaSources":[{"Id":"src1"}],
            "Trickplay":{"src1":{"320":{"Width":320,"Height":134,"TileWidth":10,"TileHeight":10,"ThumbnailCount":600,"Interval":10000}}}}"#),
        ("/MediaSegments/m1", 200, r#"{"Items":[]}"#),
    ]);
    c.metadata("m1").unwrap();
    assert_eq!(c.trickplay("m1", 0).map(|t| t.width), Some(320));
    let log = fake.log.lock().unwrap();
    assert_eq!(log.iter().filter(|(p, ..)| p.starts_with("/Items/m1")).count(), 1);
    assert!(log[0].0.contains("Trickplay") || log[1].0.contains("Trickplay"), "the page asks for them");
}

/// An item no listing has shown is asked for once to learn whether it is an episode.
#[test]
fn an_unlisted_item_is_asked_for_its_kind_before_it_leaves_continue_watching() {
    let (c, fake) = signed_in(vec![
        ("/Items?", 200, r#"{"Items":[{"Id":"cwx1","Name":"Film","Type":"Movie"}]}"#),
        ("/UserItems/", 200, "{}"),
    ]);
    assert!(c.leave_continue_watching("cwx1"));
    let log = fake.log.lock().unwrap();
    let paths: Vec<_> = log.iter().map(|(p, ..)| p.split('?').next().unwrap().to_owned()).collect();
    assert_eq!(paths, ["/Items", "/UserItems/cwx1/UserData"]);
}

/// A show a listing has shown asks for its next episode beside the item, and for no segments;
/// a season asks for the item alone.
#[test]
fn a_listed_show_and_season_ask_only_for_what_their_page_needs() {
    let (c, fake) = signed_in(vec![
        ("/Items/kshow1?", 200, r#"{"Id":"kshow1","Name":"Show","Type":"Series"}"#),
        ("/Items/kseason1?", 200, r#"{"Id":"kseason1","Name":"S1","Type":"Season"}"#),
        ("/UserItems/Resume", 200, r#"{"Items":[]}"#),
        ("/Shows/NextUp", 200, r#"{"Items":[{"Id":"kep1","Name":"Next","Type":"Episode"}]}"#),
    ]);
    image_tags::note_kind("kshow1", "show");
    image_tags::note_kind("kseason1", "season");
    let show = c.metadata("kshow1").unwrap();
    assert_eq!(show.on_deck.and_then(|d| d.metadata).map(|e| e.rating_key), Some("kep1".into()));
    c.metadata("kseason1").unwrap();
    let log = fake.log.lock().unwrap();
    assert!(!log.iter().any(|(p, ..)| p.starts_with("/MediaSegments/")), "no segments for either");
    assert_eq!(log.iter().filter(|(p, ..)| p.starts_with("/Shows/NextUp")).count(), 1, "asked once, beside the item");
    assert_eq!(log.len(), 4);
}

/// The socket is the server's `/socket` under its base path, signed in by the token in the
/// query, as `ws` for a plain server and `wss` for a TLS one.
#[test]
fn the_socket_address_carries_the_scheme_the_base_path_and_the_token() {
    let (c, _) = signed_in(vec![]);
    assert_eq!(c.socket_url("tok").as_deref(), Some("ws://jf:8096/socket?ApiKey=tok"));
    let id = ClientIdentity { client: "FinNative".into(), device: "LG".into(), device_id: "dev 1".into(), version: "0".into() };
    let tls = JfClient::new("https://media.example/jellyfin", id, Box::new(CurlTransport));
    assert_eq!(tls.socket_url("t+1").as_deref(), Some("wss://media.example:443/jellyfin/socket?ApiKey=t%2B1"));
}

/// The client says what it can do as the signed-in device, which lists it as a cast target: the
/// device the token was signed in under, which is the one the socket is filed under too.
#[test]
fn capabilities_are_posted_as_this_device() {
    let _serial = plx_base::testlock::serial();
    let (mut c, fake) = client(vec![("/Users/AuthenticateByName", 200, AUTH), ("/Sessions/Capabilities/Full", 204, "")]);
    c.sign_in("alice", "pw").expect("signed in");
    c.report_capabilities();
    let log = fake.log.lock().unwrap();
    let (path, verb, body, headers) = log.last().unwrap();
    assert_eq!((path.as_str(), *verb), ("/Sessions/Capabilities/Full", Verb::Post));
    assert!(body.as_deref().is_some_and(|b| b.contains(r#""SupportsMediaControl":true"#)));
    assert!(headers.iter().any(|h| h.contains("Token=\"tok\"") && !h.contains("DeviceId")));
}

/// A movie library's suggestion rows are titled by why the server suggests them; a row with no
/// films, or a reason this client does not word, is left out.
#[test]
fn a_movie_library_s_suggestions_are_titled_by_their_reason() {
    let _en = plx_os::i18n::language_on_this_thread_for_test(plx_os::i18n::Preference::En);
    let (c, fake) = signed_in(vec![
        ("/UserViews", 200, VIEWS),
        ("/Movies/Recommendations", 200, r#"[
            {"RecommendationType":"SimilarToRecentlyPlayed","BaselineItemName":"Heat","Items":[{"Id":"m1","Name":"Ronin","Type":"Movie"}]},
            {"RecommendationType":"HasActorFromRecentlyPlayed","BaselineItemName":"Al Pacino","Items":[{"Id":"m2","Name":"Serpico","Type":"Movie"}]},
            {"RecommendationType":"HasDirectorFromRecentlyPlayed","BaselineItemName":"Michael Mann","Items":[]},
            {"RecommendationType":"SomethingNew","BaselineItemName":"X","Items":[{"Id":"m3","Name":"Y","Type":"Movie"}]}]"#),
    ]);
    let rows = c.recommendations(1, 12).unwrap();
    let titles: Vec<_> = rows.iter().map(|h| (h.title.as_str(), h.metadata.len())).collect();
    assert_eq!(titles, [("Because you watched Heat", 1), ("Starring Al Pacino", 1)]);
    assert!(rows.iter().all(|h| h.key.is_empty()), "a suggestion row has no listing of its own");
    let log = fake.log.lock().unwrap();
    let asked = log.iter().map(|(p, ..)| p.as_str()).find(|p| p.starts_with("/Movies/Recommendations")).unwrap();
    assert!(asked.contains("parentId=libm") && asked.contains("itemLimit=12"), "{asked}");
}

/// Next Up and Favorites of one library ask the server for that library only.
#[test]
fn a_library_s_next_up_and_favorites_ask_for_that_library() {
    let (c, fake) = signed_in(vec![
        ("/UserViews", 200, VIEWS),
        ("/Shows/NextUp", 200, r#"{"Items":[{"Id":"e1","Name":"Pilot","Type":"Episode"}],"TotalRecordCount":1}"#),
        ("/Items", 200, r#"{"Items":[{"Id":"s1","Name":"Show","Type":"Series"}],"TotalRecordCount":1}"#),
        ("/UserConfiguration", 200, "{}"),
    ]);
    assert_eq!(c.next_up_in(2, 0, 10).unwrap().metadata.len(), 1);
    assert_eq!(c.favorites_in(2, 0, 10).unwrap().metadata.len(), 1);
    let log = fake.log.lock().unwrap();
    for prefix in ["/Shows/NextUp?", "/Items?"] {
        let asked = log.iter().map(|(p, ..)| p.as_str()).find(|p| p.starts_with(prefix)).unwrap();
        assert!(asked.contains("parentId=libt"), "{asked}");
    }
}

/// A signed-in client whose user's policy is `policy`, and the item answering `status` to a delete.
fn deleting(policy: &'static str, status: u16) -> (JfClient, std::sync::Arc<Fake>) {
    let user: &'static str = Box::leak(format!(r#"{{"Id":"5F0A-11","Name":"alice","Policy":{policy}}}"#).into_boxed_str());
    let (mut c, fake) = client(vec![
        ("/Users/AuthenticateByName", 200, AUTH),
        ("/Users/5f0a11", 200, user),
        ("/Items/abc123", status, ""),
    ]);
    c.sign_in("alice", "pw").expect("signed in");
    fake.log.lock().unwrap().clear();
    (c, fake)
}

fn deletes_sent(fake: &Fake) -> Vec<String> {
    fake.log.lock().unwrap().iter().filter(|(_, verb, ..)| *verb == Verb::Delete).map(|(path, ..)| path.clone()).collect()
}

/// The user's permission is read from the server before the write, then the confirmation, and the
/// server's answer is kept as it is: one `DELETE /Items/{id}`, never retried.
#[test]
fn a_delete_reads_the_permission_then_sends_one_delete_and_keeps_the_answer() {
    for (status, expected) in [(204, DeleteResult::Deleted), (200, DeleteResult::Deleted), (401, DeleteResult::Forbidden),
        (403, DeleteResult::Forbidden), (404, DeleteResult::Missing), (500, DeleteResult::Unavailable)] {
        let (c, fake) = deleting(r#"{"EnableContentDeletion":true}"#, status);
        assert_eq!(c.delete_media("abc123", &mut || true), expected, "status {status}");
        let paths: Vec<String> = fake.log.lock().unwrap().iter().map(|(p, ..)| p.clone()).collect();
        assert_eq!(paths, ["/Users/5f0a11", "/Items/abc123"], "status {status}");
        assert_eq!(deletes_sent(&fake), ["/Items/abc123"]);
    }
}

/// Deletion from some libraries is enough to try: the server refuses an item outside them.
#[test]
fn deletion_from_some_libraries_is_a_permission_to_ask() {
    let (c, fake) = deleting(r#"{"EnableContentDeletion":false,"EnableContentDeletionFromFolders":["lib1"]}"#, 403);
    assert_eq!(c.may_delete_media(), Some(true));
    assert_eq!(c.delete_media("abc123", &mut || true), DeleteResult::Forbidden);
    assert_eq!(deletes_sent(&fake).len(), 1);
}

/// No permission, a confirmation withdrawn, or an id that could name more than one item: no write.
#[test]
fn no_permission_a_withdrawn_confirmation_or_a_bad_id_sends_no_delete() {
    for policy in [r#"{}"#, r#"{"EnableContentDeletion":false,"EnableContentDeletionFromFolders":[]}"#] {
        let (c, fake) = deleting(policy, 204);
        assert_eq!(c.may_delete_media(), Some(false));
        assert_eq!(c.delete_media("abc123", &mut || true), DeleteResult::Forbidden);
        assert!(deletes_sent(&fake).is_empty());
    }
    let (c, fake) = deleting(r#"{"EnableContentDeletion":true}"#, 204);
    assert_eq!(c.delete_media("abc123", &mut || false), DeleteResult::IdentityChanged);
    for id in ["", "abc/123", "abc123?recursive=1", "../abc", "a,b"] {
        assert_eq!(c.delete_media(id, &mut || true), DeleteResult::Forbidden, "{id:?}");
    }
    assert!(deletes_sent(&fake).is_empty());
}

/// A server that does not answer the permission read is unavailable, and nothing is written.
#[test]
fn an_unanswered_permission_read_writes_nothing() {
    let (mut c, fake) = client(vec![("/Users/AuthenticateByName", 200, AUTH)]);
    c.sign_in("alice", "pw").expect("signed in");
    assert_eq!(c.delete_media("abc123", &mut || true), DeleteResult::Unavailable);
    assert!(deletes_sent(&fake).is_empty());
}

#[test]
fn a_theme_path_names_the_show_and_fetches_its_first_song_as_mp3() {
    let (c, fake) = signed_in(vec![
        ("/Items/show1/ThemeSongs", 200, r#"{"Items":[{"Id":"song1","Name":"Theme","Type":"Audio"},{"Id":"song2","Type":"Audio"}],"TotalRecordCount":2}"#),
        ("/Audio/song1/universal", 200, "ID3mp3"),
        ("/Items/film1/ThemeSongs", 200, r#"{"Items":[],"TotalRecordCount":0}"#),
    ]);
    let mut show = Metadata { kind: "show".into(), rating_key: "show1".into(), ..Default::default() };
    let mut episode = Metadata { kind: "episode".into(), rating_key: "ep1".into(), grandparent_rating_key: "show1".into(), ..Default::default() };
    let mut season = Metadata { kind: "season".into(), rating_key: "se1".into(), parent_rating_key: "show1".into(), ..Default::default() };
    let mut film = Metadata { kind: "movie".into(), rating_key: "film1".into(), ..Default::default() };
    let mut person = Metadata { kind: "person".into(), rating_key: "p1".into(), ..Default::default() };
    for m in [&mut show, &mut episode, &mut season, &mut film, &mut person] {
        c.note_theme(m);
    }
    assert_eq!(show.effective_theme(), "/library/metadata/1/theme/1");
    assert_eq!(episode.effective_theme(), show.effective_theme(), "an episode plays its show's theme");
    assert_eq!(season.effective_theme(), show.effective_theme(), "a season plays its show's theme");
    assert_eq!(film.effective_theme(), "/library/metadata/2/theme/1");
    assert_eq!(person.effective_theme(), "", "only a title has a theme");

    assert_eq!(c.theme_bytes(show.effective_theme()).as_deref(), Ok(&b"ID3mp3"[..]));
    assert!(fake.log.lock().unwrap().iter().any(|(p, ..)| p.starts_with("/Audio/song1/universal?userId=u1&container=mp3&audioCodec=mp3")));
    assert_eq!(c.theme_bytes(film.effective_theme()), Err("no theme song".to_string()));
    assert_eq!(c.theme_bytes("/library/metadata/9/theme/1"), Err("theme path not issued here".to_string()));
    assert_eq!(c.get_bytes_capped("/Audio/song1/universal", 6).as_deref(), Ok(&b"ID3mp3"[..]));
    assert_eq!(c.get_bytes_capped("/Audio/song1/universal", 5), Err("no answer".to_string()), "a body over the cap is refused");
}

/// Home asks for the deck, then for the pages behind its preview: one read of Continue Watching
/// and Next Up answers both, neither list is counted by the server, and a write about an item
/// makes the next ask read again.
#[test]
fn the_deck_and_its_read_ahead_share_one_read() {
    let (c, fake) = signed_in(vec![
        ("/UserItems/Resume", 200, r#"{"Items":[{"Id":"m1","Name":"Film","Type":"Movie"}]}"#),
        ("/Shows/NextUp", 200, r#"{"Items":[{"Id":"e1","Name":"Next","Type":"Episode","SeriesId":"s1"}]}"#),
        ("/DisplayPreferences/", 200, "{}"),
    ]);
    let reads = |prefix: &str| fake.log.lock().unwrap().iter().filter(|(p, ..)| p.starts_with(prefix)).count();
    let titles = |m: MediaContainer| m.metadata.into_iter().map(|m| m.title).collect::<Vec<_>>();
    assert_eq!(titles(c.deck(0, 12).unwrap()), ["Film", "Next"]);
    let ahead = c.deck(12, 24).unwrap();
    assert_eq!((titles(ahead), reads("/UserItems/Resume"), reads("/Shows/NextUp")), (vec![], 1, 1));
    assert!(fake.log.lock().unwrap().iter().all(|(p, ..)| !p.contains("enableTotalRecordCount=true")));
    let deeper = c.deck(0, 60).unwrap();
    assert_eq!((deeper.total_size, reads("/UserItems/Resume")), (2, 2), "a window past the read goes deeper");
    c.forget_recent();
    let _ = c.deck(0, 12);
    assert_eq!(reads("/UserItems/Resume"), 3, "a write is followed by a fresh read");
}

/// A deck of more than one page, with no Next Up, reports a next page rather than ending at the
/// first; a deck of exactly one page ends there.
#[test]
fn a_deck_longer_than_its_page_reports_a_further_page() {
    let items = |n: usize| {
        let rows: Vec<String> = (0..n).map(|i| format!(r#"{{"Id":"d{i}","Name":"D{i}","Type":"Movie"}}"#)).collect();
        format!(r#"{{"Items":[{}]}}"#, rows.join(","))
    };
    let totals = |n: usize| {
        let body: &'static str = Box::leak(items(n).into_boxed_str());
        let (c, _) = signed_in(vec![("/UserItems/Resume", 200, body), ("/Shows/NextUp", 200, "{}"), ("/DisplayPreferences/", 200, "{}")]);
        let page = c.deck(0, 10).unwrap();
        (page.size, page.total_size)
    };
    assert_eq!(totals(11), (10, 11));
    assert_eq!(totals(10), (10, 10));
}

/// A playlist's members are listed by the playlist's own endpoint, in its order, and each entry
/// carries the id that tells two copies of one item apart.
#[test]
fn a_playlist_lists_its_entries_in_its_own_order() {
    let (c, fake) = signed_in(vec![(
        "/Playlists/pl7/Items",
        200,
        r#"{"Items":[{"Id":"m2","Name":"Second","Type":"Movie","PlaylistItemId":"e1"},
                     {"Id":"m1","Name":"First","Type":"Movie","PlaylistItemId":"e2"},
                     {"Id":"m2","Name":"Second","Type":"Movie","PlaylistItemId":"e3"}],"TotalRecordCount":3}"#,
    )]);
    let parent = Metadata { rating_key: "pl7".into(), kind: "collection".into(), subtype: "playlist".into(), ..Default::default() };
    let page = c.children(&parent, 0, 50).unwrap();
    let titles: Vec<_> = page.metadata.iter().map(|m| m.title.as_str()).collect();
    assert_eq!(titles, ["Second", "First", "Second"]);
    let entries = c.playlist_entries("pl7").unwrap();
    let ids: Vec<_> = entries.iter().map(|e| (e.entry.as_str(), e.item.rating_key.as_str())).collect();
    assert_eq!(ids, [("e1", "m2"), ("e2", "m1"), ("e3", "m2")]);
    let log = fake.log.lock().unwrap();
    assert!(log[0].0.starts_with("/Playlists/pl7/Items?userId=u1") && log[0].0.contains("&limit=50"), "{}", log[0].0);
    assert!(!log[1].0.contains("limit=") && !log[1].0.contains("MediaStreams"), "the edit page reads every entry, lightly: {}", log[1].0);
}

/// Each edit is the server's one call for it.
#[test]
fn each_playlist_edit_is_one_call() {
    let (c, fake) = signed_in(vec![("/Playlists", 200, r#"{"Id":"NEW-1"}"#), ("/Items/", 204, "")]);
    let s = String::from;
    for edit in [
        PlaylistEdit::Create { title: s("Road trip"), items: vec![s("m1"), s("m1"), s("m2")] },
        PlaylistEdit::Add { playlist: s("p1"), items: vec![s("m3")] },
        PlaylistEdit::Rename { playlist: s("p1"), title: s("Trip") },
        PlaylistEdit::Move { playlist: s("p1"), entry: s("e4"), to: 0 },
        PlaylistEdit::Remove { playlist: s("p1"), entry: s("e4") },
        PlaylistEdit::Delete { playlist: s("p1") },
    ] {
        assert!(c.edit_playlist(&edit), "{edit:?}");
    }
    let log = fake.log.lock().unwrap();
    let calls: Vec<_> = log.iter().map(|(p, v, b, _)| (*v, p.as_str(), b.as_deref())).collect();
    assert_eq!(
        calls,
        [
            (Verb::Post, "/Playlists", Some(r#"{"Ids":["m1","m2"],"Name":"Road trip","UserId":"u1"}"#)),
            (Verb::Post, "/Playlists/p1/Items?ids=m3&userId=u1", None),
            (Verb::Post, "/Playlists/p1", Some(r#"{"Name":"Trip"}"#)),
            (Verb::Post, "/Playlists/p1/Items/e4/Move/0", None),
            (Verb::Delete, "/Playlists/p1/Items?entryIds=e4", None),
            (Verb::Delete, "/Items/p1", None),
        ]
    );
}

/// The person page asks for the biography, the filmography and the titles, two of them from the
/// person's own item and two from the person's titles: each is read once. Another person's are
/// read anew.
#[test]
fn a_person_page_reads_the_person_and_their_titles_once() {
    let (c, fake) = signed_in(vec![
        ("/Items/p1?", 200, r#"{"Id":"p1","Name":"Ana Moreira","Type":"Person","ProviderIds":{"Tmdb":"31"}}"#),
        ("/Items/p2?", 404, ""),
        ("https://api.themoviedb.org/3/person/31/", 200, r#"{"cast":[],"crew":[]}"#),
        ("/Items?userId=u1", 200, r#"{"Items":[{"Id":"m1","Name":"Film","Type":"Movie"}]}"#),
    ]);
    let reads = |prefix: &str| fake.log.lock().unwrap().iter().filter(|(p, ..)| p.starts_with(prefix)).count();
    assert_eq!(c.person_profile("p1").unwrap().title, "Ana Moreira");
    assert!(c.person_credits_with("p1", Some("KEY")).is_some());
    assert_eq!(c.person_media("p1").unwrap().metadata.len(), 1);
    assert_eq!((reads("/Items/p1?"), reads("/Items?userId=u1")), (1, 1));
    assert!(c.person_profile("p2").unwrap().title.is_empty(), "never the person read before");
    assert!(c.person_media("p2").is_some());
    assert_eq!((reads("/Items/p2?"), reads("/Items?userId=u1")), (1, 2));
    c.forget_recent();
    assert!(c.person_media("p2").is_some());
    assert_eq!(reads("/Items?userId=u1"), 3, "a write is followed by a fresh read");
}

/// The server cannot page Recently Added, so its pages are cut from one read; another library, or
/// a write about an item, reads again.
#[test]
fn the_pages_of_recently_added_share_one_read() {
    let (c, fake) = signed_in(vec![
        ("/Users/u1", 200, r#"{"Configuration":{}}"#),
        ("/UserViews", 200, VIEWS),
        ("/Items/Latest", 200, r#"[{"Id":"m1","Name":"A","Type":"Movie"},{"Id":"m2","Name":"B","Type":"Movie"},{"Id":"m3","Name":"C","Type":"Movie"}]"#),
    ]);
    let reads = || fake.log.lock().unwrap().iter().filter(|(p, ..)| p.starts_with("/Items/Latest")).count();
    let page = |key, start, size| {
        let m = c.latest_page(key, start, size).unwrap();
        let titles = m.metadata.iter().map(|m| m.title.as_str()).collect::<String>();
        (titles, m.size, m.offset, m.total_size)
    };
    assert_eq!(page(1, 0, 2), ("AB".to_string(), 2, 0, 3));
    assert_eq!(page(1, 2, 2), ("C".to_string(), 1, 2, 3));
    assert_eq!(page(1, 4, 2), (String::new(), 0, 4, 3), "past the end");
    assert_eq!(reads(), 1);
    page(2, 0, 2);
    assert_eq!(reads(), 2, "another library is another list");
    c.forget_recent();
    page(2, 2, 2);
    assert_eq!(reads(), 3, "a write is followed by a fresh read");
}

/// Hold [`VIEWS`], and settings that exclude its films, as read at `at`.
fn hold_since(c: &JfClient, at: Instant) {
    c.recent_libraries.put(Arc::new(serde_json::from_str(VIEWS).unwrap()));
    c.recent_user.put(Arc::new(serde_json::json!({"Configuration": {"LatestItemsExcludes": ["lib-m"]}})));
    c.recent_libraries.last.lock().unwrap().as_mut().unwrap().1 = at;
    c.recent_user.last.lock().unwrap().as_mut().unwrap().1 = at;
}

/// A Home opened again asks for its shelves from the libraries and settings it holds, and reads
/// those two again beside them: here neither answers any more, and the shelves still come.
#[test]
fn home_opened_again_does_not_need_the_libraries_and_settings_to_answer() {
    let (c, fake) = signed_in(vec![
        ("/UserViews", 500, ""),
        ("/Users/u1", 500, ""),
        ("/Items/Latest", 200, r#"[{"Id":"s2","Name":"New","Type":"Series"}]"#),
    ]);
    hold_since(&c, Instant::now() - FRESH * 2);
    let home = c.home_hubs().expect("a Home without the libraries' answer");
    let ids: Vec<_> = home.hub.iter().map(|h| h.hub_identifier.as_str()).collect();
    assert_eq!(ids, ["home.television.recent"], "the held settings still exclude a library");
    let log = fake.log.lock().unwrap();
    for refreshed in ["/UserViews", "/Users/u1"] {
        assert_eq!(log.iter().filter(|(p, ..)| p.starts_with(refreshed)).count(), 1, "{refreshed} is read again");
    }
}

/// Libraries or settings that changed while nobody listened: the shelves asked for from the held
/// ones are asked for again once both reads answer, so Home shows the new ones.
#[test]
fn home_opened_again_follows_what_changed_meanwhile() {
    let (c, fake) = signed_in(vec![
        ("/UserViews", 200, VIEWS),
        ("/Users/u1", 200, r#"{"Configuration":{"OrderedViews":["lib-t","lib-m"]}}"#),
        ("/Items/Latest", 200, r#"[{"Id":"s2","Name":"New","Type":"Series"}]"#),
    ]);
    hold_since(&c, Instant::now() - FRESH * 2);
    let ids = |c: &JfClient| c.home_hubs().unwrap().hub.into_iter().map(|h| h.hub_identifier).collect::<Vec<_>>();
    assert_eq!(ids(&c), ["home.television.recent", "home.movies.recent"]);
    let reads = || fake.log.lock().unwrap().iter().filter(|(p, ..)| p.starts_with("/Items/Latest")).count();
    assert_eq!(reads(), 3, "the held settings' one shelf, then both");
    ids(&c);
    assert_eq!(reads(), 5, "nothing changed since: each shelf once");
}

/// A read that something overtook is answered to its caller and not held.
#[test]
fn a_read_overtaken_by_a_change_is_not_held() {
    let recent = Recent::<i32, ()>::default();
    assert_eq!(recent.get(FRESH, || { recent.forget(); Ok(1) }), Ok(1));
    assert_eq!(recent.held(FRESH), None);
    assert_eq!(recent.get(FRESH, || Ok(2)), Ok(2));
    assert_eq!(recent.held(FRESH), Some(2));
}

/// The socket's keep-alive, twice a minute, is not a change: the lists stay held through it.
#[test]
fn a_keep_alive_forgets_nothing() {
    let (c, _) = signed_in(vec![("/UserItems/Resume", 200, "{}"), ("/Shows/NextUp", 200, "{}"), ("/DisplayPreferences/", 200, "{}")]);
    c.deck(0, 12).unwrap();
    c.heard(&Notification::Ping);
    assert!(c.recent_deck.held(FRESH).is_some());
    c.heard(&Notification::Play(Vec::new()));
    assert!(c.recent_deck.held(FRESH).is_none());
}

#[test]
fn a_window_keeps_its_slice_and_the_total() {
    let c = MediaContainer {
        metadata: (0..5).map(|i| Metadata { rating_key: i.to_string(), ..Default::default() }).collect(),
        ..Default::default()
    };
    let w = window(c, 2, 2);
    let keys: Vec<_> = w.metadata.iter().map(|m| m.rating_key.as_str()).collect();
    assert_eq!(keys, ["2", "3"]);
    assert_eq!((w.size, w.total_size, w.offset), (2, 5, 2));
}
