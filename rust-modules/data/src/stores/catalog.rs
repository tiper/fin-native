//! The catalog store (plan §2.4 W6): owns `GET discover /library/metadata/<hex>` for the catalog
//! page, takes its [`WatchlistAuth`] from the input the Bridge hands `open`, and reads membership from `WatchlistStore`
//! (never from a copy of its own).
//!
//! Main-thread state plus an `Arc` mailbox. The store starts no worker: `open(hex)` puts one
//! [`StoreJob::Catalog`] on its outbox ([`CatalogStore::take_jobs`]) that the application's runner
//! starts in the same call (`Bridge::catalog_open`, `Bridge::catalog_pump`). The job's port posts
//! one landing tagged with the request id, and a landing for an older request, another title, or
//! another profile is dropped. The page never touches the metadata store: a catalog title has no
//! server item.
//!
//! **The Related shelves are a second read of the same title** (discussion #1659): the host hands
//! [`CatalogStore::read_related`] the Watchlist's snapshot of the servers right after `open`, and
//! one [`StoreJob::CatalogRelated`] reads the related list, its collection and similar-titles hubs
//! and which of their titles the servers hold (`catalog::read_related`). It lands on its own mailbox
//! and its own request id, whichever of the two reads lands first: rows that land before the record
//! wait for it, and are put on the record's page (`CatalogRecord::detail`) the moment both are in.
//! A watch change on a server card reaches it as it reaches a server page's shelves
//! ([`CatalogStore::apply_edit`]), and one published after the read was asked is made again on the
//! rows it brings before they go on the page (the store's stamp on the shared `ViewLedger`, as every
//! store that reads server rows does), so a reply that was out when the user pressed never undoes the
//! press. The cards a server holds are the page's keys for a read-back ([`CatalogStore::held_keys`]),
//! and a settled read keeps the snapshot it matched against, so a re-read of the page matches again
//! when the servers moved since ([`CatalogStore::related_stale`]).
//!
//! **Every job is answered once, a refusal included.** A job the runner never started (the thread
//! ceiling) answers [`Outcome::NotStarted`] through the port's `refused`: the next pump takes it,
//! marks the request owed and asks again after [`RETRY_FRAMES`]. A read that panics lands as the
//! failure an unanswered one does ([`Load::Unreachable`]), so the page never waits on it.

use super::watchlist::{Status, WatchlistStore};
use super::{StoreId, StoreJob};
use super::watchlist_job::Snapshot;
use crate::catalog::{read_related, record_of, CatalogIo, HeldRows, LiveCatalogIo, LiveHeldRows, Load, Membership, RelatedAnswer};
use crate::watchlist::model::Reach;
use crate::watchlist::{encode_hex, WatchlistAuth, WatchlistInput};
use plx_plex::plex::{Client, KeyedClients, ServerId};
use plx_plex::plex::session::CurrentProfile;
use plx_machine::job::{Job, Port};
use plx_machine::machine::{Addr, MachineId, RequestId};
use plx_plex::plex::watchlist::WatchlistError;
use std::collections::VecDeque;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex};

/// Frames a refused job waits before the next try. A refused job never blocks a frame.
pub(crate) const RETRY_FRAMES: u32 = 120;

/// What a job brings back to the mailbox, whichever way it ended.
enum Outcome {
    /// The read ran (or panicked, which lands as unreachable).
    Read(Load),
    /// The runner never started the job. Nothing was asked of plex.tv and nothing is shown: the
    /// request is owed again and waits out [`RETRY_FRAMES`].
    NotStarted,
}

/// One job's answer, tagged with the request it answers.
struct Landing {
    req: u32,
    outcome: Outcome,
}

/// A related job's answer, tagged with the request it answers: the answer, `None` for a read that
/// failed, or the job never started.
struct RelatedLanding {
    req: u32,
    outcome: Option<Option<RelatedAnswer>>,
}

struct Mailbox<T> {
    mail: Mutex<VecDeque<T>>,
}

impl<T> Default for Mailbox<T> {
    fn default() -> Self {
        Self { mail: Mutex::new(VecDeque::new()) }
    }
}

