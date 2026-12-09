# The Open Watch Party session: what a host must do

`plx_owp::party::Party` is one participant's watch party, sans-IO: it implements SDK.md §3–§15 of
[Open Watch Party](https://github.com/edde746/openwatchparty) and decides; the host owns the sockets, the
list fetch, the player and the resolver, and does what the effects say. This document is the contract
between the two. The crate's layer is in [module-layers.md](module-layers.md).

A host builds it with `Party::checked`, which refuses a `name` or `client` that fails SDK.md §7.1 with
`invalid_message`. `Party::new` skips those checks; a name the send checks refuse then fails `create` and
`join` with `invalid_message`.

## Relays

`Relays` is the relay list and its refresh schedule (SDK.md §3). The host keeps one, built with
`Relays::public()` or `Relays::at(base_url)`, and every party uses it: `Party::step(&relays, input, effects)`
hands the party the list as it is at that step, so `create` and routing always see the last refresh, whoever
asked for it. `list()` and `relay_for(code)` read it without waiting.

| Input | When the host sends it |
|---|---|
| `Refresh { now_ms, call }` | `refresh()` (SDK.md §16.3), or a party's `Refresh`, with an ID the host picks. |
| `RefreshIfDue { now_ms }` | A party's `RefreshIfDue`. |
| `Got { now_ms, get, body }` | The list fetch answered, or failed (`None`). |
| `Wake { now_ms }` | `Relays::next_wake_ms()` has come. |

| Effect | What the host does |
|---|---|
| `Get { get, url }`, `AbortGet { get }` | Fetch the public relay list under SDK.md §3.4, and abandon it. |
| `Done { call, valid }` | Complete refresh `call`: whether a valid list came back. |

`Relays::at` never fetches: its `Refresh` is done at once with `valid` true. A background refresh starts only
when the last success is a day old or there is none, and never while one runs.

## Inputs

Every `PartyInput` carries `at: Moment`: the local monotonic time in ms, and the attached adapter's reads
(position, paused, buffering, duration, first frame shown, seek accuracy), or `None` when no adapter is
attached. The reads ride on every input, so a step or a status always sees the player as it is.

| Input | When the host sends it |
|---|---|
| `Call { call, request }` | An API call (SDK.md §16.2), with an ID the host picks. |
| `Net { conn, event }` | `Opened`, `OpenFailed`, `Text` or `Closed(code)` on a connection the session opened. A `Closed` before `Opened` counts as `OpenFailed` (SDK.md §7.1). |
| `Refreshed { refresh }` | The `Refresh` the party asked for is done, valid or not. |
| `CommandDone { cmd, result }` | An adapter command finished, or threw: `Err(HostError)` with what it threw. |
| `Resolved { search, answer }` | The resolver's candidates, or `Err(HostError)` with what it threw. |
| `Probed { probe, duration_ms }` | A probe returned a duration, or nothing or a throw (`None`). |
| `Drawn { u }` | The answer to `Draw`: a number in [0, 1). |
| `Wake` | `next_wake_ms()` has come. |

## Effects

| Effect | What the host does |
|---|---|
| `Open { conn, url }`, `Send { conn, text }`, `Close { conn, code }` | Open, write to and close a WebSocket. |
| `Refresh { refresh }` | Send `Relays` a `Refresh`, and the party `Refreshed` when it is done (SDK.md §4.2). |
| `RefreshIfDue` | Send `Relays` a `RefreshIfDue` (SDK.md §3.3, on `joined`). |
| `Command { cmd, player, action }` | Call the adapter: play, pause, seek or set the rate. One per adapter at a time. |
| `Resolve`, `CancelResolve`, `Probe`, `CancelProbe` | Run and cancel the resolver and a candidate's probe. |
| `Done { call, outcome }` | Complete call `call`. |
| `Event(..)` | Tell the app (SDK.md §15). |
| `Draw` | Draw a random number and send `Drawn`. |

`state()` is the published state after the last input, `room_position_ms(now)` the room's position, and
`room_running(now)` whether its timeline is running.
`state().room` and an `Action`'s `room` hold only the room fields of SDK.md §16.6, with each participant and
its match cut the same way: no `type`, `media`, `action` or unknown member.

The host's errors cross unchanged (SDK.md §9.2, §15): `ResolveFailed` carries `ResolveError::Threw` with the
`HostError` of `Resolved`, or `ResolveError::TimedOut` after the resolve timeout, and `PlayBlocked` carries the
`HostError` of the refused `play`.

## IDs and cancellation

- The host names the calls. Every call gets exactly one `Done`. `close` and `detachPlayer` complete once no
  released adapter has a command running or queued (SDK.md §11.2).
- The session names connections, refreshes, commands, searches and probes, from one counter: an ID is never
  reused. `Relays` names its fetches from a counter of its own.
- Every cancellation is an effect: `Close`, `CancelResolve` or `CancelProbe`, and `AbortGet` from `Relays`. A
  refresh is not cancelled, since other parties may wait on the same list. An input that names an ID no longer
  live is ignored, a late `Refreshed` too.
- The session closes every connection it gives up, also one still opening. One the host reported closed or
  failed gets no `Close`.
- A connection that already sent `create`, `join` or `resume` outlives a cancel. A `joined` answer gets
  `leave` and a close, and an `error` answer only a close. Without an answer it closes at its 10 s answer
  timeout.
- A resume answered with `joined` keeps the relay's `room`, `error` and `closed` messages until its first
  clock sample, and replays them once it switches (SDK.md §14), until one of them ends the party. It keeps at most `MAX_RESUME_BUFFER`, 256:
  one more fails that attempt, which closes its connection and schedules the next one.

## Time

- Deadlines are absolute local times, kept in the session and in `Relays`. Each has its own
  `next_wake_ms()`, the earliest of its deadlines.
- A `Wake` fires the earliest deadline due at its `now_ms`, one per `Wake`. Deadlines due at the same time
  fire in the order they were set.
- A host that is late calls `Wake` until `next_wake_ms()` is after now. Each of those calls fires a deadline,
  so a `Wake` that is due always makes progress, and one before any deadline is due changes nothing.
- Other inputs never fire a deadline.
- A `now_ms` earlier than the last input's counts as the last one: the session's time never goes back.
- A deadline keeps its whole delay, also past 2147483647 ms. A host whose timers can't wait that long wakes
  early, and that `Wake` does nothing.
- After `close` the host keeps sending `Wake` until `next_wake_ms()` is `None`. A connection that outlives the
  cancel closes on one of those. A list fetch in flight is abandoned on a `Relays` `Wake`.

## Randomness

The reconnect backoff's `u` (SDK.md §14) is the only random number. The session asks for it with `Draw` and
waits for `Drawn`.

## How it is checked

- `party.json`, the 145 traces of OWP's conformance vectors, runs in `party_trace.rs`. It plays the relay, the
  network, the adapters, the resolver and the fetch in virtual time, with one `Relays` per trace.
- Tests of its own pin what the traces leave open: the order of deadlines due together, the ping schedule, a
  timer past 2^31 ms, the fetch's 5 s, a computed position past 2^53, the time rules above, the close of
  a connection given up before it opens, a connection that closes before it opens, the role taken from
  the first entry with the own peer ID (SDK.md §8), the published room's fields, the resume buffer and its
  bound, a second party using the list another party refreshed, the background refresh's schedule, and the
  host's errors carried by `ResolveFailed` and `PlayBlocked`.
- The fuzz target `owp_party` feeds calls and answers, some with dead IDs, to a party and its `Relays`. It
  checks for no panic, one `Done` per call and per refresh, every `Open` closed, one command per lane, no
  effect on a dead ID, and no deadline left in either once `close` has run and every open effect has its
  answer.

## The application's host

The application drives one `Party` and its `Relays` from `app/watch_party.rs`, owned by `RuntimeOwners` and
lent to the `Bridge` like the other owners. `app/adapters/watch_party.rs` holds the resources: one off-frame
thread per connection running `plx_net::ws`, one per list fetch running `plx_net::net::strict_get` (SDK.md
§3.4), and `/dev/urandom` for `Draw`.

- The loop pumps it once per iteration (`Bridge::watch_party_pump`, beside the delete poll): the threads'
  arrivals become `Net` and `Got` inputs, then `Wake` goes to the party and to `Relays` until neither has a
  deadline due. A thread that posts wakes the loop (`present::wake_from_worker`).
- `now_ms` is the loop's frame tick, carried past the u32 wrap; a tick that goes back counts as no time.
- A party is replaced only once it has closed every connection and has no deadline left; `start` refuses with
  `already_in_room` before that. Connections and list fetches are keyed by the party's generation as well as
  their ID, so a late answer from a replaced party's thread cannot answer for the new party's of the same ID.
- `Close` only queues the close frame with the party's code; the thread's cancel flag is never raised for it,
  since a raised flag sends 1001 instead. The flag is raised only when the app exits with a connection still
  open after `EXIT_WAIT_MS` (1 s), once the exit's `Close` has run.
- A relay's `wss://` is verified against the device store, and retried once against `pkg/le-roots.pem` when the
  store lacks the issuer, as a `*.plex.direct` request is (`connect_only::open`): the public relays chain to an
  ISRG root an older device store may not carry. The list fetch to `openwatch.party` uses the device store only.
- The party runs with a resolver (`app/watch_party_media.rs`), and a player attaches when one is on screen
  (`app/watch_party_player.rs`). The sections below say how.

Until the interface lands, a developer build reaches it through two triggers. `/tmp/plxnative-owprelay` holds a
relay base, such as `http://192.168.1.5:8080`, and `/tmp/plxnative-owp` one command: `create`, `join <code>`,
`leave`, `watch`, `accept` or `decline`. The command runs once a profile is seated, then its file is removed; without `owprelay` it is refused,
so a developer build never reaches the public relays. `create` and `join` start a new party with the current
relay base and profile, so they get `already_in_room` until the last room has closed; `leave`, `accept` and
`decline` go to the current party and start none. `watch` opens the party's chosen copy through the
`plxnative-play` path, at the room position when the room clock is known. The log carries `watchparty:` lines for every outcome, event and state. A local
relay for a television on the LAN:

```sh
docker run --rm -p 8080:8080 ghcr.io/edde746/owp-relay@sha256:bd6fa02210a04c82ab0cf173958cecb501403d25821ecedad5d33febf321e00b \
  -addr 0.0.0.0:8080 -admin-addr=
```

A second participant is OWP's `owp-peer` (`conformance/peer/` in that repository, Node 22.18 or later):
`node conformance/peer/owp-peer.js --relay http://<host>:8080 --name Bob join <code> stay`.

The SDK.md §17 scenarios run against such a relay as ignored tests in `app/watch_party_scenarios_tests.rs`:
`OWP_RELAY=http://127.0.0.1:<port>` for 1, 2 and 3, and for 4 also `OWP_PROXY` and `OWP_PROXY_CONTROL`, a
`tools/netloss-proxy.py` in front of the same relay. Scenarios 1, 3 and 4 need no player; scenario 2 gives both
runtimes a fixture library (`WatchPartyAdapter::live_with_shelf`) and a player that follows commands at once.

## The resolver

`Resolve` runs off the frame against a `ClientKeys` snapshot taken on the frame, as *Also available* does:

1. `app.plezy`, when its server is one this profile reaches, with its shared version first (SDK.md §9.7).
2. `plx_plex`'s `find_title_copies` on every server of the profile: the `plex://` guid and the legacy agent
   prefixes the IDs imply, then `/hubs/search` by title verified by ID, then the folded title with a year at
   most one apart; an episode through every copy of its show, by season and episode number.
3. Each playable version is a candidate, referenced `machine:ratingKey:mediaId`, with its length, total size
   and one-part file name. A candidate without a length asks for a probe, which reads the item again.

No candidate while a server did not answer is an error, not "absent". IDs from a received descriptor are
checked (`CatalogIds::from_untrusted`) before they reach a request.

## The host's descriptor

As host, each file the player opens in a room is read off the frame (`describe_playing`, the item and its
show with `includeGuids=1`) and shared with `setMedia` at the player's position. The next file in the same
player (auto-advance, Up Next, Previous, Next) gets a new `setMedia`; leaving the player sends `clearMedia`;
a file that fails to open only detaches. A guest made host keeps the room's media: its attached copy becomes
the shared file, a file on screen at that moment is not shared, and the next file it opens is. `app.plezy` is
read, never written.

## The player

`WatchParty::pump_with` reads the player each iteration (`LivePlayer`, from the session, the adapter and
whether the player page is up):

- It attaches when the file on screen is the copy of `state.choice`, or the host's shared file, and detaches
  when that file closes or the room ends; the end of the room also forgets the shared file. Live TV,
  previews and music never attach.
- A room command runs through the player's own doors (the transport pause, `request_seek`,
  `set_play_rate`), never through the keys. `CommandTracker` answers `CommandDone` when the reads confirm it,
  or after 10 s (`COMMAND_LIMIT_MS`, as Plezy's `landingTimeout`): a seek and a speed change are full
  reloads, 1.6 to 2.3 s on a webOS 7 set. Until a reload shows its picture the reads say no first frame is
  shown, so the SDK reports the player loading, not buffering, and the room does not stall for a reload
  (SDK.md §16: `firstFrameShown` may stay false while the app's start-up work runs). A stall with the
  picture up is still buffering.
- A seek is timed from the command to the reads that confirm it. A seek the SDK runs while the room's
  timeline is running, once the viewer's offset no longer holds this player before its file's start, aims
  ahead by the last landing time at the room's speed, less the SDK's 250 ms seek lead, and never past the
  end margin: the room moves on while this player reloads. The viewer's own seek, known by its position
  also when it waits behind another command, and any seek while the room is paused or waiting, lands where
  it was asked, since the room waits there (SPEC.md §7.8). A seek closed by the 10 s limit or by a detach
  is not a landing time.
- The player attaches without rate control (`canSetRate` false), so the SDK follows drift by seeking alone,
  past 1 s (SDK.md §11.2), and never nudges the speed: a speed change here is a reload, and the playback offers
  only the 0.25 steps of `PLAY_RATES`. The runtime sets the room's speed on the player itself when it changes,
  never while a command runs, rounded to the nearest one the playback offers; one that rounds to the current
  speed changes nothing. While the room plays, the speed reload goes straight to the room's position, led
  by the last speed reload's own landing time, so the change costs one reload. Speed reloads are timed
  apart from seeks: one restarts the stream, and on a webOS 7 set it took about 2.6 s where a seek of the
  same playback took 0.6 s. Until one is timed, the seek's time leads it. A viewer's speed
  pick reaches the room only when this playback offers that speed on the Feed backend; otherwise it changes
  nothing.
- With a player attached, the viewer's PLAY, PAUSE, scrub, chapters, Skip Intro and speed ask the room
  (`WatchParty::route`); a refusal leaves the player as it is.

## A guest's rules

A guest's auto-advance, Up Next and Previous/Next are off. Skip Intro and AutoSkip seek through the room only
when the guest may control it, and are off otherwise.

## Background, return and profile

Going to the background detaches the player, and nothing attaches again while the app is away. On the return,
when a player was attached, `ForegroundLifecycle` gets `Rejoin` with the room position plus the viewer's
offset: the parked session resumes there, paused, with no five-second rewind and no second reload. A profile
switch, a sign-out, a sign-in and the erasure of local data leave the room; a server switch does not.

## What the log says

The resolver's, the probe's and the descriptor's `watchparty:` lines carry the request ID, counts, the route
(`via app.plezy`, `via guid`, `via title`) and how many servers did not answer, never a title, an ID, a file
name or a reference. A test checks it.

## Registration

`Party` is registered in `ci/machines.ini`, with three child machines: `Link` (one connection), `Lane` (one
adapter's commands) and `Matching` (the resolve, probe and cancellation lifecycle of SDK.md §9). `Party`
decides when matching starts and applies its result to the player. `Relays` is registered on its own.
`CommandTracker` (`app/watch_party_tracker.rs`) is registered for the application's one room command in
flight per player. Each machine's `transition` does every write.
