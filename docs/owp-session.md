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

`state()` is the published state after the last input, and `room_position_ms(now)` the room's position.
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
- `Command`, `Resolve` and `Probe` cannot occur yet: no player is attached and the party runs with
  `resolver: false`. If one did, it is answered as failed, never left waiting: `Command` and `Resolve` with an
  error, `Probe` with no duration.

Until the interface lands, a developer build reaches it through two triggers. `/tmp/plxnative-owprelay` holds a
relay base, such as `http://192.168.1.5:8080`, and `/tmp/plxnative-owp` one command: `create`, `join <code>` or
`leave`. The command runs once a profile is seated, then its file is removed; without `owprelay` it is refused,
so a developer build never reaches the public relays. `create` and `join` start a new party with the current
relay base and profile, so they get `already_in_room` until the last room has closed; `leave` goes to the
current party and starts none. The log carries `watchparty:` lines for every outcome, event and state. A local
relay for a television on the LAN:

```sh
docker run --rm -p 8080:8080 ghcr.io/edde746/owp-relay@sha256:bd6fa02210a04c82ab0cf173958cecb501403d25821ecedad5d33febf321e00b \
  -addr 0.0.0.0:8080 -admin-addr=
```

A second participant is OWP's `owp-peer` (`conformance/peer/` in that repository, Node 22.18 or later):
`node conformance/peer/owp-peer.js --relay http://<host>:8080 --name Bob join <code> stay`.

The SDK.md §17 scenarios that need no player run against such a relay as ignored tests in
`app/watch_party_scenarios_tests.rs`: `OWP_RELAY=http://127.0.0.1:<port>` for 1 and 3, and for 4 also
`OWP_PROXY` and `OWP_PROXY_CONTROL`, a `tools/netloss-proxy.py` in front of the same relay.

## Registration

`Party` is registered in `ci/machines.ini`, with three child machines: `Link` (one connection), `Lane` (one
adapter's commands) and `Matching` (the resolve, probe and cancellation lifecycle of SDK.md §9). `Party`
decides when matching starts and applies its result to the player. `Relays` is registered on its own. Each
machine's `transition` does every write.