impl<T> Mailbox<T> {
    fn post(&self, landing: T) {
        self.mail.lock().unwrap_or_else(|e| e.into_inner()).push_back(landing);
    }

    fn take_all(&self) -> Vec<T> {
        self.mail.lock().unwrap_or_else(|e| e.into_inner()).drain(..).collect()
    }
}

/// The one read a [`StoreJob::Catalog`] carries: who to ask as and which title, taken by the
/// step from the input the Bridge read. The request id is the job's address. The seam it reads through rides on the job's port
/// ([`CatalogPort`]), so the request itself is a plain value.
#[derive(Clone, Debug)]
pub struct CatalogReq {
    auth: WatchlistAuth,
    hex: [u8; 12],
}

impl PartialEq for CatalogReq {
    /// [`WatchlistAuth`] carries a credential and no `PartialEq` of its own: two requests are equal
    /// when they ask the same title as the same identity.
    fn eq(&self, other: &Self) -> bool {
        self.hex == other.hex
            && self.auth.client_id == other.auth.client_id
            && self.auth.credential == other.auth.credential
            && self.auth.generation == other.auth.generation
    }
}

#[cfg(test)]
impl CatalogReq {
    pub(crate) fn for_test(auth: WatchlistAuth, hex: [u8; 12]) -> Self {
        Self { auth, hex }
    }
}

/// A read's answer, opaque to the runner: the page state it lands. The runner never names
/// [`Outcome`].
pub struct CatalogAnswer(Load);

/// Where a catalog job's ONE answer goes: the store's mailbox as it was when the job was emitted,
/// and the I/O seam the read goes through (production is [`LiveCatalogIo`]; the seam rides here, not
/// in the request, so the request stays a comparable value). A store that has since opened another
/// title, or been reset, holds a new mailbox, and this port still reaches the retired one nobody
/// pumps. Two ports are equal when they reach the same mailbox.
#[derive(Clone)]
pub struct CatalogPort {
    mailbox: Arc<Mailbox<Landing>>,
    io: Arc<dyn CatalogIo>,
}

impl PartialEq for CatalogPort {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.mailbox, &other.mailbox)
    }
}

impl std::fmt::Debug for CatalogPort {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "CatalogPort({:p})", Arc::as_ptr(&self.mailbox))
    }
}

impl Port<CatalogAnswer> for CatalogPort {
    /// The read's answer, under the request's id.
    fn done(&self, addr: Addr, out: CatalogAnswer) {
        self.mailbox.post(Landing { req: addr.req.0, outcome: Outcome::Read(out.0) });
    }

    /// The job was never started, so nothing will land: say so under the request's id, which is
    /// what makes the next pump owe the request again.
    fn refused(&self, addr: Addr) {
        self.mailbox.post(Landing { req: addr.req.0, outcome: Outcome::NotStarted });
    }
}

/// A catalog job's address: its store and the request id. One read is out at a time and a new
/// `open` or `reset` takes a new id, so no two jobs in flight share an address.
fn catalog_addr(req: u32) -> Addr {
    Addr { to: MachineId::Store(StoreId::Catalog.ord()), req: RequestId(req) }
}

/// The job's IO body and its completion: read the title through the port's seam and post the
/// answer to `port`. This is the worker body the store used to start itself, unchanged
/// (`LiveCatalogIo::fetch` keeps the dev-build read refusal inside `watchlist_transport`), except
/// that a read which unwinds still answers. The answer is posted OUTSIDE the guard, so a panic
/// lands as [`Load::Unreachable`] and never as a missing answer.
pub fn finish_catalog_job(port: &CatalogPort, addr: Addr, req: CatalogReq) {
    let CatalogReq { auth, hex } = req;
    let io = &port.io;
    let load = catch_unwind(AssertUnwindSafe(|| match io.fetch(&auth, &encode_hex(&hex)) {
        Ok(item) => Load::Loaded(Box::new(record_of(&item, io.today().as_deref()))),
        Err(WatchlistError::NotFound) => Load::NotFound,
        // Offline, refused credential, unreadable body, any other status: nothing is stored; the page shows its unreachable state.
        Err(_) => Load::Unreachable,
    }))
    .unwrap_or_else(|_| {
        plx_base::eventlog::log("catalog: the read panicked; the page reads unreachable");
        Load::Unreachable
    });
    port.done(addr, CatalogAnswer(load));
}

