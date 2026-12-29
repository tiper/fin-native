# Playback settings

Settings has **Video & playback** and **Audio & subtitles** pages. **Video & playback** holds
Video (quality, Direct Play, Dolby Vision, Playback engine), Player (skip interval, D-pad seeking, HDR overlay,
intro and credits skip, Player HUD) and Up next (next episode, Continue Watching). Subtitle position,
size, font, color, edge and background live in the Style group of **Audio & subtitles**, on one **Subtitle style** page (its row there
is **Style editor**, the name the player's menu gives it too): this app's own settings, kept per profile and
never sent to the account. The page (also opened by the Style editor row of the player's Subtitles > Style menu,
which pauses the playback first; that menu's own Size, Position, Color, Font, Edge and Background pickers are the quick way,
`docs/player-submenus.md`) fills the screen with a
sample picture and draws a two-line sample subtitle over it exactly as the player draws a plain-text cue. At
the top right stands a list panel, the shared menu (`ui::menu::Host::Page`): frosted live glass over the
page's own picture, under the header `‹ SUBTITLE STYLE` (its back mark, like BACK, leaves the page). Its
rows are steppers (`RowKind::Stepper`): **Position**, **Size**, **Font**, **Color**, **Edge** and **Background**, then a **Preview**
section with **Scene** (Auto, the default, shows the three bundled 1920x1080 pictures, Day, Night and Dusk,
in turn through the shared `widgets::ArtCycle`, each held and then crossfaded into the next as the HUD preview
cycles; or one of them held; or Neutral, a plain ground drawn in code, `theme::SUBTITLE_SAMPLE_GROUND`) and **Aspect** (16:9, 1.85:1, 2.00:1, 2.39:1, 4:3, the
picture letterboxed or pillarboxed to it), which only change the picture and are never saved. Up and Down
move between the rows; Left and Right step the focused row's value (a held key walks it), and OK steps a
list (Font, Color, Edge, Background, Scene, Aspect) forward; the sample follows at once. The focused row wears a `‹` and a `›`
around its value, the one toward the end of a range dimmed.
**Position** is the gap between the caption's last line and the screen's bottom edge, 10 to 420 px in
10 px steps (the named Low, Middle and High are 100, 260 and 420); **Size** is the caption's px size,
18 to 72 px in 2 px steps (the named Small to Huge are 28, 36, 45, 54 and 65 px); **Font** is Inter (the
default), the television's own LG Display, or Arimo, a free font shipped with the app
(`THIRD-PARTY-NOTICES.md` 2.3). A font that lacks the letters of the account's subtitle language says so
in a note under the Font row ("No Arabic letters, shown in Noto"): the player draws those letters in the
bundled Noto faces (`docs/ass-subtitles.md`). What LG Display draws is read from the set's own font file at
boot, so a set sold with other letters in it is judged by its own file; when the file cannot be read nothing
is said. **Edge** is what is drawn around the letters: None, Outline (a 2 px dark outline, the default and the
look of every earlier build), Thick outline (4 px), Drop shadow (a dark shadow 3 px down and to the right, no
outline) or Outline + shadow; the widths and the shadow's offset are the same at every size. **Background** is Off (the
default), Translucent (a black box at 60% behind the caption) or Solid (an opaque black box). The box is libass's
`BorderStyle=4`: one box per cue around all of its lines, padded by a quarter of the Medium size (9 px at
Medium, scaled with the size, never narrower than the outline). libass spends the style's Shadow on that padding,
so under a box the drop shadow is not drawn, and the sample shows exactly that (`text_style::CaptionEdges`, the
one table the header and the sample both read). A boxed caption at the lowest positions is raised just enough
that its box stays on the screen, and with the transport showing it rises by the box's padding as well, so the box
ends where an unboxed caption's line would. Edge and Background reach text subtitles only: an ASS/SSA script
keeps its own outlines, shadows and boxes, and picture subtitles are drawn as authored. A change to the six
settings is saved as it is made (the page has no save button; BACK leaves), and a write that
fails says so in a note under the six settings until the next one lands. **Subtitle color** is White (the
default, the look of every earlier build), Yellow (a bright yellow for readability) or one of five grays
that only dim the caption for HDR. A color
(yellow) is the default color of text subtitles (SubRip, WebVTT and the other text codecs), so a
cue's own inline colors still win (except an explicit white `<font color="#ffffff">`, which many SubRip files
wrap every cue in: that is the file's default ink spelled out, so the pick still applies); styled ASS/SSA scripts keep their own colors, except that text in a style whose color is pure white (the default ink) follows the pick (signs drawn in white too), and picture subtitles (PGS, VobSub) never take a color, only a gray dims them. The style page has no subtitle on screen to judge, so it offers every color; the player's Subtitles menu, which knows the active track, says on its Style page and dims in its Color picker what that track does not take (the stored pick stays). The edge and the box stay dark under every color. These settings are saved on this television, **per profile**: each
Plex Home profile keeps its own picks, and a profile that has not chosen yet starts from the value
the television held before profiles had their own. The page follows a profile switch (Settings itself closes on one). Each row states its own
explanation beside the table; the page's fallback sentence ("Playback settings for Maya.", naming
the seated profile) shows only while the Player HUD row, or another row with no sentence of its
own, has focus, or while nobody is seated. Settings is reached
through a profile, so a normal session always has one seated; where none is (a developer-token
run or a controlled replay; `Seat` in `plex/session.rs` lists the unseated states) the rows show
those starting values read-only, with the line "Choose a profile to change this", because
nothing can be saved for nobody.
Language preferences are saved to the active Plex profile and are shared with other Plex
clients.

