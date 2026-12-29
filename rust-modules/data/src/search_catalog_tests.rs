//! The Search store's catalog lane (`search/catalog.rs`): the dedupe against the servers, when the
//! pump asks, which landing it takes, and that the lane never moves the server shelves or `State`.
//! The runner side is pinned where the runner lives, `app/adapters/stores.rs`.

use super::catalog::*;
use super::tail_tests::Fake;
use super::test_support::*;
use super::*;
use crate::stores::StoreJob;
use crate::watchlist::model::{Asked, Kind as TitleKind, ServerMatch, TileState};
use crate::watchlist::{GuidLookup, WatchlistAuth, WatchlistInput};
use plx_machine::job::Port;
use plx_plex::plex::watchlist::{WatchItem, WatchKind, WatchlistError};
use plx_plex::plex::{GuidKind, GuidLookupError, GuidMatch};
use std::sync::atomic::{AtomicUsize, Ordering as AtomicOrdering};

const A: &str = "5d776824999c4a001f9a1b01";
const B: &str = "5d776824999c4a001f9a1b02";
const C: &str = "5d776824999c4a001f9a1b03";
const D: &str = "5d776824999c4a001f9a1b04";

fn item(kind: WatchKind, hex: &str, title: &str) -> WatchItem {
    let k = if kind == WatchKind::Show { "show" } else { "movie" };
    WatchItem {
        hex: hex.into(),
        guid: format!("plex://{k}/{hex}"),
        kind: Some(kind),
        title: Some(title.into()),
        year: Some(2004),
        thumb: Some(format!("https://image.tmdb.org/t/p/original/{hex}.jpg")),
        ..Default::default()
    }
}

fn guid(item: &WatchItem) -> String {
    item.guid.clone()
}

fn sid(i: u16) -> ServerId {
    ServerId::from_raw(i)
}

fn held(on: ServerId) -> Asked {
    Asked::Held(ServerMatch::new(on, 42), Default::default())
}

fn hexes(hits: &[CatalogHit]) -> Vec<String> {
    hits.iter().map(|h| crate::watchlist::encode_hex(&h.hex)).collect()
}

/// The dedupe, pure: a title a server holds is on that server's shelf and leaves the lane; one
/// every asked server answered absent is "on no server"; one a server was silent about stays,
/// unknown. Plex's order is kept, a title met twice keeps its first place, and anything but a movie
/// or a show (or an id the service did not give whole) is dropped.
#[test]
fn hits_drop_held_titles_and_keep_absent_and_unanswered_ones_in_order() {
    let items = vec![
        item(WatchKind::Movie, A, "Held on the second server"),
        item(WatchKind::Show, B, "Absent everywhere"),
        item(WatchKind::Movie, C, "Absent on one, silent on the other"),
        WatchItem { kind: Some(WatchKind::Other), ..item(WatchKind::Movie, D, "A collection") },
        item(WatchKind::Show, B, "Absent everywhere, again"),
        item(WatchKind::Movie, "12", "No catalog id"),
    ];
    let answers: Vec<crate::watchlist::Answer> = vec![
        (guid(&items[0]), sid(0), Asked::Absent),
        (guid(&items[0]), sid(1), held(sid(1))),
        (guid(&items[1]), sid(0), Asked::Absent),
        (guid(&items[1]), sid(1), Asked::Absent),
        (guid(&items[2]), sid(0), Asked::Absent),
    ];
    let hits = hits_of(&items, &answers, &[sid(0), sid(1)]);
    assert_eq!(hexes(&hits), [B, C]);
    assert_eq!(hits[0].state, TileState::NotOnAnyServer);
    assert_eq!(hits[0].kind, TitleKind::Show);
    assert_eq!(hits[0].title, "Absent everywhere", "the first place is kept");
    assert_eq!(hits[1].state, TileState::Unknown, "a silent server is not an absent one");
    assert_eq!(hits[1].thumb, format!("https://image.tmdb.org/t/p/original/{C}.jpg"));
    assert_eq!(hits[1].year, Some(2004));

    // With no server to ask nothing can be called absent, and nothing is held.
    let none = hits_of(&items, &[], &[]);
    assert_eq!(hexes(&none), [A, B, C]);
    assert!(none.iter().all(|h| h.state == TileState::Unknown));
    // An answer from a server that was not asked decides nothing.
    let stray = hits_of(&items[..1], &[(guid(&items[0]), sid(9), held(sid(9)))], &[sid(0)]);
    assert_eq!(hexes(&stray), [A]);
}