/// The related read a [`StoreJob::CatalogRelated`] carries: the identity and title of the record's
/// read, and the Watchlist's snapshot of the servers (their keys, which are reachable, and the copy
/// order), which the guid lookup reads through. The request id is the job's address.
#[derive(Clone)]
pub struct CatalogRelatedReq {
    auth: WatchlistAuth,
    hex: [u8; 12],
    servers: Snapshot,
}

impl PartialEq for CatalogRelatedReq {
    /// As [`CatalogReq`]'s, and the same snapshot.
    fn eq(&self, other: &Self) -> bool {
        self.hex == other.hex && self.servers == other.servers
            && self.auth.client_id == other.auth.client_id
            && self.auth.credential == other.auth.credential
            && self.auth.generation == other.auth.generation
    }
}

impl std::fmt::Debug for CatalogRelatedReq {
    /// Never the credential.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "CatalogRelatedReq(servers {:?} gen {})", self.servers.roster(), self.auth.generation)
    }
}

/// A related read's answer, opaque to the runner: the shelves, or `None` for a read that failed.
pub struct CatalogRelatedAnswer(Option<RelatedAnswer>);

/// Where a related job's ONE answer goes: the related mailbox as it was when the job was emitted
/// (a later `open`, `read_related` or `reset` holds a new one), and the store's plex.tv seam. Two
/// ports are equal when they reach the same mailbox.
#[derive(Clone)]
pub struct CatalogRelatedPort {
    mailbox: Arc<Mailbox<RelatedLanding>>,
    io: Arc<dyn CatalogIo>,
}

impl PartialEq for CatalogRelatedPort {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.mailbox, &other.mailbox)
    }
}

impl std::fmt::Debug for CatalogRelatedPort {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "CatalogRelatedPort({:p})", Arc::as_ptr(&self.mailbox))
    }
}

impl Port<CatalogRelatedAnswer> for CatalogRelatedPort {
    fn done(&self, addr: Addr, out: CatalogRelatedAnswer) {
        self.mailbox.post(RelatedLanding { req: addr.req.0, outcome: Some(out.0) });
    }

    fn refused(&self, addr: Addr) {
        self.mailbox.post(RelatedLanding { req: addr.req.0, outcome: None });
    }
}

/// The job's IO body: the related read through the port's plex.tv seam and the live guid lookup on
/// the clients the request's snapshot keyed (`lookup` is the registry read the runner injects), posted
/// to `port` OUTSIDE the `catch_unwind` guard, so a read that panics lands as a failed one.
pub fn finish_catalog_related_job(port: &CatalogRelatedPort, addr: Addr, lookup: fn(ServerId) -> Option<&'static Client>,
    req: CatalogRelatedReq)
{
    let servers = LiveHeldRows { clients: KeyedClients::new(&req.servers.keys, lookup) };
    finish_catalog_related_with(port, addr, &servers, &req);
}

/// [`finish_catalog_related_job`] over any [`HeldRows`]: what a data test runs a job with. The
/// servers are asked in the Watchlist's copy order, reachable ones only.
pub(crate) fn finish_catalog_related_with(port: &CatalogRelatedPort, addr: Addr, servers: &dyn HeldRows, req: &CatalogRelatedReq) {
    let mut ranked: Vec<ServerId> = req.servers.roster().into_iter().filter(|s| req.servers.reachable(*s)).collect();
    ranked.sort_by_key(|s| req.servers.copy_rank(*s));
    let rows = catch_unwind(AssertUnwindSafe(|| read_related(&*port.io, servers, &ranked, &req.auth, &encode_hex(&req.hex))))
        .unwrap_or_else(|_| {
            plx_base::eventlog::log("catalog: the related read panicked; the page shows no related shelves");
            None
        });
    port.done(addr, CatalogRelatedAnswer(rows));
}

