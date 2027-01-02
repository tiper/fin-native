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

Besides the page, a developer build reaches it through two triggers. `/tmp/plxnative-owprelay` holds a
relay base, such as `http://192.168.1.5:8080`, and `/tmp/plxnative-owp` one command: `create`, `join <code>`,
`leave`, `accept` or `decline`. The command runs once the stored session is read and signed in, then its file is removed; without `owprelay` it is refused,
so a developer build never reaches the public relays. `create` and `join` start a new party with the current
relay base and profile, so they get `already_in_room` until the last room has closed; `leave`, `accept` and
`decline` go to the current party and start none. The page's Watch with the room
(`LoopReq::WatchWithRoom`, `app/watch_party_ui.rs::watch_with_room`) opens the party's chosen copy, its version
included (`MenuPlayAwait::with_version`), at the room position when the room clock is known. The log carries `watchparty:` lines for every outcome, event and state. A local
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
   and one-part file name. A candidate without a length asks for a probe, which reads the item again. The
   resolution also names each version's part ids (`Resolution::parts`), which tell the player's file apart
   from another version of the same item.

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

- It attaches when the file on screen is the copy of `state.choice`, its version included, or the host's
  shared file, and detaches when that file closes or the room ends; the end of the room also forgets the
  shared file. Another version of the chosen item is neither attached nor taken for the choice (SDK.md §10.2:
  the attached ref is the open file's). A reference the last resolution did not name, such as the host's own,
  is matched by server and ratingKey. Live TV, previews and music never attach.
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
  it was asked, since the room waits there (SPEC.md §7.8). A seek closed by the 10 s limit, by a detach or
  by the player giving up on it is not a landing time.
- A seek lands on the keyframe before the asked position, so the reads declare a seek accuracy (SDK.md
  §11.2): the widest miss between an asked and a landed position on the attached file, up to 15 s
  (`SEEK_ACCURACY_LIMIT_MS`), and 0 again on the next file. It raises the SDK's seek thresholds, 500 ms in a
  held room and 1 s in a running one, so a keyframe 4 s short is not sought again every 2 s, and a held
  player that far off does not report `loading` and keep the room's play waiting. The miss is read at the
  first position with the landed picture shown (`first_frame_shown`), since a reload can read its asked
  position until then; the log says `seek N off by K ms` after `seek N landed in M ms`. The first seek of a
  file lands unmeasured; a seek closed by the 10 s limit, or followed by another seek or a detach before
  its picture shows, is not measured. Nor is one the player gives up on (`abandon_seek`, counted in
  `PlayerReadout::seeks_abandoned`), such as a refused transcode rebuild: the old picture comes back, so it
  is no landing, and the SDK seeks again.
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

A guest opens the room's choice once per epoch (SDK.md §16.7): when `state.choice` takes a reference the epoch has
not opened, the loop runs Watch with the room (`watch_with_room`) in place of whatever the guest is watching. A
player already on that copy is not opened again, a reconnect in the same epoch opens nothing, and a choice whose
copy fails to open is spent all the same, so it is not asked for again; the page's Watch with the room stays for a
guest who left the player. Nothing opens while the app is away; the return opens a choice made meanwhile. A new
epoch without media (`clearMedia`) closes the player when it is on the room's choice of the epoch before, opened
by the loop or already playing (`exit_player`); a copy the loop opened that is still loading closes when it shows,
unless another file shows first. The empty choice of a new epoch with media, such as the host's next
episode, closes nothing, and the new copy opens once it is chosen. The host never opens the room's choice.
`RoomFollow` (`app/watch_party_follow.rs`) keeps the epoch and its choice, and is stepped at the end of every
pump, after the arrivals, so the copy it opens is the choice the loop reads.

A guest's auto-advance, Up Next and Previous/Next are off, and the HUD does not offer them. Skip Intro and
AutoSkip seek through the room only when the guest may control it, and are off otherwise, on the HUD too. One
answer from the seat (`playback::room_allows`) gives both the refusals and the HUD's `RoomAllows`, which
`Controls::now` and `slot_with_preferences` take.

## Background, return and profile

Going to the background detaches the player, and nothing attaches again while the app is away. On the return,
when a player was attached, `ForegroundLifecycle` gets `Rejoin` with the room position plus the viewer's
offset: the parked session resumes there, paused, with no five-second rewind and no second reload. A room that
ends while the app is away, or before the parked session attaches again, sets the view's `gone` until the next
request. `WatchPartyReq::Rejoin` then joins the room's own code with `create`, so a room made again carries the
code the others know. The view's `attached` says the room's playback is this player. A profile
switch, a sign-out, a sign-in and the erasure of local data leave the room; a server switch does not.

## The interface

The screens never read a `PartyState`. `app/watch_party_view.rs` turns it into the typed view of
`plx_appkit::watch_party`, the only code that reads the room JSON: the phase, the code as `K7M-Q2X`, the
viewer's seat and the room's rules, the people in join order with a status each, the room's media, where the
viewer stands with it (`Here`) and the room's clock. A status follows a participant's connection, match and
player: not connected is Joining, no report yet or a search is Choosing, a match with an idle player is Not
watching, any other match is Playing, and without media only Joining shows. The bridge publishes the view as
`ScreenInputs::watch_party` after each pump, only when the view differs, and never moves the inputs' revision:
that is the session key pages rebuild on, and a room would rebuild Settings at every event. The pages that show the
room read the view each tick and damage when it moves (the account menu by its row's count). The clock
is stored with the tick it was read at, and a later reading on the same course (same running and rate, within
`CLOCK_SLACK_MS`) keeps the stored one, so a playing room does not republish every frame. An ended room keeps
the code it had, for the message that names it.

A screen asks with `AppFx::WatchParty(WatchPartyReq)`, an external effect the bridge runs at its FIFO head
(`app/watch_party_ui.rs`). Create and Join start a party first, under the name `seat_name` gives the page,
the request and the `owp` trigger alike: `Session::account`'s, which is the seated profile's or, for an account
without Plex Home, the account's own, folded and cut to 32 characters, and "Plyn" when a signed-in account has
none. The party starts on the relay `relay_for` picks: the `owprelay` trigger's base when it is set, else the
profile's own relay when it has one, else the public relays only in a build without `devtriggers` and once the
privacy notice is accepted, else none. The other
requests go to the party there is. Each call is remembered by what it asked (`Asked`), and the next failure of
one, or a refusal before the call (no name, no relay, no party, a party still closing), is the view's
`failure`, with the relay's code read into a `Refusal`, until the next request.

The privacy notice is answered per profile. `WatchPartyReq::AcceptNotice` records `NOTICE_VERSION` (1) in the
profile's `watch_party_notice` (`ProfilePrefs`, written like the marker grants through
`persist_profile_watch_party_notice`, off the frame), and counts at once for that seat until the next profile
publication (a sign-in, a switch or a sign-out: the profile's generation), even if the write is refused; after
that only a write that has landed answers it. A stored
version below `NOTICE_VERSION` asks again, so a new notice raises the number. The
view carries `notice_due` and `name`, the name the others will see, for the notice and the page to say it. The
answer is account-bound like the rest of `profile_prefs`: a profile switch keeps it, a sign-out drops it. The
policy's section is `settings.legal.privacy.watch_party(_body)` and PRIVACY.md's "Watch Party".

A profile can have its own relay. `WatchPartyReq::UseRelay` keeps its base address in the profile's
`watch_party_relay`, written and dropped like the notice's answer, and counts at once for that seat until the next
profile publication; no address means the public relays. Unlike the notice's answer, it does not outlive a refused
write: `settle_watch_party_relay` reads the write's ticket each pump, and a choice that did not land is dropped for
the stored one, with `failure` set (`Asked::Relay`, logged as `not_saved`), so the page never shows a relay the next
start would not use. Every create, join and rejoin then goes to that relay alone
(`Relays::at`: no list is fetched), in a developer build too, and a code opens a room only on the relay that made it.
An address that cannot be used, such as one a hand edited, refuses the room (`no_relay`) and never falls back to the
public relays. The view carries it as `relay`, and `notice_due` is false while it is set, since the notice describes
the public relays. Choosing a relay clears the last `failure`. The address is `plx_data::web_address::base`'s: https
to any host, http only to a literal RFC 1918 address (the rule of "Install from address"), with no user, query or
fragment, and without its trailing slashes. The `watchparty:` lines never carry it.

The page is a root of the Settings family, `SettingsPage::WatchParty` (`screens/src/watch_party.rs`), so
`LoopReq::OpenSettings(SettingsPage::WatchParty)` presents it with the family's ground, stack and crumbs, and
`settings=watch-party` boots it. Outside a room it offers Create room, Join room and Your own relay, all inert while a party
connects, its sentence follows the view (connecting, a create refusal), and the picture slot lists Display name
(`seat_name`'s, the name the others see) and Relay, "Open Watch Party (public)" or the own relay's host, as label and value lines with a
hairline under each and none above the first (`watch_party/facts.rs`, `Facts::rules_at`, GLinnik21's mockups on #1711). The slot hangs `MD` under the longest sentence the
page can show in its state and language (`sentences`, `Header::with_picture_under_copy`) rather than at y 440, so it
sits under the copy and focus never moves it. Create or Join with `notice_due` first opens the notice (`DecisionPrompt`, Not now seated):
Continue sends `AcceptNotice`, then the act. Join room pushes `SettingsPage::WatchPartyJoin`: the TV keyboard goes
up once, every edit goes through `code_from` (a prediction replaces the word typed so far, as
`TextBuffer::commit` does), the remote's number keys type digits, and the sixth letter sends `Join` once while
the keyboard stays up. A failed join flashes the six boxes like a wrong PIN and says why under them; the next key
starts over. The keyboard put down (Back, or webOS by itself) pops the page, since webOS 7.4 does not raise it a
second time. A joined room pops it too.

Your own relay is an `AddressField` (`screens/src/address_field.rs`), the field of the Player HUD page's "Install from
address": OK raises the TV keyboard, the row's detail line shows the text with its caret, and OK on the keyboard
sends `UseRelay`, with no address for an empty field. A refused address stores nothing, says why in the page's
sentence and leaves the keyboard up, because webOS 7.4 may not raise it again. An address that could not be saved is
said in the same sentence, on every row, and stays in the field for OK to try again. Back, webOS taking the keyboard
down, a page that goes and a room that starts close the field and store nothing; the typed text stays only while the
page does, and a page opened again starts from the stored address. A pointer press on another row while the field is
open only closes it, so no room starts on a relay other than the one being typed.

In a room the same page shows the room (`screens/src/watch_party/room.rs`). The picture slot holds the code block:
the code at `DISPLAY`, then Role (Host or Guest) and Status, Connected behind the green dot (`PRESENCE_ON`) or
Reconnecting… behind the amber one (`PRESENCE_WAIT`). Now playing is one row: the room's title, and under it the
year, where the viewer stands and the room's position ("2010 · Your copy is ready · 7:56"). The row is its own
action, its glyph saying which: a ready copy plays with the room (`watch-party.watch`), a copy of another length
asks first on the page's decision card, [Don't play] [Play anyway] as in the player, where Play anyway accepts the
copy and, for a guest, the room's choice opens it, and no copy looks again
("· Search again"); while the copy plays here, or is looked for, the row is inert. A copy of another length says
why in the page's sentence, which a row's detail cannot hold in every language. People lists everyone in join
order with a star in the host's icon column (`Icon::Star`, the page and the panel) and a status that stays put; a joining person takes no focus. The host's OK on another person
asks first (`DecisionPrompt`, Cancel seated), then sends `MakeHost`. The host also has Let everyone control and
Lock room, as switch rows of the table (GLinnik21's board 07 points them there), and End room, last, red and
behind a cross; everyone has Leave room. The page opens on the way back (the Now playing row, when it has an
action) when there is one; otherwise a guest's opens
on Leave room and a host's on Let everyone control, never one Down from End room. The focus follows the way back
when it appears under a focus the page placed, and a person who leaves hands the focus to the last person left.

In the player, the room's latest line takes the HUD's `title.kicker` slot (`Frame::room_line`) for `LINE_MS`
(4 s), then gives it back. On an episode it stands in for the season and episode line while the show's name stays
the title, so nothing under it moves. The feed (`app/watch_party_feed.rs`) makes a line of another person's play,
pause, seek, rate and media, of a new host ("You are now the host" for the viewer), and of a press of the viewer's
own that the relay refused as `forbidden` ("Only the host can control playback"). The viewer's own presses, joins
and leaves make none. A seek by the same person within `LINE_MS` of the last keeps its line and moves its
position, so a held arrow does not restart it. Each line has a serial: the player raises the HUD for a new one as
for a local press (`LineShown::follow`), and a line already there when the player opens is not news. While the room
waits on someone, the slot says "Waiting for Anna…" once no line is up, and the HUD shows the transport spinner
(`LineShown::busy`). A refused press is the HUD's alone: it neither sets nor clears the page's failure.

The player asks the room's questions on its one decision card, the repair confirmation's (`player/room_ask.rs`),
raised by `AskWatch`, which never asks on the first view it sees, and held back while a repair question is up.
The host's Back or Stop, while others watch the room's playback with them (`PartyView::leaving_stops_others`),
asks "Stop for everyone?" first: Keep watching is seated, Leave exits. A new mismatch asks Don't play or Play
anyway; Play anyway accepts the copy, which opens for a guest as the room's choice (A guest's rules).
The view says `Watching` only while the attached player plays the chosen copy (`here_of` compares the
references), so a player still on the room's last media reads `Away`. Watch with the room over a player stops it
(`exit_player`) and its wait outlasts the old player's exit (`MenuPlayAwait::outlasting_player`), within the same
12 s ceiling. A
guest watching with the room when the host ends it is paused and told where, with one OK. A room gone while away
offers Not now or Rejoin. The decline is always on the left, and the hint under a question is its note. The kind
of question is not in the player's canonical state, as the room's line is not: no recording has a room.

The player's `…` menu lists Watch Party after Playback speed (`more_menu::Action::OpenWatchParty`), with the room's
head count as its value, when the playback can be shared (`watch_party::shareable`: not Live TV, not a preview, a
movie, an episode or a clip, the predicate the runtime attaches by) and the Account menu would offer the row
(`account_menu::party_row`). The menu asks the room of its tallest shape (`need_h`), which a HUD package's M2
verdict reads, so the row is listed only while the root still fits in it (`room_fits`): with three folded rows or
more it gives way. OK on it closes the menu and opens the room's panel, `OverlayKind::WatchParty`
(`player/room_panel.rs`): a `Style::PlayerPanel` card hung from the same anchor, which lets Play and Pause through
as Tracks does. Outside a room it offers Create room. In a room it heads with Watch Party and the code as the
head's accessory, with a note under the head, Reconnecting…, only while the room reconnects (the accessory is one
ink and capped at 320 px, where a long language would cut the code); it lists the people (the host's OK on another
person makes them host), and gives the host Let everyone control, Lock room and, under a rule, End room behind a
cross, a guest Leave room. Create with the notice due, and Make host, close the panel and ask on the
player's card (`PlayerReq::AskRoom`, delivered as `AppMsg::PlayerAskRoom`).

In a room the shared top bar carries a room button right of the profile chip (`widgets::room_button`,
`TAB_KEY_ROOM`, `nav.room`), on every page that wears the bar; outside one Watch Party stays in the account menu
(GLinnik21 on #1090, and his notes on the boards). The button is the chip's capsule and glass, `BAND_AIR` after
it, with Material Icons' `group` glyph and no disc behind it. From two people the head count stands on a rimless
`ACCENT` plate on the capsule's top edge, the safe frame's line, 4 px past its right side. Focused, the button
unfurls like the chip to the account row's words ("3 in room") and the plate gives way to them; the label shows
whole or not at all, within the budget the chip's name has (`chip_name_budget` counts the button in a room). OK
opens `SettingsPage::WatchParty` (`registry::room_press`). `publish_watch_party` sets it from
`PartyView::people_in_room`, in the Room and Reconnecting phases (`chrome::BarRoom`); a room that starts, changes
its count, drops, comes back or ends owes the page one frame (`watch_party_ui::pump`), as page damage: unlike the
clock's minute it also retakes the page a menu has frozen, so the bar under an open menu shows the room as it is.
The button rides the chip's unfurl (`StripRender::room_ride`). With the pointer (`app.ptr.dpad_mode` off,
`Bridge::bar_pointer_mode`) a button taken from the unfurled chip stands where the pointer found it while the
chip folds, so the click that follows lands on it (Greptile on #1733); its label opens there only if it still
clears the tabs (`room_button::label_w_standing`), and once focus leaves it glides back onto the chip. By the
D-pad it rides the folding chip as before.
While the room reconnects the plate is `PRESENCE_WAIT`, the amber of the page's "Reconnecting…", with the count
in `INK_ON_RESUME`, and plate and count fade together to `WAIT_PULSE_MIN_A` (0.6) and back every `WAIT_PULSE_S`
(1.6 s; GLinnik21 on #1733). The fade's clock is the strip's (`StripRender::room_waiting`), stepped only while a
page wearing the bar is drawn, the bar shows (`bar_presented`: a Library that has tucked it away runs no fade
and asks for no frame) and the plate does (`room_button::plate_shows`: not under the unfurled label, not for one
person); it asks for every frame as decorative motion and stands still under the screenshot
pipeline's held clocks. The strip keeps clear of the button's rest in
and out of a room (`TAB_CHIP_CLEAR`, so `TAB_VIEW_MAX` is 1344), so a room does not move it.

The pieces the pages share with the rest of the app sit in `plx_ui`: `error_flash`, the wrong-PIN blink the
profile pad already had (1.4 s, four lit halves, `DANGER` dimmed to 0.16 between them), now read by the pad and
the room code alike; `code_boxes`, the six boxes of a room code in two threes around a dash, the caret's box
rimmed white and every box red while the flash runs; `consts::KEYBOARD_H`, the band webOS's keyboard covers,
which Search reads too; `theme::PRESENCE_ON`, the green of a connected room, and `theme::PRESENCE_WAIT`, the
amber of one reconnecting; and the note of a
`DecisionAlert`, its last paragraph in `TEXT_SECONDARY` at the body's size (`DecisionPrompt::open_noted`),
which the privacy notice's link takes. A typed code goes through
`plx_appkit::watch_party::code_from` after every edit: upper-cased, kept to the 31 letters of a code, cut to
six. A test holds its letters to `plx_owp::code::CODE_ALPHABET`.

## What the log says

The resolver's, the probe's and the descriptor's `watchparty:` lines carry the request ID, counts, the route
(`via app.plezy`, `via guid`, `via title`) and how many servers did not answer, never a title, an ID, a file
name or a reference. A test checks it.

Each pump, `WatchParty::drain_feed` writes one line per outcome and event, then the connection state, in every
build (`app/watch_party_feed.rs`). They never carry the room code, a name, a peer ID or a relay's message: a
created or joined room is `room ok`, a failure its code alone. An action's kind and an error's code come from the
network as free text, so each is logged only when it is a word the spec or the client knows (`LOGGED_KINDS`,
`LOGGED_CODES`), and as `other` otherwise: a peer or a relay cannot write a name, a code or a line of its own
into the log. The event log can travel with an opted-in crash
report (PRIVACY.md), and the code is what lets anyone into the room. A test checks it. The `owp` trigger's own
lines name only the command's verb.

## Registration

`Party` is registered in `ci/machines.ini`, with three child machines: `Link` (one connection), `Lane` (one
adapter's commands) and `Matching` (the resolve, probe and cancellation lifecycle of SDK.md §9). `Party`
decides when matching starts and applies its result to the player. `Relays` is registered on its own.
`CommandTracker` (`app/watch_party_tracker.rs`) is registered for the application's one room command in
flight per player, `SeekLanding` (`app/watch_party_seek.rs`) for a room seek's landing and its miss, and
`RoomFollow` (`app/watch_party_follow.rs`) for the choice a guest opens and the cleared media that closes it.
Each machine's `transition` does every write.
