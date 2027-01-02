# FinNative notes on upstream machinery

What FinNative's Jellyfin layer and its "Convert audio" setting add to machinery that upstream's
guides describe. Those guides (`rust-modules/plex/src/plex/CLAUDE.md`,
`rust-modules/media/src/player/CLAUDE.md`) stay upstream's word for word, so an upstream merge never
conflicts in them; read this file beside them.

## Plaintext grants (`plex/src/plex/grant.rs`)

An alternative backend has no plex.tv verdict to offer. Its own sign-in and a tokenless identity
answer from the same origin vouch instead: `PlaintextAsk::settle_vouched` mints the grant for
FinNative's Jellyfin sign-in, its endpoint re-proof, and the Jellyfin backend's own proof before a
request carries the saved server's token (`JfBackend::prove_saved_server`). Only a refusal withholds
it; *undecided* allows, since the person typed or picked the address and signed in to it. The origin
and generation rules are `mint`'s (`vouch_check`): plaintext, a numeric private-network host, this
capture's generations. `servers::strand_on_backend` queues the re-proof a tokenless plaintext
registration needs, and `grant::strand` holds it until the next `UpgradeRetry::due`.

On an alternative backend the slots' tokens ride no request, so a grant coming or going moves no
token generation (`Client::set_token_named`).

## Per-profile player settings (`plex/src/plex/session/prefs.rs`)

Upstream's guide still says "the ten player settings"; `profile_prefs_tests.rs` counts the rows with a legacy fallback.
FinNative adds one more, `audio_conversion` (`AudioConversionPref`, Settings > Playback > Convert audio): a `DESCRIPTORS`
row with a `LegacyInstallKey` fallback, a `ProfilePrefs` field, and a live cell in
`media::route::prefs` whose publish also tells `plx_os::devcaps` (`devcaps/finnative.rs`). The
upstream tests that count those rows write FinNative's as `+ 1` after upstream's number.

## Convert audio on the TV (`play-feed/src/ff_audio.rs`)

The bundled FFmpeg also ships `libswresample-plx.so.7`, `dlopen`'d by absolute path and pinned to
major 7 beside avformat/avcodec/avutil (63/63/61).

Under Settings > Playback > Convert audio "On the TV", the demuxer emits AC3 frames that `ff_audio.rs`
encodes from a TrueHD/FLAC/ALAC/Opus/Vorbis/PCM track the pipeline cannot take, or from a DTS or Opus
track the set's own table refuses (DTS decoded core-only; the demuxer refuses that AC3 declaration
over an E-AC3 or AAC source). The Load declares AC3 from the same `devcaps::track_converted` answer
that tells the demuxer to convert. A track receiver passthrough takes as it is (`Caps::receiver_takes`:
48 kHz DTS core, or over high-bitrate eARC DTS-HD at 48, 96 or 192 kHz and TrueHD, admitted for the
attempt) is the receiver's to decode: never converted, and offered to a Jellyfin server for direct play;
the app converts it only once the receiver is withdrawn.

An audio refusal on open normally rebuilds the route with the audio planned as the server's to
convert. When the stream is a direct play and "On the TV" covers the refused codec under the
narrowed attempt (`route::audio_converts_on_tv`), `route::dispatch_refusal_on_tv` flies a
`ClaimWork::KeepRoute` instead (no server round trip): the landing reloads the same route and the
Load declares AC3 for the demuxer's conversion (`ff_audio::converts_load` reads the attempt too,
through `PhysicalOpen::audio_converts_on_tv`).

## Watch Party (`src/app/watch_party.rs`)

On a Jellyfin server, Watch Party is the server's SyncPlay group (`src/app/finnative/syncplay.rs`),
not an Open Watch Party relay room: `WatchParty`'s calls go to it, and its log lines read
`syncplay:`. So the guides' relay recipes do not apply here: the page's Create room and Join room
need no `owprelay` trigger and reach the signed-in server, debug build included, and the `owp`
trigger starts a relay party the app never pumps. Test against `tests/mock_jellyfin.py
--syncplay-room` and its `/_mock/syncplay` script, never against the development server's rooms.

## Where upstream's comments run behind FinNative

Upstream's comments are kept word for word, so a few describe PlxNative's behaviour where FinNative differs:

- Runtime root (`base/src/paths.rs`): every FinNative install, the stable one included, takes
  `/tmp/<app id>`, because a stable PlxNative on the same set owns the bare `/tmp`. The app ids are
  `io.github.tiper.finnative[.debug]`, and the saved-state keys read `finstate.*`.
- The log scrubber's names (`base/src/eventlog/scrub.rs`): the saved session's, and those of each server
  the registry is about to install, which it logs by address before the session is saved (`add_identities`, called
  by `install_roster` in `session/src/auth.rs`).
- Personal videos (`personal_video_hub`, `data/src/pms.rs`): upstream keeps their Home row out of the hero. A
  Jellyfin video library's row is `movie.recentlyadded.<key>`, so it feeds the hero as a film library's does.
- Inline collections (`includeCollections`, `data/src/browse/`, `screens/src/library/header.rs`): a Jellyfin
  server is never asked for them (`titles_list_collections`), so a title listing's total is kept as the library's.
- Link order (`media-codecs/src/ffi.rs`): `libswresample` sits between avcodec and avutil in the load order.
- Profile switch (`Account`, `plex/src/plex/session.rs`): a backend with no plex.tv account cannot switch
  profiles until two of its users are saved (`can_switch_profiles`).