/// Where the open title's related read stands: one field, written by `open`, `reset`,
/// [`CatalogStore::read_related`] and the pump. `stamp` is where in the view-state publish order the
/// read was asked (`crate::viewledger`), and `servers` the snapshot it matched against.
enum RelatedRead {
    /// Nothing asked for the open title (no title, no identity, or the host has not asked yet).
    Idle,
    /// The job for the request is out.
    Asked { ask: CatalogRelatedReq, stamp: crate::viewledger::Stamp },
    /// The runner refused the job: it is asked again once `wait` runs out.
    Owed { wait: u32, ask: CatalogRelatedReq },
    /// The answer landed before the record: it goes on it when it lands.
    Landed { answer: Box<RelatedAnswer>, stamp: crate::viewledger::Stamp, servers: Snapshot },
    /// The rows are on the record, or the read failed. `owed`: the read failed or was only part
    /// answered ([`RelatedAnswer::complete`]), and the page's next re-read asks again.
    Settled { owed: bool, servers: Snapshot },
}

/// How many loaded records the store keeps besides the open one: BACK to a catalog page under
/// another one (a title, its actor, a credit's own catalog page) shows its record at once rather than
/// reading it again behind a loading page. Titles the user opened, a few KB each; one past the bound is
/// read again when opened, never lost.
pub const MAX_RECENT_RECORDS: usize = 8;

pub struct CatalogStore {
    /// The title the page is about, set by `open`.
    pub hex: Option<[u8; 12]>,
    pub load: Load,
    /// Records loaded for titles opened before the current one, oldest first, at most
    /// [`MAX_RECENT_RECORDS`]. Dropped with the identity ([`Self::reset`], a new one in `open`).
    /// With each, how its Related read settled (`(owed, the servers it matched against)`), when it had.
    recent: Vec<([u8; 12], Box<crate::catalog::CatalogRecord>, Option<(bool, Snapshot)>)>,
    io: Arc<dyn CatalogIo>,
    auth: Option<WatchlistAuth>,
    /// A landing for a profile that is gone was dropped: the title the page is about, owed a read
    /// under the new one. The caller that stepped the pump takes it ([`Self::take_reopen`]).
    reopen: Option<[u8; 12]>,
    req: u32,
    /// The request is made but no job is out for it: the runner refused the last one. The pump
    /// emits a new job after [`RETRY_FRAMES`].
    owed: bool,
    retry: u32,
    mailbox: Arc<Mailbox<Landing>>,
    related: RelatedRead,
    related_req: u32,
    /// The view-state publish order (`Stores::view_ledger`), shared at construction.
    ledger: crate::viewledger::ViewLedger,
    related_mailbox: Arc<Mailbox<RelatedLanding>>,
    /// The jobs the step has emitted and nobody has taken to a runner yet ([`Self::take_jobs`]).
    jobs: Vec<StoreJob>,
    notice_gen: AtomicU32,
    notice_dirty: AtomicBool,
}

impl Default for CatalogStore {
    fn default() -> Self {
        Self::with_io(Arc::new(LiveCatalogIo))
    }
}

impl CatalogStore {
    /// A store over a given I/O seam (tests script it; production is [`LiveCatalogIo`]).
    pub fn with_io(io: Arc<dyn CatalogIo>) -> Self {
        Self {
            hex: None,
            load: Load::Loading,
            recent: Vec::new(),
            io,
            auth: None,
            reopen: None,
            req: 0,
            owed: false,
            retry: 0,
            mailbox: Arc::new(Mailbox::default()),
            related: RelatedRead::Idle,
            related_req: 0,
            ledger: Default::default(),
            related_mailbox: Arc::new(Mailbox::default()),
            jobs: Vec::new(),
            notice_gen: AtomicU32::new(0),
            notice_dirty: AtomicBool::new(false),
        }
    }

    pub fn gen(&self) -> u32 {
        self.notice_gen.load(Ordering::Relaxed)
    }

    pub fn take_notice(&self) -> Option<u32> {
        self.notice_dirty.swap(false, Ordering::Relaxed).then(|| self.gen())
    }

    /// Raise a notice (a landing changed `load`).
    pub fn bump(&self) {
        self.notice_dirty.store(true, Ordering::Relaxed);
        self.notice_gen.fetch_add(1, Ordering::Relaxed);
    }