## Quality and Direct Play

Default quality uses the same ladder and saved preference as the player's More menu. Settings
changes apply to the next playback; the player menu retains its existing current-playback behavior.

Direct Play defaults to **Auto**, which uses device capabilities and normal routing.
**Disabled** excludes original-file playback while allowing a remux or transcode.
**Force Direct Play (advanced)** attempts original playback through supported engine paths,
overrides the saved quality and disables automatic remux/transcode fallback. It does not add
codec implementations or a TrueHD path. It cannot guarantee that the TV accepts a stream.

Entering Force requires an explicit acknowledgement, initially focused on Cancel. The warning
names missing sound, incorrect pictures, freezes, crashes and the possibility that the app
cannot recover gracefully. It instructs the user to enable Force only if they know how to
restart the app and return to Auto. An enabled-state warning remains visible in Settings
(on the Video & playback page the warning follows the page's fallback sentence in the same
paragraph); while Force is on, Default quality reads "Overridden" and its sentence says the saved
quality is overridden. Returning to Auto or
Disabled needs no confirmation.

For ordinary E-AC-3 and Atmos, passthrough is controlled by the television's Digital Sound Output
setting. If it sounds slow or deep on a soundbar, see [the troubleshooting note](troubleshooting.md#audio-is-slow-deep-or-drifting-out-of-sync-on-a-soundbar).

[Receiver audio passthrough](../README.md#receiver-passthrough-experimental) separately opts into
DTS 5.1 core passthrough on webOS 5 and 6 (`liblxa`, for optical and legacy HDMI ARC; over eARC,
webOS 6 marks PCM output as linear PCM), or high-bitrate eARC (DTS-HD MA / DTS:X and TrueHD /
Atmos) on rooted webOS 6 sets with the external `earc_route` module. Rooted webOS 26 sets with that
module offer high-bitrate eARC for TrueHD / Atmos only; their DTS stays on the regular audio path. When HBR is active over eARC,
plain DTS 5.1 stays on the regular audio path (native TV decode where restored, or server
conversion on stock codecs) instead of PCM-wrapped DTS 5.1 core; on webOS 6, optical output and ARC without
`earc_route` still use DTS 5.1 core. webOS 26 never offers DTS 5.1 core, on any output. Use Direct Play **Auto** and the **Standard** playback engine.
The TV and receiver must be configured for passthrough; the app cannot enable it for them. If the
TV's sound output changes or is not suitable during playback, or if the eARC lease or seam cannot
be opened, playback steps down to DTS 5.1 core on optical (webOS 5 and 6) or stops and reopens on the regular
audio path. For full audio, video, Dolby Vision, subtitle, and passthrough diagrams (including
High-bitrate eARC sandbox setup), see [Formats & audio](formats-and-audio.md) and the
[playback routing decision trees](playback-routing.md).

## Playback engine

**Playback engine** (Video group) chooses which engine fetches and decodes direct-play videos, per
profile: **Standard** (the default) is this app's own player, which feeds the stream to the TV;
**Experimental** is an opt-in that hands the file's URL to the TV's own media pipeline (the URI engine,
`docs/uri-first-migration.md`). This app's own player screen and controls stay in both: only fetching
and decoding move. The opt-in is the viewer's own qualification of a URI source for that profile only:
nobody who has not turned it on is routed to URI, and the row is visible to everyone in every shipped
language.

With Experimental on, only a direct play of the original file can go to the TV's pipeline, and only
one Standard would itself direct-play on this television. Standard's own verdicts decide that
(`StandardDirectPlay`, carried on `OriginalRequest`): a video whose codec or size the set cannot show,
a Dolby Vision file the set and the Dolby Vision setting refuse (a Profile 5 file on a set without Dolby
Vision, with the setting on Auto), an audio track the set's own decoder cannot play (also one this
app would decode itself; TrueHD qualifies only where the TV's codec table lists it, which `dts_restore_plus` adds) and a container Standard has the server remux (anything but .mkv, .mp4 and .m4v)
stay in Standard, where the server converts what the TV cannot show or play. The TV's pipeline would play
such a file with wrong colours or no sound and report no failure, so the handoff to Standard would never
fire. Those are Standard's verdicts and no more: the server's own decision is not one of them, because the
URI offer is made before the server is asked, so a file that clears these checks but that the server would
still convert can go to the TV's pipeline. A video your Plex server converts (remux, transcode or HLS), any **selected** embedded or
burned subtitle, or an external picture one (Plyn draws an external text subtitle itself; files with embedded subtitle streams still qualify when
Subtitles are **Off**), a trailer preview, a non-1x speed, audio enhancements, a relay link and Auto
quality away from the LAN also still play in Standard. Multi-audio originals are qualified on both
webOS 4 and webOS 5+ and verified against the TV service's `sourceInfo` (language, codec, channels),
falling back to Standard if `sourceInfo` is absent, unmatched or ambiguous. Turning on Experimental
disables **Receiver audio passthrough**; keep Playback engine on **Standard** to use passthrough. Which sets reach the TV's pipeline at all
is decided per firmware major: webOS 4.x through ACB, and firmware majors 5 to 11 (every release of each) through the TV's exported window (the PRODUCT runs are
the 5.6.2, the 9.2.4 / 10.3.1 and the webOS 26 rows of `docs/uri-mode.md`, for majors 5, 10 and 11; majors 6, 7, 8 and 9 are admitted as bracketed by 5 and 10, with no tester run); every other major (12 and up) plays Standard until `EXPORTED_STRATA` admits it under the rule in `docs/uri-mode.md`. An Experimental failure takes at most one handoff per play: the video restarts in Standard
(`route::backend_policy`). On webOS 4.x the Experimental engine binds the screen through ACB and waits for each
release's completion callback before the next title; when that never arrives the plane stays
quarantined until the app restarts, the next title's Experimental bind is refused and that title takes the
handoff to Standard. When a play stays on Standard with Experimental on, the event log names the reason
in one line, `uri: original declined (<reason>)` (`docs/uri-mode.md`, "Why a play stayed in Standard"); that line
is local and nothing about this setting is sent to telemetry or diagnostics.

## Plex account preferences

The screen loads and saves the active profile using its own plex.tv credential. A save sends
only changed keys to `PUT https://clients.plex.tv/api/v2/user/profile`, with query parameters and
an empty body. Saving does not create a television-only language preference. Confirmed values
remain authoritative if a save fails; the screen provides Retry. Responses for an old profile
or an obsolete preference revision cannot replace newer settings.

Audio **Original** clears the preferred language while enabling automatic selection. Subtitle
mode offers manual selection, "when audio isn't in the subtitle language", and always; **No preference** clears only the
subtitle language. The "when audio isn't in the subtitle language" mode shows subtitles when the audio that will play is not in the subtitle language (`route/plan.rs` compares the two).
**Forced subtitles by audio** (Audio & subtitles → This profile) is off by default and applies only on this TV. It does not change your Plex account. The Plex subtitle rows still show their actual values and can be edited for other Plex apps.
At playback start, an explicit choice (including a pre-play pick or Off) wins, then a selected external subtitle Plyn can draw (a forced one is matched again while Forced only is the remembered choice or this setting decides), then the remembered choice for the show. If none applies, the local setting picks a forced subtitle matching the audio that plays (an embedded track or a text sidecar Plyn can draw; not SDH first, then embedded before a sidecar), or none if there is no match; it never falls back to full subtitles. This local default takes priority over Plex’s embedded selection and show or account defaults. For a single title, use **Forced only** in the player. On a direct play, switching audio in Forced only mode does not change the Plex subtitle selection on a part with an external subtitle; a server conversion selects the subtitle it was built for.

The Subtitles menu's second row, **Forced only**, is a third remembered state: the next episode shows its forced subtitle in the
language of the audio that plays (audio that names none uses the language it was chosen in), or
nothing (never a full track), and switching the audio switches
the forced track with it. It sits in the order below where a remembered Off does, except
that a forced subtitle file the server has selected is matched again by the audio, and it is
not remembered again by an OK on the row that already holds it.
Order: this playback's own pick, then (subtitles only) a subtitle file the
server has already selected, then what the profile remembered for the show (episodes only), then
existing PMS item selections, then explicit show preferences, then account defaults. The remembered
pick is written by the track menu: choosing an audio or subtitle track (or Off) while an episode
plays remembers it for that show under the seated profile, and the next episode of the show starts on
the same pick, matched by language, forced/SDH and the like rather than by stream id. A remembered
external subtitle (a sidecar or downloaded file) cannot be reused as that file: the next episode has
its own, so the pick means that episode's text sidecar of the same language and forced-ness, drawn by
the app wherever it can draw a sidecar and burned on a video re-encode. With no such sidecar the
episode's embedded track of that language and forced-ness is used if it has one; with neither, the
memory steps aside and the order continues (it never falls to Off). When a fresh
play of an episode applies a remembered pick on a direct play, the app also writes the applied tracks
to the server once, on the first decoded frame, so the server's selection for that viewer matches
the screen (a forced track that only the container's own track names reveal, found on that frame,
is the subtitle written, in that one write); a declined or fall-through pick, a retry and a
transcode write nothing, a Part with a
downloaded subtitle gets no subtitle write (a forced track found on that frame included), and a
pick the viewer makes first carries its own write (after an audio pick, the forced track found on that
frame is then written on its own, as any subtitle change during playback is, unless the Part carries a
downloaded subtitle; a subtitle pick has no track left to find and writes nothing more). A movie's pick, a pick the route refused (Force Direct Play), an automatic choice and an OK on the subtitle already
showing are not remembered. A remembered Off and a remembered Forced only beat the account's rule
and the server's embedded selection, and unlike a remembered track neither falls through to them
(Forced only with no forced track shows nothing). A subtitle file the server has selected for the
item, and that the app can draw, still shows first, whichever of the three was remembered, except
that a forced one is matched again by the audio under a remembered Forced only. A selected
subtitle the app cannot draw (a PGS or VobSub file, say) does not outrank them.
Account defaults do not introduce subtitle burning when playback starts as a transcode. A remembered
pick is burned only where the video is being re-encoded anyway (a fixed quality, a relay, adaptive
streaming); on a copy remux or a direct play the app draws it if it can, and otherwise it is not
shown rather than forcing a re-encode (the audio enhancements' own burn rule is a separate matter); the resolve's single `track-memory:` line says `not shown (copy remux) subtitle N` for it (applied halves lead that line, so search for the substring), and the Subtitles menu says so with one line under its first group (shown only for that case).

PMS can keep using an earlier account preference until its own copy updates. The UI explains
this delay, and the resolver does not guess that an old-language selection was automatic.

### Language catalog provenance

Both pickers bundle the complete account-picker catalog verified in **Plex Web 4.160.0**,
build **75ddd7b**: 190 entries with native display names and exact language codes. This data is
local; the application does not download JavaScript to populate the menu. The choices are
independent of which languages happen to occur in the current library or item.

Sources inspected:

- [Language catalog, module 12060](https://app.plex.tv/desktop/js/main-8792-79c4e04db2360a62e838-plex-4.160.0-75ddd7b.js).
- [Audio & Subtitle Settings picker](https://app.plex.tv/desktop/js/chunk-4030-108232e3535fafc4f3ac-plex-4.160.0-75ddd7b.js).

Plex sorts native names with `localeCompare`, excludes `xx` and `xn`, and restricts this picker
to codes of length two or five. Its broader catalog includes `es-419`, but that value is not
an offered account-picker option. Existing account values outside the offered list remain
visible and are preserved. Regional codes are not rewritten on save.

## Verification boundary

Mock profile writes cover development and UI verification. Real account preferences must not be
changed as part of these tests. Issue #223's live PMS preference-propagation measurement requires
a throwaway account shared to the dev server and remains a separate completion gate.

Host tests cannot establish DTS sound, synchronization, resource allocation or DTS-HD core
acceptance. Those require the synthetic DTS fixture and server-backed playback on the television.
A muted device run proves pipeline behavior, not audible output.

Auto holds a DTS track's CORE to the measured DTS channel ceiling: the pipeline is fed the core
alone (the demuxer strips an HD or ES extension), and a DTS core is 5.1 at most, so on a set whose
DTS row allows six channels a 7.1 DTS-HD MA plays as its 5.1 core in Auto as it does under Force
(issue #1537, an LG B9 on webOS 4.10.2; `devcaps::DTS_CORE_CHANNELS`), and the direct-play ask's
profile states that row's `dca` bound as 8 (`devcaps::profile_audio_channels`) so the server agrees.
The TV's own player reads a stream whole, so the Experimental engine's original and an encoder
session's profile keep the row's bound on the track's own layout (`Caps::audio_layout_supports`):
a 7.1 DTS-HD MA stays in Standard there. A row narrower than the core (a learned stereo ceiling), or
no usable channel count, still converts on the server. PMS reports DTS as
`dca`; Auto and Force treat it as `dts`, and the profile sends `dca`. Force skips the channel
ceiling for DTS and, where the device table lists no DTS decoder (webOS 10+) or the install learned that
the set's decoder refuses a layout, decodes the DTS core of a track with one or two channels in the app instead
(plain stereo, no downmix); a set whose table lists DTS keeps decoding it itself. The app never mixes a source
of more than two channels down to stereo by default (owner decision, 2026-10-28), so Force refuses a DTS 5.1 track the set
cannot decode, with the same read-out as any unplayable track, instead of playing it in stereo. Auto never decodes
in the app on its own except as the very last rung, after the server refused to convert a direct play's audio and,
for a track of more than two channels, after the manual encode was refused too (`open recovery: decoding dts in
the app`); a surround track played that way is marked "played in stereo" in the audio menu. One exception, inside
a single request: once that rung has put DTS in force for a track of one or two channels, DTS stays decoded in the
app for the rest of that request, so a later pick in the audio menu of a surround DTS track switches without asking
the server first and plays as stereo, labelled the same way. The next request starts from the set's own decoder again.

### Implementation verification — 2026-09-27

- `make check` passed: default and hostsim Rust suites, feature checks, native helpers and the
  Python harness. After the final initial-load focus correction, all ten composed Settings
  tests passed, including load/retry focus, save focus, and Force confirmation/cancellation.
- Shipping-feature check (`--no-default-features`, `CARGO_INCREMENTAL=0`), ARM cross-build,
  ELF assertions, and the supported firmware loader matrix passed. No new FFI was introduced.
- All three committed replay anchors were freshly recorded after the state-shape change and
  passed both Targets and Resolve: six runs, every difference counter zero. The alphabet adds
  only source-backed Direct Play enum values and fixed Settings copy.
- Simulator: full account language picker, initial focus, regional-code save to the mock,
  warning with Cancel selected, and persistent Force/quality-override presentation inspected.
- LG webOS 4.10.2 debug install: Force warning and persistent enabled-state copy captured and
  inspected. A server-backed H.264/AC3 case passed while Force was persisted, using the managed
  Guest test identity. Direct Play was then returned to Auto.
- Native H.264/DTS 5.1 synthetic playback passed all pipeline assertions, including declaration,
  video binding, clock progress, displayed frames and in-place seeking.
- DTS-HD MA 5.1 core playback passed the same assertions using a temporary interoperability
  fixture. The public source sample's truncated tail was removed before looping its valid first
  3.4 seconds; every one of the resulting 5,532 audio packets contained a complete core. The
  malformed packet guard remains intact. The sample media is not distributed in this repository.

The television remained muted with its panel off. These results do not claim audible output
verification, and no real Plex account language preferences were written. The throwaway-account
PMS propagation measurement is still outstanding.

## Intro and credits skipping

Requested in [discussion #826](https://github.com/plyn-tv/plyn/discussions/826).

Playback settings offers **Skip intros** and **Skip credits** separately for a viewer whose
Plex account feature list grants the corresponding capability. These are per-profile choices:
**Manual** is the default, **Disabled** hides the skip button, and **Automatic** offers a
pair of buttons with a five-second countdown fill, and both timed prompts follow one rule: the
**filled** button is the action the countdown will perform, pressing it performs it now, and the
unfilled **Watch** button to its left cancels the countdown. For an intro that is **Watch Intro** +
**Skip Intro** (filled); for credits with a mid-item marker **Watch Credits** + **Skip Credits**; where the
existing player offers the next episode, **Watch Credits** + **Next Episode** (filled). Initial focus is the filled
button. Watch cancels the countdown, and for the pair leaves Next Episode available to press. BACK dismisses the
offer; choosing the Watch button of any Automatic skip prompt dismisses that offer too.

Only time with an actionable, presented Watch button and advancing playback counts. Pause,
buffering freeze the remaining opportunity. The pair retains its existing cancellation behavior:
moving away from Next Episode or opening a panel cancels its countdown. Moving the ring to the Watch button of
any Automatic skip prompt cancels its countdown; a panel covering it freezes its countdown. Seeking or leaving the
marker resets it. Intro and intermediate credits expiry seek to the marker end; final credits
use the existing playback-finished path, respecting the Next episode preference. Automatic final
credits use five presented seconds on the Up Next controls wherever that pair is available; the
other final-credits offers (no queued successor, or Next episode set to After credits or Off) are the
same Watch + filled Skip pair as an intro: no Automatic skip prompt has a standalone Watch control. Disabled and Manual retain
Next episode's independent policy, and synthetic end-of-item tails never auto-skip.

The app checks the **viewer’s** `intro-markers` and `credits-markers` grants, and `pass` in the same
viewer-credential list (the Plex Pass plex.tv reports for the viewer) grants both; a shared server
owner's subscription is not evidence of viewer eligibility. **One exception, by the owner's
decision (2026-11-11):** a seated Plex Home profile that is not the administrator (a managed
profile) has no Plex Pass of its own, so when its own list leaves either grant out, its Home
administrator's feature list is read as well and what it grants is added; the administrator's
`pass` therefore covers the household's profiles. Nothing else about the household's account is
used. A seat with neither stored `marker_grants` nor a live answer yet, or whose latest landed
answer lacks the grant, hides the new settings and uses the existing manual controls; a returning
seat starts from its persisted `marker_grants` as soon as it is seated (which immediately initiates a
fresh plex.tv check), and a stale answer or failed re-read keeps the last settled grants, so a row
never drops away while the viewer sits on it. Saved choices remain intact.
No Plex viewing-history write is needed to change these local settings.