/// The plex.tv search and the guid lookup a job runs against.
#[derive(Default)]
struct Script {
    items: Vec<WatchItem>,
    fail: Option<WatchlistError>,
    panics: bool,
    /// `(server, guid)` pairs a server holds.
    holds: Vec<(ServerId, String)>,
    /// Servers whose lookup does not answer.
    silent: Vec<ServerId>,
    searches: AtomicUsize,
    /// Guid lookups made, of any server.
    finds: AtomicUsize,
    /// The adapter and the generation a keystroke moves it to while the job's first lookup is out:
    /// a supersede mid-walk, as `supersede` makes it.
    supersede_on_find: Option<(Arc<SearchAdapter>, u32)>,
}

impl CatalogSearchIo for Script {
    fn search(&self, _: &WatchlistAuth, _: &str, limit: u32) -> Result<Vec<WatchItem>, WatchlistError> {
        assert_eq!(limit, CATALOG_LIMIT);
        assert!(!self.panics, "the catalog search blew up");
        self.searches.fetch_add(1, AtomicOrdering::SeqCst);
        match &self.fail {
            Some(e) => Err(e.clone()),
            None => Ok(self.items.clone()),
        }
    }
}

impl GuidLookup for Script {
    fn find(&self, server: ServerId, _: GuidKind, guids: &[String]) -> Result<Vec<GuidMatch>, GuidLookupError> {
        self.finds.fetch_add(1, AtomicOrdering::SeqCst);
        if let Some((adapter, gen)) = &self.supersede_on_find {
            adapter.advance_catalog(*gen);
        }
        if self.silent.contains(&server) {
            return Err(GuidLookupError::Unanswered);
        }
        Ok(guids.iter()
            .filter(|g| self.holds.iter().any(|(s, h)| *s == server && h == *g))
            .map(|g| GuidMatch { guid: g.clone(), rating_key: "42".into(), library_section_id: None, blur: None,
                facts: Default::default() })
            .collect())
    }
}

fn auth() -> WatchlistAuth {
    WatchlistInput::for_test(7).auth().expect("a seated test profile").clone()
}

/// A Search owner over `n` registered servers, pumped with an input that carries an account (or
/// not), its jobs taken by the test.
struct Rig {
    _fresh: Fresh,
    owner: Owner,
    fixture: FixtureInput,
}

fn rig(n: usize) -> Rig {
    let fresh = fresh();
    let mut owner = Owner::default();
    register(&mut owner, n);
    let mut fixture = fixture_input();
    fixture.account = Some(auth());
    Rig { _fresh: fresh, owner, fixture }
}

type CatalogJob = (Job<SearchCatalogReq>, SearchCatalogPort);
type ServerJob = (Job<SearchReq>, SearchPort);

impl Rig {
    fn pump(&mut self, dt: f32) -> bool {
        pump_with_optional_directory(&mut self.owner.state, &self.owner.adapter, dt, None,
            plx_machine::landgate::fixture_gate(), &self.fixture.input())
    }
    fn set_query(&mut self, q: &str) {
        self.owner.set_query(q);
    }
    /// The jobs the last steps left on the outbox: the servers' and the catalog's.
    fn take(&mut self) -> (Vec<ServerJob>, Vec<CatalogJob>) {
        let (mut servers, mut catalog) = (Vec::new(), Vec::new());
        for job in std::mem::take(&mut self.owner.state.jobs) {
            match job {
                StoreJob::Search(job, port) => servers.push((job, port)),
                StoreJob::SearchCatalog(job, port) => catalog.push((job, port)),
                _ => panic!("not a search job"),
            }
        }
        (servers, catalog)
    }
    /// Settle `q` and take the one catalog job it asked, answering nothing.
    fn settled(&mut self, q: &str) -> (Vec<ServerJob>, CatalogJob) {
        self.set_query(q);
        self.pump(0.3);
        let (servers, mut catalog) = self.take();
        assert_eq!(catalog.len(), 1, "one catalog job at the settle");
        (servers, catalog.remove(0))
    }
    fn answer_servers(servers: Vec<ServerJob>, fake: &mut Fake) {
        for (job, port) in servers {
            finish_with_io(&port, job.addr, fake, job.req);
        }
    }
}