    /// The page mounted (or was read again: `Bridge::catalog_reread`) for the title `hex`: take the
    /// identity from `input` (what the Bridge read for this call) if the held one is not the seated
    /// profile's, and read the record, unless a record for `hex` was loaded under that identity (the
    /// title held or one of the last [`MAX_RECENT_RECORDS`] before it): that is shown and nothing is
    /// asked. Every read is a fresh
    /// request, so an older one still in flight lands into nothing. It does NOT start the read it
    /// emitted: the caller takes the job with [`CatalogStore::take_jobs`] and hands it to a runner
    /// in the same turn (the production caller is `Bridge::catalog_open`).
    pub fn open(&mut self, hex: [u8; 12], input: &WatchlistInput) {
        if self.auth.as_ref().is_none_or(|a| !a.is_current(input.profile())) {
            // Every record held was read as another identity (or none): none is shown again.
            self.auth = input.auth().cloned();
            self.recent.clear();
            self.load = Load::Loading;
        }
        // The title held keeps its loaded record, so opening it again (BACK to its page, whether the
        // page under was kept or mounted afresh) or any earlier one asks nothing.
        if let Some(was) = self.hex {
            if let Load::Loaded(record) = std::mem::replace(&mut self.load, Load::Loading) {
                let related = match &self.related {
                    RelatedRead::Settled { owed, servers } => Some((*owed, servers.clone())),
                    RelatedRead::Idle | RelatedRead::Asked { .. } | RelatedRead::Owed { .. } | RelatedRead::Landed { .. } => None,
                };
                self.recent.retain(|(h, _, _)| *h != was);
                self.recent.push((was, record, related));
            }
        }
        let held = self.recent.iter().position(|(h, _, _)| *h == hex).map(|i| self.recent.remove(i));
        let excess = self.recent.len().saturating_sub(MAX_RECENT_RECORDS);
        self.recent.drain(..excess);
        self.reopen = None;
        self.hex = Some(hex);
        self.req = self.req.wrapping_add(1);
        self.retry = 0;
        self.load = Load::Loading;
        // A fresh mailbox: a retired request's landing never reaches the new one. A job not yet
        // taken to a runner belonged to the retired request and goes with it.
        self.mailbox = Arc::new(Mailbox::default());
        self.jobs.clear();
        self.forget_related();
        if let Some((_, record, related)) = held {
            // Loaded under this identity (a new identity cleared them all above): shown, not asked.
            // Its Related shelves are on it, and so is how their read settled: the host asks them
            // again only when that read is owed or the servers moved (`Self::related_wanted`).
            self.owed = false;
            self.load = Load::Loaded(record);
            if let Some((owed, servers)) = related {
                self.related = RelatedRead::Settled { owed, servers };
            }
        } else if self.auth.is_some() {
            self.start();
        } else {
            // No account credential: nothing can be asked.
            self.owed = false;
            self.load = Load::Unreachable;
        }
        self.bump();
    }

    /// Sign-out or profile switch: forget the title, the identity and any request in flight. A job
    /// not yet taken to a runner is dropped with it, credential and all.
    pub fn reset(&mut self) {
        self.hex = None;
        self.auth = None;
        self.recent.clear();
        self.reopen = None;
        self.req = self.req.wrapping_add(1);
        self.owed = false;
        self.load = Load::Loading;
        self.mailbox = Arc::new(Mailbox::default());
        self.jobs.clear();
        self.forget_related();
        self.bump();
    }

    /// The related read of the open title is forgotten (a new title, a reset): a landing still owed
    /// to it lands into a mailbox nobody pumps.
    fn forget_related(&mut self) {
        self.related = RelatedRead::Idle;
        self.related_req = self.related_req.wrapping_add(1);
        self.related_mailbox = Arc::new(Mailbox::default());
    }