- The Watchlist page (`app/watchlist.rs`, `chrome.rs`, `screens/src/watchlist/`): on a Jellyfin server the strip's
  slot is a heart, `app/finnative/favorites/` feeds the page instead of the Watchlist store, and OK arrives as
  `OpenCatalog` and opens Detail, or a collection's page. A favourite collection is a `Kind::Movie` row whose
  listing carries a `leaf_count`, here how many titles it holds and `0` for an empty one
  (`screens/src/watchlist/finnative.rs`), though `data/src/watchlist/model.rs` says collections never become rows.
  The Type section's first row (`TypeFilter::All`, `Movies, TV Shows & Collections`) lists them too; `Movies` and
  `TV Shows` leave them out.
- Video transcoding off (`serverinfo::video_remux_only_known_of`, `cur_video_remux_only`): upstream reads the server's
  `transcoderVideoRemuxOnly` off `GET /`. Here it is the signed-in user's `EnableVideoPlaybackTranscoding` policy as last
  answered (`Backend::video_transcoding_off`), whatever server id is asked, and it answers `Some(true)` or `None`.
  `build_stream` reads it again at its end, so a policy the resolve itself learned words that play.
  Upstream calls it wording only; here it also steers. A play with a quality rung saved (not a channel, nor under Force
  Direct Play) brings the policy up to date first (`route/plan/finnative.rs` `settle_quality`): an answer that allows
  everything is reused for a few minutes (`RECENT_CONFIG`), any other is asked for again. Where no rung can be made it runs
  as Original, and the session keeps that (`play_quality`) whatever the policy becomes meanwhile, over a resolve that goes
  on with the play too (`keeps_dropped_rung`); an edit that restarts a resolve in flight settles again. The Audio tab and the
  remux and subtitle rules read `play_quality`; the More menu's Quality row and `original_is_converted` read the picker, so
  the row names the saved rung while Original plays. The refusal the policy causes is the one that offers *Try again*
  (`PlaybackFailure::refusal_may_lift`), and it withholds *Change quality* although a backend could carry a rung. Once the
  policy is known, Detail promises no converted picture (a converted soundtrack is still named).
- Receiver passthrough (`Caps::receiver_takes`, `os/src/devcaps.rs`): upstream says it is consulted only for
  Feed Auto direct play. In FinNative `devcaps::converted_with` consults it too, and that rule also feeds the
  session-copy guess (`is_session_audio_track_with`) and Force Direct Play's audio line, so under an admitted
  attempt a track the receiver takes (48 kHz DTS on the core path, TrueHD over high-bitrate eARC) counts as
  neither converted nor copied. The demuxer never converts under a passthrough plan (`ff_audio.rs`
  `converts_load`).
- Picture subtitles: `on_cue_span` reports how long an image set stayed up, and a server whose conversion
  keeps the file's timestamps anchors on its first keyframe (`anchored_disp_base`, `conversion_keeps_file_time`).
- Embedded subtitles (`transcode.rs`, `route/decision/finnative.rs`): a remux of a file whose embedded track
  the side reader is not admitted to read carries that one track (`SubtitleMethod=Embed`, from
  `TranscodeSubtitles::Embedded`), in any format the app draws, and the player publishes its cues under
  the track's own number (`CarriedAsk::as_is`) instead of the server burning it in. A pick of another such
  track rebuilds the remux; until it lands the picture carries the earlier track, which is not drawn. No
  selection PUT is involved: the request names the track, so `PutTrail::holds_subtitle` passes without one.
  A start or a re-resolve keeps the track drawn on a remote link, a heavy file or declared Dolby Vision too
  (`carries_drawn`). Under `as_is`, `CarriedAsk::wanted` is the track asked for, or -1 where the side reader
  is admitted, never a newer pick, and the cues are already in film time.
- Stall hold at Auto (`route::is_progressive_original`, `HoldRoute::ProgressiveOriginal`): upstream never holds a
  playback with `cur_auto_original_watched` set, because Auto's Original -> HLS exit answers a starved link. A
  Jellyfin server cannot build the fixed-HLS transcode (`fixed_hls_available`), so that exit never opens and an
  Auto direct play is held and reads Buffering, as under Quality=Original.
- Deep links accept GUID keys, not only digits; the player window title is `FinNative`; the per-profile player settings are
  one more than upstream's ten (`audio_conversion`).
- Settings > Playback lists Convert audio after Direct play (`settings_nav_structure_tests.rs`).
- The item menu (`screens/src/item_menu.rs`) does not refuse a playlist card, nor any collection card on a server
  that keeps favourites: `has_actions` admits them (`finnative::has_collection_menu`) and `build_card` answers
  their own menu first (Edit Playlist, or the favourite mark), so a hold opens that menu where upstream's opens
  none, and the hold hint stands on those cards too (`hint_input`, `screens/src/library/mod.rs`). Home's
  shelves carry playlist cards (`plx_plex::plex::is_playlist_row` in `data/src/pms.rs`'s `shelf_card`).
- A promoted collection hub (`plex/src/plex/collections.rs`) names no section on a Jellyfin server: a favourite
  collection's Home shelf is `custom.collection.jf.<id>.<id>`, and its members are listed with no library
  (`collection_page`). Both matter: where the id names no section, `ShelfLibrary::projected` (`data/src/pms.rs`)
  asks the cards, and a card that named a library would rank the shelf with it.
- Composite rating keys (`plex/src/plex/artwork.rs`) accept lowercase hexadecimal, since a Jellyfin id is a GUID.
- The server-unreachable text reads "Can't reach your server" (overlay), not "your Plex server".
- Search arrival raises the keyboard (`search_owned_tests.rs`), so its first probe reads `editing=1`.
- The side reader's look-back (`side_reader.rs`) is a ceiling that shrinks once `on_cue_span` has measured the
  track; a reader begun mid-play starts where the live remux began in the film (`remux_start_ns`), and an
  anchored restart's keyframe is raw too (`FeedRaw::conversion_keyframe_ns`).