fn answer(job: CatalogJob, io: &Script) {
    let (job, port) = job;
    catalog::finish_search_catalog_with(&port, job.addr, io, &job.req);
}

fn script(items: Vec<WatchItem>) -> Script {
    Script { items, ..Default::default() }
}

/// The lane asks once per generation and only once the query has settled: nothing while the
/// keystroke burst is on, ONE job at the settle (beside one request per source), and none after it
/// while that job is out. The job says what it asks: the trimmed query, the limit, every live slot
/// and the keys of the pass, as the account the input carried, addressed by the generation.
#[test]
fn the_lane_asks_once_at_the_settle_and_never_before() {
    let mut rig = rig(2);
    rig.set_query("  wallace ");
    rig.pump(0.1);
    let (servers, catalog) = rig.take();
    assert!(servers.is_empty() && catalog.is_empty(), "the debounce holds both lanes");

    rig.pump(0.2);
    let (servers, mut catalog) = rig.take();
    assert_eq!(servers.len(), 2, "the sources are asked at the settle");
    assert_eq!(catalog.len(), 1, "and the catalog once");
    let (job, port) = catalog.remove(0);
    assert_eq!(job.addr, search_addr(rig.owner.state.gen), "addressed by the query's generation");
    assert_eq!(port, SearchCatalogPort::to(&rig.owner.adapter));
    assert_eq!(job.req.q, "wallace", "the trimmed terms");
    assert_eq!(job.req.limit, CATALOG_LIMIT);
    assert_eq!(job.req.servers, fixture_slots().into_iter().map(|i| sid(i as u16)).collect::<Vec<_>>());
    assert_eq!(job.req.keys, rig.fixture.keys);
    assert_eq!(job.req.auth.generation, auth().generation);

    for _ in 0..(RETRY_FRAMES * 2) {
        rig.pump(0.016);
        assert!(rig.take().1.is_empty(), "the job is out: nothing is asked again");
    }
}

/// No account, no catalog job (the servers are still asked); a query under the floor asks nothing
/// of either lane.
#[test]
fn no_account_or_a_short_query_asks_no_catalog() {
    {
        let mut signed_out = rig(1);
        signed_out.fixture.account = None;
        signed_out.set_query("wallace");
        for _ in 0..4 { signed_out.pump(0.3); }
        let (servers, catalog) = signed_out.take();
        assert_eq!(servers.len(), 1);
        assert!(catalog.is_empty(), "nobody to ask as");
    }
    let mut short = rig(1);
    short.set_query("w");
    for _ in 0..4 { short.pump(0.3); }
    let (servers, catalog) = short.take();
    assert!(servers.is_empty() && catalog.is_empty(), "one character is not a query");
    assert_eq!(short.owner.state.state(), State::Idle);
}

/// A landing publishes the shelf (the held title deduplicated away) and is a new publication; the
/// shelf's art server is the first slot that answered, given once one has.
#[test]
fn a_landing_publishes_the_shelf_and_the_first_answering_server_renders_its_art() {
    let mut rig = rig(1);
    let (servers, job) = rig.settled("wallace");
    let before = rig.owner.state.snapshot();
    let found = vec![item(WatchKind::Movie, A, "Held"), item(WatchKind::Show, B, "Catalog only")];
    let io = Script { holds: vec![(sid(0), guid(&found[0]))], ..script(found) };
    answer(job, &io);
    assert!(rig.owner.adapter.catalog.has_mail());

    assert!(rig.pump(0.016), "the landing changed the publication");
    let shelf = rig.owner.state.catalog().expect("the shelf landed").clone();
    assert_eq!(hexes(&shelf.hits), [B], "the title the server holds is on its shelf, not here");
    assert_eq!(shelf.hits[0].state, TileState::NotOnAnyServer);
    assert_eq!(shelf.art, None, "no server has answered yet");
    let landed = rig.owner.state.snapshot();
    assert!(!before.same_publication(&landed), "a landing is a new publication");
    assert_eq!(landed.view().catalog(), Some(&shelf));
    assert!(landed.view().shelves().is_empty(), "the server shelves did not move");

    Rig::answer_servers(servers, &mut Fake::new().movies(2));
    assert!(rig.pump(0.016));
    assert_eq!(rig.owner.state.catalog().unwrap().art, Some(sid(0)), "the server that answered renders the art");
    let with_art = rig.owner.state.snapshot();
    assert!(!landed.same_publication(&with_art));
    assert!(!rig.pump(0.016), "a quiet pump changes nothing");
    assert!(with_art.same_publication(&rig.owner.state.snapshot()));
}