    /// **Read the open title's Related shelves**, matched against the servers `servers` holds (the
    /// Watchlist's snapshot of the roster, which says which are reachable and in what order a copy is
    /// opened). The host calls it right after [`Self::open`] (`Bridge::catalog_open`) and when a
    /// failed read is owed again; it does NOT start the job it emitted. A title with no identity to
    /// ask as asks nothing, as its record read does.
    pub fn read_related(&mut self, servers: Snapshot) {
        let (Some(hex), Some(auth)) = (self.hex, self.auth.clone()) else {
            self.related = RelatedRead::Idle;
            return;
        };
        self.forget_related();
        self.jobs.retain(|j| !matches!(j, StoreJob::CatalogRelated(..)));
        self.ask_related(CatalogRelatedReq { auth, hex, servers });
    }

    fn ask_related(&mut self, ask: CatalogRelatedReq) {
        let port = CatalogRelatedPort { mailbox: Arc::clone(&self.related_mailbox), io: Arc::clone(&self.io) };
        let addr = catalog_addr(self.related_req);
        self.jobs.push(StoreJob::CatalogRelated(Job { addr, req: ask.clone() }, port));
        self.related = RelatedRead::Asked { ask, stamp: self.ledger.stamp() };
    }

    /// Join the owner's view-state publish order (`Stores::view_ledger`).
    pub(crate) fn share_ledger(&mut self, ledger: &crate::viewledger::ViewLedger) {
        self.ledger = ledger.clone();
    }

    /// Does the open title's related read owe a re-read (it failed, or was only part answered)?
    pub fn related_owed(&self) -> bool {
        matches!(self.related, RelatedRead::Settled { owed: true, .. })
    }

    /// Does the open title owe its Related shelves a read: none was made for it (a fresh open, or a
    /// title held since before its read settled), or the one made is owed again or matched against
    /// servers that moved since ([`Self::related_owed`], [`Self::related_stale`])? A read still out is
    /// not: it is answered anyway. What the host asks before [`Self::read_related`] on an open and a
    /// re-read of the page, so BACK onto a title whose shelves are in asks nothing.
    pub fn related_wanted(&self, now: &Snapshot) -> bool {
        matches!(self.related, RelatedRead::Idle) || self.related_owed() || self.related_stale(now)
    }

    /// Did the servers move since the open title's related read matched its titles against them
    /// (`now` is the Watchlist's snapshot as the host reads it now: a server that became reachable, or
    /// one that went away, or a new copy order)? Then the page's re-read matches again. A read still
    /// out, or none, is not stale: it is answered or asked anyway.
    pub fn related_stale(&self, now: &Snapshot) -> bool {
        match &self.related {
            RelatedRead::Settled { servers, .. } => servers.reach != now.reach,
            RelatedRead::Idle | RelatedRead::Asked { .. } | RelatedRead::Owed { .. } | RelatedRead::Landed { .. } => false,
        }
    }

    /// Is the open title's related read still to reach its page (out, owed a retry, or landed before
    /// the record)? A restore onto its shelves waits for it (`CatalogView::related_pending`).
    fn related_pending(&self) -> bool {
        match self.related {
            RelatedRead::Asked { .. } | RelatedRead::Owed { .. } | RelatedRead::Landed { .. } => true,
            RelatedRead::Idle | RelatedRead::Settled { .. } => false,
        }
    }

    /// Put an answer that landed before the record on it, now that it is in. Every watch change
    /// published since the read was asked is made again on its rows first (`ViewLedger::patch`), so a
    /// press the server had not taken when it answered stands. Returns whether it did.
    fn fold_related(&mut self) -> bool {
        if !matches!(self.related, RelatedRead::Landed { .. }) || !matches!(self.load, Load::Loaded(_)) {
            return false;
        }
        let RelatedRead::Landed { answer, stamp, servers } = std::mem::replace(&mut self.related, RelatedRead::Idle) else {
            return false;
        };
        let RelatedAnswer { mut rows, complete } = *answer;
        let members = rows.collection.iter_mut().flat_map(|c| c.members.iter_mut());
        self.ledger.patch(stamp, rows.related.iter_mut().chain(members));
        if let Load::Loaded(record) = &mut self.load {
            record.set_related(rows);
        }
        self.related = RelatedRead::Settled { owed: !complete, servers };
        true
    }

    /// The related job's retry and landing, in the frame pass. A landing for another request is
    /// dropped, and so is one for a profile that is gone (the record's own landing re-opens the title,
    /// which asks again). Returns whether the page changed.
    fn pump_related(&mut self, profile: &CurrentProfile) -> bool {
        if let RelatedRead::Owed { wait, ask } = &mut self.related {
            if *wait > 1 {
                *wait -= 1;
            } else {
                let ask = ask.clone();
                self.ask_related(ask);
            }
        }
        let mut changed = false;
        for landing in self.related_mailbox.take_all() {
            if landing.req != self.related_req {
                continue;
            }
            let RelatedRead::Asked { ask, stamp } = &self.related else { continue };
            let stamp = *stamp;
            let Some(rows) = landing.outcome else {
                // Nothing was asked and nothing is shown: owe the request, wait out the ladder.
                self.related = RelatedRead::Owed { wait: RETRY_FRAMES, ask: ask.clone() };
                continue;
            };
            if !ask.auth.is_current(profile) {
                continue;
            }
            let servers = ask.servers.clone();
            self.related = match rows {
                Some(answer) => RelatedRead::Landed { answer: Box::new(answer), stamp, servers },
                None => RelatedRead::Settled { owed: true, servers },
            };
            changed |= self.fold_related();
        }
        changed
    }

    /// A watch change (a press, a stop, a read-back) on the open title's page and the pages held for
    /// BACK: the server cards of their Related shelves it covers wear their new state, as a server
    /// page's do (`metadata::patch_shelf_tiles`). Returns whether one changed; a change raises the notice.
    pub fn apply_edit(&mut self, at: &crate::viewstate::ViewAt, edit: crate::viewstate::ViewEdit) -> bool {
        // A catalog card has no watch state: a change that names no server is about none of them.
        if !at.sid.is_set() {
            return false;
        }
        // The open title's page, and every title held for BACK (`recent`): a held page is shown again
        // as it is held, so a change made while it was under another one must already be on it.
        let open = match &mut self.load {
            Load::Loaded(record) => Some(&mut record.detail),
            Load::Loading | Load::NotFound | Load::Unreachable => None,
        };
        let held = self.recent.iter_mut().map(|(_, record, _)| &mut record.detail);
        let mut changed = false;
        for detail in open.into_iter().chain(held) {
            changed |= crate::metadata::patch_shelf_tiles(detail, at, edit);
        }
        if changed {
            self.bump();
        }
        changed
    }

    /// The server cards the page of the title `hex` holds, for a read-back: its Related shelves' cards a
    /// server holds, while `hex` is the open title or one held for BACK (a page under another one, whose
    /// cards are read back like any covered page's). A catalog card names no server and is owed nothing.
    pub fn held_keys(&self, hex: &[u8; 12]) -> super::HeldKeys {
        let mut keys = super::HeldKeys::new();
        let open = match (&self.load, self.hex.as_ref() == Some(hex)) {
            (Load::Loaded(record), true) => Some(record),
            _ => None,
        };
        let held = self.recent.iter().find(|(h, _, _)| h == hex).map(|(_, record, _)| record);
        if let Some(record) = open.or(held) {
            for tile in crate::metadata::shelf_tiles(&record.detail).filter(|t| t.sid.is_set()) {
                super::push_held(&mut keys, tile.sid, &tile.rk);
            }
        }
        keys
    }

    /// Emit the job that reads the open title as the identity `open` took from its input.
    fn start(&mut self) {
        let (Some(hex), Some(auth)) = (self.hex, self.auth.clone()) else {
            self.owed = false;
            return;
        };
        self.jobs.push(StoreJob::Catalog(
            Job { addr: catalog_addr(self.req), req: CatalogReq { auth, hex } },
            self.catalog_port(),
        ));
        self.owed = false;
    }

    /// Take the jobs the step has emitted since the last take, in order. The caller OWES each one
    /// to a runner: a job dropped here is a read whose answer never comes.
    #[must_use]
    pub fn take_jobs(&mut self) -> Vec<StoreJob> {
        std::mem::take(&mut self.jobs)
    }