/// **The posters go through the user's own server when one has answered**, never a friend's shared
/// one ahead of it: of the slots that answered, the current server, else an owned one, else the
/// first in roster order (the Watchlist's `copy_rank`).
#[test]
fn the_art_server_prefers_the_current_then_an_owned_server_over_a_shared_one() {
    let shared = plx_plex::plex::GrantEvidence { owned: false, home: false, owner_id: 42 };
    let owned = plx_plex::plex::GrantEvidence { owned: true, home: false, owner_id: 0 };
    // slots 0 and 1 are friends' shared servers, listed first; slot 2 is the user's own
    let art_with_current = |current: u16| {
        let mut rig = rig(3);
        plx_plex::plex::describe_server(sid(0), "Friend", "friend", shared);
        plx_plex::plex::describe_server(sid(1), "Other friend", "other", shared);
        plx_plex::plex::describe_server(sid(2), "Mine", "", owned);
        assert!(plx_plex::plex::set_current(sid(current)));
        rig.fixture = { let mut f = fixture_input(); f.account = Some(auth()); f };
        let (servers, job) = rig.settled("wallace");
        answer(job, &script(vec![item(WatchKind::Show, B, "Catalog only")]));
        Rig::answer_servers(servers, &mut Fake::new().movies(2));
        for _ in 0..3 { rig.pump(0.016); }
        rig.owner.state.catalog().expect("the shelf landed").art
    };
    assert_eq!(art_with_current(1), Some(sid(1)), "the current server renders the posters, shared or not");
    assert_eq!(art_with_current(2), Some(sid(2)), "the user's own current server, not the shared one listed first");

    // The current server has not answered yet: of the ones that have, the owned one renders them.
    let mut rig = rig(3);
    plx_plex::plex::describe_server(sid(0), "Friend", "friend", shared);
    plx_plex::plex::describe_server(sid(1), "Mine", "", owned);
    plx_plex::plex::describe_server(sid(2), "Other friend", "other", shared);
    assert!(plx_plex::plex::set_current(sid(2)));
    rig.fixture = { let mut f = fixture_input(); f.account = Some(auth()); f };
    let (servers, job) = rig.settled("wallace");
    answer(job, &script(vec![item(WatchKind::Show, B, "Catalog only")]));
    let answered: Vec<_> = servers.into_iter().filter(|(job, _)| job.req.sid != sid(2)).collect();
    assert_eq!(answered.len(), 2);
    Rig::answer_servers(answered, &mut Fake::new().movies(2));
    for _ in 0..3 { rig.pump(0.016); }
    assert_eq!(rig.owner.state.catalog().expect("the shelf landed").art, Some(sid(1)),
        "an owned server renders the posters before a shared one listed first");
}

/// A landing is taken only for the generation on screen: the answer to the query the user typed
/// past is dropped, and an older answer posted after a newer one does not replace it.
#[test]
fn only_the_current_generation_lands() {
    let mut rig = rig(1);
    let (_, old) = rig.settled("wallace");
    let (_, current) = rig.settled("wallace shawn");
    assert_ne!(old.0.addr, current.0.addr);
    answer(old, &script(vec![item(WatchKind::Movie, A, "For the old query")]));
    rig.pump(0.016);
    assert!(rig.owner.state.catalog().is_none(), "a superseded answer is dropped");

    let (_, older) = rig.settled("wallace s");
    let (_, newest) = rig.settled("wallace shawn");
    answer(newest, &script(vec![item(WatchKind::Movie, C, "For the query on screen")]));
    answer(older, &script(vec![item(WatchKind::Movie, B, "For a query typed past")]));
    rig.pump(0.016);
    assert_eq!(hexes(&rig.owner.state.catalog().expect("the current answer landed").hits), [C],
        "the mailbox is monotone: the older answer did not replace it");

    rig.set_query("gromit");
    assert!(rig.owner.state.catalog().is_none(), "a new query clears the shelf at once");
}