    /// The title a pass found owed a read under a new profile, taken once. The caller opens it again
    /// ([`CatalogStore::open`]) with the input it reads then; a title left owed would show `Loading` for ever.
    #[must_use]
    pub fn take_reopen(&mut self) -> Option<[u8; 12]> {
        self.reopen.take()
    }

    /// Does the outbox hold a job nobody has taken yet?
    pub fn has_jobs(&self) -> bool {
        !self.jobs.is_empty()
    }

    /// The port that lands an answer into THIS store's current mailbox: what a job emitted now
    /// carries (`assert_fx!` compares it by mailbox identity).
    pub fn catalog_port(&self) -> CatalogPort {
        CatalogPort { mailbox: Arc::clone(&self.mailbox), io: Arc::clone(&self.io) }
    }

    /// Frame pass: ask again for a request the runner refused, then take the job's landing.
    /// Returns whether `load` changed. `profile` is the one the Bridge read for this frame
    /// (`Bridge::seated_profile`). A landing for a profile that is no longer seated is dropped and
    /// the page is owed a read under the new identity ([`Self::take_reopen`]): the pass captures
    /// nothing, so the caller that stepped it opens the title again in the same call. Like
    /// [`CatalogStore::open`], it does NOT start the job it emitted (a retry): the production caller is
    /// `Bridge::catalog_pump`, which drains in the same call.
    pub fn pump(&mut self, profile: &CurrentProfile) -> bool {
        if self.owed {
            self.retry += 1;
            if self.retry >= RETRY_FRAMES {
                self.retry = 0;
                self.start();
            }
        }
        let mut changed = false;
        for landing in self.mailbox.take_all() {
            if landing.req != self.req {
                continue;
            }
            let load = match landing.outcome {
                Outcome::Read(load) => load,
                Outcome::NotStarted => {
                    // Nothing was asked and nothing is shown: owe the request, wait out the ladder.
                    self.owed = true;
                    self.retry = 0;
                    continue;
                }
            };
            if self.auth.as_ref().is_some_and(|a| !a.is_current(profile)) {
                self.auth = None;
                self.reopen = self.hex;
                return true;
            }
            self.load = load;
            self.fold_related();
            changed = true;
        }
        changed |= self.pump_related(profile);
        if changed {
            self.bump();
        }
        changed
    }

    /// The status line the open title wears: what its tile on the Watchlist says (a match landing
    /// while the page is open moves it), else `None` and the record's own date rule stands.
    pub fn tile_status(&self, watchlist: &WatchlistStore) -> Option<crate::catalog::CatalogStatus> {
        let hex = self.hex?;
        watchlist.view().tile_state_of(&hex).map(crate::catalog::CatalogStatus::of_tile)
    }

    /// The Detail page's read of this store and the Watchlist's, for one frame
    /// ([`crate::catalog::CatalogView`]).
    pub fn view<'a>(&'a self, watchlist: &WatchlistStore) -> crate::catalog::CatalogView<'a> {
        crate::catalog::CatalogView {
            hex: self.hex,
            load: &self.load,
            tile: self.tile_status(watchlist),
            membership: self.membership(watchlist),
            art_server: watchlist.view().art_server(),
            related_pending: self.related_pending(),
        }
    }

    /// The page of `hex` with `record` landed, as a test puts it.
    #[cfg(any(test, feature = "test-support"))]
    pub fn install_for_test(&mut self, hex: [u8; 12], record: crate::catalog::CatalogRecord) {
        self.hex = Some(hex);
        self.load = Load::Loaded(Box::new(record));
    }

    /// Is the open title on the signed-in profile's Watchlist? Read from the watchlist store,
    /// intents in flight counted (a press flips at once, a failed write reverts). `Unknown` while
    /// the list has not been read (or plex.tv could not be reached): the page then wears the Add
    /// face, since the PUT is idempotent.
    pub fn membership(&self, watchlist: &WatchlistStore) -> Membership {
        let Some(hex) = self.hex else { return Membership::Unknown };
        let view = watchlist.view();
        if view.is_member(&hex) {
            Membership::On
        } else if view.status() == Status::Ready {
            Membership::Off
        } else {
            Membership::Unknown
        }
    }
}