/// A job emitted before a `Reset` answers into the adapter it was emitted from, which the reset
/// retired (`SearchStore` rotates it), and lands nowhere.
#[test]
fn a_job_from_before_a_reset_lands_nowhere() {
    let mut rig = rig(1);
    let (_, job) = rig.settled("wallace");
    let retired = Arc::clone(&rig.owner.adapter);
    // `SearchStore::rotate_adapter`'s order on Reset: retire, rotate, then reset.
    retired.retire();
    rig.owner.adapter = Arc::new(SearchAdapter::default());
    rig.owner.reset();
    let io = script(vec![item(WatchKind::Movie, A, "For the profile that left")]);
    answer(job, &io);
    assert_eq!(io.searches.load(AtomicOrdering::SeqCst), 0, "a job from a retired adapter asks plex.tv nothing");
    assert!(retired.catalog.has_mail(), "the answer reached the retired adapter");
    assert!(!rig.owner.adapter.catalog.has_mail(), "and never the replacement");
    rig.pump(0.016);
    assert!(rig.owner.state.catalog().is_none());
    rig.set_query("wallace");
    rig.pump(0.3);
    assert_eq!(rig.take().1.len(), 1, "the query after the reset is asked afresh");
}

/// A failed read is the lane's alone: the servers' answer, the shelves and `State` stand as they
/// were, nothing is published and nothing is asked again for that query. A read that panics is a
/// failure too, and still answers.
#[test]
fn a_failed_or_panicking_read_leaves_the_state_and_the_shelves_alone() {
    for io in [Script { fail: Some(WatchlistError::Transport), ..Default::default() },
        Script { fail: Some(WatchlistError::Refused), ..Default::default() },
        Script { panics: true, ..Default::default() }]
    {
        let mut rig = rig(1);
        let (servers, job) = rig.settled("wallace");
        Rig::answer_servers(servers, &mut Fake::new().movies(3));
        rig.pump(0.016);
        assert_eq!(rig.owner.state.state(), State::Ready);
        let shelves = rig.owner.state.shelves.clone().expect("the server shelves are up");
        let before = rig.owner.state.snapshot();

        answer(job, &io);
        assert!(rig.owner.adapter.catalog.has_mail(), "a failure still answers");
        assert!(!rig.pump(0.016), "a failure publishes nothing");
        assert!(rig.owner.state.catalog().is_none());
        assert_eq!(rig.owner.state.state(), State::Ready);
        assert!(Arc::ptr_eq(&shelves, rig.owner.state.shelves.as_ref().unwrap()), "the shelves are untouched");
        assert!(before.same_publication(&rig.owner.state.snapshot()));
        for _ in 0..(RETRY_FRAMES * 2) {
            rig.pump(0.016);
            assert!(rig.take().1.is_empty(), "a failure is the query's answer: not asked again");
        }
    }
}

/// The server shelves go up while the catalog job is still out: the lane holds nothing back.
#[test]
fn the_server_shelves_publish_while_the_catalog_job_is_out() {
    let mut rig = rig(2);
    let (servers, _out) = rig.settled("wallace");
    Rig::answer_servers(servers, &mut Fake::new().movies(2));
    assert!(rig.pump(0.016));
    assert_eq!(rig.owner.state.state(), State::Ready);
    assert!(!rig.owner.state.shelves().is_empty());
    assert!(rig.owner.state.catalog().is_none(), "the catalog has not answered");
    assert_eq!(rig.owner.state.snapshot().view().shelves().len(), rig.owner.state.shelves().len());
}

/// A job the runner refused is owed: the pump that sees the refusal backs off for the store's
/// `RETRY_FRAMES`, as a source does, and then asks the same request again, once.
#[test]
fn a_refused_catalog_job_is_asked_again_after_the_backoff() {
    let mut rig = rig(1);
    let (_, (job, port)) = rig.settled("wallace");
    port.refused(job.addr);
    rig.pump(0.016);
    assert!(rig.take().1.is_empty(), "the refusal is seen, not answered at once");
    for pumps in 1..RETRY_FRAMES {
        rig.pump(0.016);
        assert!(rig.take().1.is_empty(), "still backed off after {pumps} more pumps");
    }
    rig.pump(0.016);
    let (_, mut again) = rig.take();
    assert_eq!(again.len(), 1, "asked again once the wait is over");
    let (again, again_port) = again.remove(0);
    assert_eq!(again, job, "the same request");
    answer((again, again_port), &script(vec![item(WatchKind::Movie, A, "Answered at last")]));
    rig.pump(0.016);
    assert_eq!(hexes(&rig.owner.state.catalog().expect("the retry landed").hits), [A]);
}

/// The whole job against a script: the search, then every captured slot asked about the hits, a
/// slot whose lookup does not answer leaving them unknown rather than absent.
#[test]
fn a_job_matches_every_captured_slot_and_a_silent_one_leaves_its_titles_unknown() {
    let mut rig = rig(2);
    let (_, job) = rig.settled("wallace");
    let found = vec![item(WatchKind::Movie, A, "Held by slot 1"), item(WatchKind::Movie, B, "Held by nobody")];
    let slots: Vec<ServerId> = fixture_slots().into_iter().map(|i| sid(i as u16)).collect();
    let io = Script { holds: vec![(slots[1], guid(&found[0]))], ..script(found.clone()) };
    answer(job, &io);
    rig.pump(0.016);
    let hits = &rig.owner.state.catalog().unwrap().hits;
    assert_eq!(hexes(hits), [B]);
    assert_eq!(hits[0].state, TileState::NotOnAnyServer, "both slots answered absent");
    assert_eq!(io.searches.load(AtomicOrdering::SeqCst), 1);

    let (_, job) = rig.settled("wallace shawn");
    let io = Script { silent: vec![slots[0]], ..script(found) };
    answer(job, &io);
    rig.pump(0.016);
    let hits = &rig.owner.state.catalog().unwrap().hits;
    assert_eq!(hexes(hits), [A, B], "nothing is held where a slot was silent");
    assert!(hits.iter().all(|h| h.state == TileState::Unknown));
}

/// The request's `Debug` names neither the credential nor the query.
#[test]
fn the_request_debug_hides_the_credential_and_the_query() {
    let mut rig = rig(1);
    let (_, (job, _)) = rig.settled("wallace");
    let shown = format!("{job:?}");
    assert!(!shown.contains("test-credential") && !shown.contains("wallace"), "{shown}");
    assert!(shown.contains("q[7ch]"), "{shown}");
}

/// The lane's reducer on its own: one ask per generation when due, a refusal owed for the wait, a
/// landing counted only for the generation asked (its shelf held in `Shown`), the art server given
/// once, and a supersede that drops the shelf and says so.
#[test]
fn the_lane_reducer_owns_every_phase_and_holds_the_shelf_in_shown() {
    let mut lane = CatalogLane::new();
    assert!(lane.step(CatalogEvent::Pump { gen: 3, due: false, art: None }).is_empty(), "not due: nothing asked");
    assert!(matches!(lane.state(), CatalogState::Idle));
    assert_eq!(lane.step(CatalogEvent::Pump { gen: 3, due: true, art: None }), [CatalogEffect::Ask { gen: 3 }]);
    assert!(lane.step(CatalogEvent::Pump { gen: 3, due: true, art: None }).is_empty(), "asked once");

    assert!(lane.step(CatalogEvent::NotStarted { gen: 2 }).is_empty(), "a refusal of another generation");
    assert!(matches!(lane.state(), CatalogState::Asked { gen: 3 }));
    assert!(lane.step(CatalogEvent::NotStarted { gen: 3 }).is_empty());
    assert!(matches!(lane.state(), CatalogState::Owed { gen: 3, wait: RETRY_FRAMES }));
    for _ in 1..RETRY_FRAMES {
        assert!(lane.step(CatalogEvent::Pump { gen: 3, due: true, art: None }).is_empty(), "the wait holds");
    }
    assert_eq!(lane.step(CatalogEvent::Pump { gen: 3, due: true, art: None }), [CatalogEffect::Ask { gen: 3 }]);

    let hits = hits_of(&[item(WatchKind::Movie, A, "On no server")], &[], &[]);
    assert!(lane.step(CatalogEvent::Read { gen: 2, hits: Some(hits.clone()), art: None }).is_empty(),
        "a landing for a generation not asked is dropped");
    assert!(lane.shelf().is_none());
    assert_eq!(lane.step(CatalogEvent::Read { gen: 3, hits: Some(hits), art: None }), [CatalogEffect::Published]);
    let shown = Arc::clone(lane.shelf().expect("the shelf is in Shown"));
    assert_eq!(shown.art, None);
    assert_eq!(lane.step(CatalogEvent::Pump { gen: 3, due: true, art: Some(sid(1)) }), [CatalogEffect::Published]);
    assert_eq!(lane.shelf().unwrap().art, Some(sid(1)));
    assert_eq!(shown.art, None, "a retained shelf is never rewritten");
    assert!(lane.step(CatalogEvent::Pump { gen: 3, due: true, art: Some(sid(0)) }).is_empty(), "the art server is kept");

    assert_eq!(lane.step(CatalogEvent::Superseded), [CatalogEffect::Published], "dropping a shelf is news");
    assert!(lane.shelf().is_none());
    assert!(lane.step(CatalogEvent::Superseded).is_empty());
    assert_eq!(lane.step(CatalogEvent::Pump { gen: 4, due: true, art: None }), [CatalogEffect::Ask { gen: 4 }]);
    assert!(lane.step(CatalogEvent::Read { gen: 4, hits: None, art: None }).is_empty(), "a failure publishes nothing");
    assert!(matches!(lane.state(), CatalogState::Failed { gen: 4 }));
    assert!(lane.step(CatalogEvent::Pump { gen: 4, due: true, art: None }).is_empty(), "and is not asked again");
}

/// A job whose query was typed past before it ran asks plex.tv nothing and no server: it answers a
/// failed read, which the lane drops, and the current query's job lands as usual.
#[test]
fn a_job_stale_before_it_starts_makes_no_plex_tv_call() {
    let mut rig = rig(2);
    let (_, old) = rig.settled("wallace");
    let (_, current) = rig.settled("wallace shawn");
    let io = script(vec![item(WatchKind::Movie, A, "For the old query")]);
    answer(old, &io);
    assert_eq!(io.searches.load(AtomicOrdering::SeqCst), 0, "no plex.tv read for a superseded query");
    assert_eq!(io.finds.load(AtomicOrdering::SeqCst), 0, "and no server asked");
    assert!(rig.owner.adapter.catalog.has_mail(), "the stale job still answered, once");
    rig.pump(0.016);
    assert!(rig.owner.state.catalog().is_none(), "its answer is dropped");
    answer(current, &script(vec![item(WatchKind::Movie, B, "For the query on screen")]));
    rig.pump(0.016);
    assert_eq!(hexes(&rig.owner.state.catalog().expect("the current job landed").hits), [B]);
}

/// A supersede while the job walks the servers stops the walk: the server after the one being
/// asked is never asked, and the lane drops the failure the job answers.
#[test]
fn a_job_superseded_mid_walk_asks_no_further_server() {
    let mut rig = rig(3);
    let (_, job) = rig.settled("wallace");
    let gen = job.0.addr.req.0;
    let io = Script { supersede_on_find: Some((Arc::clone(&rig.owner.adapter), gen.wrapping_add(1))),
        ..script(vec![item(WatchKind::Movie, A, "Asked of one server only")]) };
    answer(job, &io);
    assert_eq!(io.searches.load(AtomicOrdering::SeqCst), 1, "it was current when it started");
    assert_eq!(io.finds.load(AtomicOrdering::SeqCst), 1, "the first server was asked, and no further one");
    rig.set_query("wallace shawn"); // the keystroke whose supersede the script played
    rig.pump(0.016);
    assert!(rig.owner.state.catalog().is_none(), "the stopped job publishes nothing");
}

/// Every supersede moves the adapter's catalog generation to the store's, and a `Reset` through the
/// store retires the adapter it rotates away, so no job emitted from it is current again.
#[test]
fn a_supersede_moves_the_catalog_generation_and_a_reset_retires_the_adapter() {
    let _fresh = fresh();
    let mut store = crate::stores::search::SearchStore::default();
    assert!(store.run(crate::stores::search::SearchCmd::SetQuery("wallace".into())));
    let gen = store.query_gen();
    let old = store.adapter_for_test();
    assert!(old.catalog_current(gen));
    assert!(!old.catalog_current(gen.wrapping_sub(1)));
    assert!(store.run(crate::stores::search::SearchCmd::SetQuery("wallace shawn".into())));
    assert!(!old.catalog_current(gen), "the keystroke's supersede moved it on");
    assert!(old.catalog_current(store.query_gen()));
    store.run(crate::stores::search::SearchCmd::Reset);
    assert!(!old.catalog_current(store.query_gen()), "the rotated-away adapter is retired");
    assert!(!old.catalog_current(gen.wrapping_add(1)));
    assert!(store.adapter_for_test().catalog_current(store.query_gen()), "the fresh one is on the new generation");
}
