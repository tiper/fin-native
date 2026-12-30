# Formats & audio

How Płyń routes audio, video, Dolby Vision, and subtitles on LG webOS TVs — what plays directly on the TV, when the Plex server steps in, and how to set up receiver passthrough.

Where to find these settings in Płyń: **Settings → Video & playback** (`Direct Play`, `Dolby Vision`, `Playback engine`, and `Receiver audio passthrough`). Every setting is saved per Plex Home profile.

## Quick reference: how everything connects

Płyń checks each track across **[Standard audio](#standard-audio)** and **[Video, Dolby Vision & subtitles](#video-dolby-vision--subtitles)**, picks the **[Playback engine](#playback-engine-standard-vs-experimental-uri)** (`Standard` or `Experimental` URI), applies optional **[Receiver audio passthrough](#receiver-audio-passthrough-opt-in)**, and runs **[Automatic fallbacks](#when-playback-falls-back)** if the TV rejects a stream.

Pick the row closest to your setup to see the recommended combination of Płyń and TV settings:

| Your setup or goal | Direct Play | Engine | DV | Passthrough | TV & root | Jump to |
| --- | --- | --- | --- | --- | --- | --- |
| **TV speakers, optical, or Bluetooth** (everyday default) | `Auto` | `Standard` | `Auto` | `Off` | No root / Dev Mode | [Standard audio](#standard-audio) |
| **Soundbar / AVR with DD+ (E-AC-3) Atmos** | `Auto` | `Standard` | `Auto` | `Off` | No root · TV Digital Sound Output: `Auto` or `Pass Through` (not `PCM`) | [Standard audio](#standard-audio) |
| **Dolby Vision (P8.1 / P7 / P5) + ASS / PGS subtitles** | `Auto` | `Standard` | `Auto` | `Off` | No root · DV-capable LG (webOS 4+); P7 converts to P8.1 in app | [Dolby Vision](#dolby-vision) · [Subtitles](#subtitles) |
| **Let LG's own URI player fetch & decode originals** | `Auto` | `Experimental` | `Auto` | `Off` *(disabled)* | No root · webOS 4–11 · no selected embedded or picture sub (DV MKV needs 10.3+) | [Playback engine](#playback-engine-standard-vs-experimental-uri) |
| **AVR over optical / legacy ARC with DTS 5.1** | `Auto` | `Standard` | `Auto` | `DTS 5.1 core` | No root · webOS 5–6 (`liblxa`) · TV Digital Sound Output: `Pass Through` | [DTS 5.1 core](#dts-51-core-optical--legacy-arc-no-root) |
| **AVR or soundbar over eARC with TrueHD Atmos / DTS-HD MA** | `Auto` | `Standard` | `Auto` | `High-bitrate eARC` | **Rooted webOS 6** (or **webOS 26**, TrueHD only) + `earc_route` in jail · TV eARC + `Pass Through` | [High-bitrate eARC](#high-bitrate-earc-setup-rooted-webos-6) |

## Standard audio

With **Direct Play: Auto** (the default), Płyń inspects your television's own decoders. Tracks the TV can decode play straight from the original file; tracks the TV cannot decode are converted to AC-3 by your Plex server while video stays Direct Play. **Force Direct Play (advanced)** never asks Plex to convert and never mixes surround down to stereo.

<!-- pipeline:audio_standard:start -->
| Audio in file | TV / capability | Direct Play | Plex server | Płyń app | Sent to TV as | TV |
| --- | --- | --- | --- | --- | --- | --- |
| **AAC, AC-3, E-AC-3** (incl. DD+ Atmos) | No root / Dev Mode | `Auto` / `Force` | Sends as is | Passes through (no decoding in app) | AAC, AC-3, E-AC-3 | TV decodes it |
| **Opus** (stereo in Auto) | No root / Dev Mode | `Auto` / `Force` | Sends as is | Passes through | Opus | TV decodes it |
| **DTS, DTS-HD** (native DTS models or patched) | TV DTS HW or Root: `dts_restore` | `Auto` / `Force` | Sends as is | Passes DTS core (HD extension dropped) | DTS (core) | TV decodes it |
| **DTS (surround)** (stock webOS 5–7, 2020–2022) | No TV DTS | `Auto` | Converts to AC-3 (keeps up to 5.1) | Passes through | AC-3 | TV decodes it |
| **DTS (stereo)** (stock webOS 5–7) | No TV DTS | `Force` | Sends as is | Decodes locally to stereo PCM, 48 kHz | PCM (2 ch, 48 kHz) | Plays the PCM |
| **FLAC, ALAC, LPCM (stereo)** (up to 48 kHz or hi-res) | No root / Dev Mode | `Auto` / `Force` | Sends as is | Decodes locally (bit-exact up to 48 kHz; hi-res resampled to 48/44.1 kHz) | PCM (2 ch, up to 48 kHz) | Plays the PCM |
| **FLAC, ALAC, LPCM (surround)** (more than 2 channels) | No root / Dev Mode | `Auto` | Converts to AC-3 (keeps up to 5.1) | Passes through | AC-3 | TV decodes it |
| **TrueHD (without High-bitrate eARC)** (incl. TrueHD Atmos) | No root / Dev Mode | `Auto` | Converts to AC-3 (keeps up to 5.1; Atmos dropped) | Passes through | AC-3 | TV decodes it |
| **MP3, Vorbis, other** (unsupported by TV pipeline) | No root / Dev Mode | `Auto` | Converts to AC-3 or compatible stereo | Passes through | AC-3 | TV decodes it |
| **TrueHD, DTS 5.1+, surround PCM** (TV cannot decode it) | No TV decoder | `Force` | — | Not played (codec is named): Force never asks Plex to convert and never mixes surround down to stereo. Use Auto. | — | — |

- **Sound out (speakers, optical, HDMI ARC / eARC, Bluetooth):** Follows the TV's **Digital Sound Output** setting. For DD+ / E-AC-3 Atmos on a soundbar, use **Auto** or **Pass Through** (not **PCM**).
- **Receivers (AVR):** TV-decoded audio follows the TV's Digital Sound Output setting. App-decoded PCM stays 2 ch PCM.
- **Sync:** Płyń compensates for typical LG PCM lead (~0.4 s depending on output) to keep audio in sync with picture.
- **Playback speed other than 1×:** Any audio track on any route is decoded and time-stretched in Płyń to 2 ch 48 kHz PCM.
- **Direct Play: Disabled:** Skips original-file Direct Play altogether; Plex remuxes or transcodes the stream.
<!-- pipeline:audio_standard:end -->

Want raw DTS 5.1 or lossless TrueHD Atmos / DTS-HD MA straight to an AV receiver? See [Receiver audio passthrough](#receiver-audio-passthrough-opt-in) below (`dts_restore` is an optional third-party root patch that restores LG's built-in DTS decoder on stock 2020–2022 TVs). App-decoded lossy DTS (Force stereo or recovery-forced) and DTS-HD tracks wider than the TV's native channel limit stay on the [Standard engine](#playback-engine-standard-vs-experimental-uri).

## Video, Dolby Vision & subtitles

### Video codecs

<!-- pipeline:video_codecs:start -->
| Video format | TV / capability | Direct Play | Plex server | Płyń app | Result on TV |
| --- | --- | --- | --- | --- | --- |
| **HEVC / H.264 8-bit · HDR10 / HLG** (MKV, MP4, M4V) | No root / Dev Mode | `Auto` | Sends original file (Direct Play) | Standard or Experimental engine (Experimental on webOS 4–11 with no selected embedded or picture sub) | Native hardware decode (full resolution with HDR10 / HLG) |
| **H.264 10-bit (anime Hi10P)** (10-bit AVC profile) | No HW decoder | `Auto` | Transcodes if server or TV refuses (not pre-filtered by client profile) | Auto recovers via Plex transcode (Force cannot add a hardware decoder) | Recovers via server transcode (LG TVs lack a hardware 10-bit H.264 decoder) |
| **AV1** (depends on TV generation) | Newer LG SoC | `Auto` | Direct Play if supported; otherwise server transcodes | Checks TV hardware capability (older LG sets lack AV1 decode) | Native on newer LG; transcoded on older |
| **VP9 (8-bit and 10-bit)** (10-bit VP9 is webOS 4 only) | webOS 4 for 10-bit | `Auto` | Direct Play if supported (10-bit VP9 transcoded on webOS 5+) | Routes by webOS capability | Native 8-bit; 10-bit Direct Play on webOS 4 only |
<!-- pipeline:video_codecs:end -->

See [Playback engine: Standard vs Experimental (URI)](#playback-engine-standard-vs-experimental-uri) below for when files go to LG's URI pipeline versus **Standard**.

### Dolby Vision

<!-- pipeline:video_dolby_vision:start -->
| Dolby Vision profile | TV / capability | Dolby Vision | Plex server | Płyń app | Result on TV |
| --- | --- | --- | --- | --- | --- |
| **Dolby Vision Profile 8.1** (MKV or MP4) | DV TV (webOS 4+) | `Auto` | Sends original file (Direct Play) | Declares DV to TV (falls back to HDR10 if seek stalls on webOS 5.5.0) | Native Dolby Vision (dynamic metadata preserved) |
| **Dolby Vision Profile 7 (Blu-ray)** (MEL or FEL, MKV or MP4) | DV TV (webOS 4+) | `Auto` | Sends original file (Direct Play) | Converts P7 to P8.1 in app (keeps base + dynamic metadata; FEL layer dropped) | Native Dolby Vision as P8.1 (same conversion as `dovi_tool mode 2`) |
| **Dolby Vision Profile 5** (streaming DV, no base layer) | DV TV (webOS 4+) | `Auto` | Sends original file (Direct Play) | Declares DV to TV (requires DV-capable TV) | Native Dolby Vision (plays directly on DV TVs) |
| **Dolby Vision P8.1 / P7** (non-DV TV, webOS 3, or DV Off) | Non-DV / webOS 3 | `Off` | Sends original file (Direct Play, no transcode) | Omits DV declaration; feeds HDR10 / SDR / HLG base layer | HDR10 (or SDR/HLG) base layer without re-encoding |
| **Dolby Vision Profile 5** (non-DV TV, webOS 3, or DV Off) | Non-DV / DV Off | `Off` | Transcodes or refuses (P5 has no HDR10 base layer) | Auto: plays server output. Force: refused (never plays green/purple) | Transcoded by Plex or refused (needs DV-capable TV for Direct Play) |
<!-- pipeline:video_dolby_vision:end -->

For profile details, Profile 7 conversion, and firmware-specific Dolby Vision quirks, see [Dolby Vision](dolby-vision.md).

### Subtitles

<!-- pipeline:subtitles:start -->
| Subtitle format | Mode | Route | Plex server | Płyń app | Result on TV |
| --- | --- | --- | --- | --- | --- |
| **SRT, WebVTT, ASS / SSA** (Direct Play, any sidecar on remux, or local embedded remux when LAN speed fits; 30 Mbps fallback if unmeasured) | No root / Dev Mode | `Standard` | No burn-in needed (video stays untouched) | Renders natively (`libass`); preserves ASS styles, fonts and signs | Crisp native overlay; stays Direct Play (HDR and Dolby Vision stay intact) |
| **PGS (Blu-ray) / VobSub (DVD)** (Direct Play on Standard engine) | No root / Dev Mode | `Standard` | No burn-in needed (video stays untouched) | Renders bitmap cues on TV (Experimental engine switches to Standard when selected) | Native bitmap overlay; stays Direct Play (gray dim works; color tint is ignored) |
| **Any selected subtitle on video re-encode** (or embedded track on remote / bandwidth-limited remux) | Server-side | `Transcode` | Burns selected subtitle into video (sidecars stay local on Direct Play and copy remux only) | Displays burned stream (video re-encode burns all selected subtitles) | Burned in by Plex server (may trigger full video re-encode remotely) |
<!-- pipeline:subtitles:end -->

For ASS/SSA font rendering and style controls, see [ASS & SSA subtitles](ass-subtitles.md) and [Playback settings](playback-settings.md).

## Playback engine: Standard vs Experimental (URI)

By default, Płyń uses the **Standard** engine (Płyń fetches and feeds streams to the TV's hardware decoder). Turning on **Settings → Video & playback → Playback engine → Experimental** (per profile) lets eligible original files play directly through LG's own URI media pipeline while keeping Płyń's player screen and controls.

<!-- pipeline:playback_engine:start -->
| File or setup | Capability | Engine setting | Pre-flight check | Active player | Result on TV |
| --- | --- | --- | --- | --- | --- |
| **Eligible original (`MKV`, `MP4`, `M4V`)** (native TV video & audio, no selected embedded or picture sub) | No root / Dev Mode, webOS 4–11 | `Experimental` | Passes codec, audio & DV checks (`Subtitles: Off` allowed even with embedded tracks) | TV's own URI pipeline (multi-audio checked via `sourceInfo`; 1 automatic fallback) | TV fetches & decodes directly; Płyń keeps its own player UI & controls |
| **TrueHD original** (incl. Atmos) | Root: `dts_restore_plus` (a `TRUEHD` row in the TV's codec table) | `Experimental` | Track fits the row's channel count, no selected embedded or picture sub | TV's own URI pipeline | Depends on the patch and sound output; without the row the play stays in Standard as AC-3 |
| **Dolby Vision Profile 7** (`MKV`, `MP4`, `M4V`) | Root: `dts_restore_plus` (a `TRUEHD` row in the TV's codec table), webOS 10.3+ | `Experimental` | Offered to the TV's player, whose demuxer the patch may have replaced | TV's own URI pipeline if it reports Dolby Vision; otherwise Standard, before the first picture | Dolby Vision, from the TV's player or as P8.1 from Standard |
| **Dolby Vision file with MKV (before webOS 10.3), Profile 7 before webOS 10.3 or without the `TRUEHD` row, or DV Off** | webOS 4–10.2 / P7 | `Experimental` | URI cannot match DV setting (MKV DV needs webOS 10.3+; URI cannot convert P7 or force base layer) | Stays in Standard engine | Correct Dolby Vision or base layer |
| **Selected embedded or picture subtitle** | No root / Dev Mode | `Experimental` | Selected subtitle stays local in Standard (an external text file is drawn by Płyń over Experimental) | Stays in Standard engine (`libass` / bitmap overlay) | Native subtitle overlay; stays Direct Play |
| **App-decoded DTS, over-wide DTS-HD, non-1× speed, or audio enhancements** (Force/recovery DTS, 7.1 DTS-HD on 6 ch TV, EDID-blocked DTS; Boost dialog / Normalize loudness) | No root / Dev Mode | `Experimental` | Needs Standard or server audio path | Stays in Standard engine | Standard engine handles playback |
| **Remux, transcode, HLS, relay, trailer, or webOS 12+** (or no video plane) | Standard only | `Experimental` | Outside URI admission rules (also Auto quality away from LAN) | Stays in Standard engine (URI start errors also fall back once) | Standard engine handles playback |
| **Receiver audio passthrough (AVR)** (DTS 5.1 core / High-bitrate eARC) | webOS 5–6 AVR | `Standard` | Requires Playback engine: Standard (Experimental disables receiver passthrough) | Standard engine + passthrough | Keep engine on Standard for AVR |

- **Admitted firmware:** webOS 4 (ACB) and webOS 5, 10, 11 (exported window) have device runs; webOS 6–9 are admitted between 5 and 10 without product runs. webOS 12+ (or sets with no video plane) stays in Standard; webOS 3 uses ACB if `libAcbAPI` is present but is untested.
- **Why a play stayed in Standard:** With Experimental on, `/tmp/plxnative-events.log` records the exact reason in one line: `uri: original declined (<reason>)`.
<!-- pipeline:playback_engine:end -->

See [Playback settings](playback-settings.md#playback-engine) and [URI mode notes](uri-mode.md) for per-firmware test details.

## Receiver audio passthrough (opt-in)

Most setups — TV speakers, Bluetooth, and Dolby Digital Plus (E-AC-3) Atmos soundbars — work best with **Receiver audio passthrough: Off** and the TV's **Digital Sound Output** set to **Auto** or **Pass Through**.

Turn on **Settings → Video & playback → Receiver audio passthrough** only if you connect an AV receiver over optical, HDMI ARC, or HDMI eARC on **webOS 5 or 6** (`liblxa` audio stack) and want raw DTS or lossless HD bitstreams, or a TrueHD receiver or soundbar over eARC on a rooted **webOS 26** set. It applies to original files with **Direct Play: Auto**, **Playback engine: Standard**, and **1×** speed.

<!-- pipeline:audio_passthrough:start -->
| Audio in file | TV / capability | Passthrough | Plex server | Płyń app | Sent to TV as | TV |
| --- | --- | --- | --- | --- | --- | --- |
| **DTS (48 kHz, up to 8 ch)** (optical or legacy ARC, webOS 5–6) | No root / Dev Mode | `DTS 5.1 core` | Sends as is | Wraps DTS 5.1 core packed as 48 kHz stereo PCM bursts | DTS 5.1 bursts (48 kHz stereo container) | Passes raw bursts (no TV decode) |
| **TrueHD, DTS-HD MA** (Atmos / DTS:X, webOS 6 eARC) | Root + `earc_route` | `High-bitrate eARC` | Sends as is | Sends lossless bitstream (leases `/dev/earc_route`, 8 ch 192 kHz) | Lossless HBR stream (8 ch, 192 kHz) | `earc_route` to eARC (bypasses LG mixer) |
| **TrueHD** (Atmos, webOS 26 eARC) | Root + `earc_route` | `High-bitrate eARC` | Sends as is | Sends lossless bitstream (leases `/dev/earc_route`, 8 ch 192 kHz) | Lossless HBR stream (8 ch, 192 kHz) | `earc_route` to eARC (bypasses LG mixer) |

- **AV Receiver:** On webOS 5 and 6, optical or legacy ARC receives a DTS 5.1 core bitstream. Rooted webOS 6 over eARC receives lossless TrueHD Atmos and DTS-HD MA / DTS:X; rooted webOS 26 receives lossless TrueHD Atmos.
<!-- pipeline:audio_passthrough:end -->

### DTS 5.1 core (optical / legacy ARC, no root)

Works on **webOS 5 and 6** without root (including Developer Mode). Set the TV's **Digital Sound Output** to **Pass Through** (or **Auto**) and select **DTS 5.1 core** in Płyń.

- Extracts the 5.1 core from 48 kHz DTS and DTS-HD tracks (up to 8 source channels) and sends it as 48 kHz PCM bursts that optical and legacy HDMI ARC receivers lock as DTS 5.1.
- Over HDMI **eARC**, webOS 6 flags PCM output as linear PCM, so eARC receivers treat those bursts as 2 ch LPCM rather than a DTS bitstream. Use **High-bitrate eARC** on rooted webOS 6 or leave passthrough **Off** over eARC (while High-bitrate eARC is active, plain DTS 5.1 stays on the standard path for the same reason).

### High-bitrate eARC setup (rooted webOS 6)

Sends lossless **TrueHD / Atmos** and **DTS-HD MA / DTS:X** over HDMI eARC on rooted webOS 6 TVs (`liblxa`). Płyń never bundles, downloads, or installs kernel modules — you install [`earc_route`](https://github.com/Mokto/earc_route) yourself on the TV. For webOS 26, see [the section below](#high-bitrate-earc-on-webos-26-rooted-truehd-only) first.

1. **TV settings:** Turn **eARC Support** on, set **Sound Out** to **HDMI (ARC) Device**, and set **Digital Sound Output** to **Pass Through**. Connect your AVR to the TV's eARC port.
2. **Install `earc_route` on the rooted TV:** Follow the [`earc_route` repository instructions](https://github.com/Mokto/earc_route) (`earc-route-hbr.sh install com.beb.plxnative` is the supported path; if loading manually with `insmod`, pass `es_ch=8 es_rate=192000 es_out=1`).
3. **Expose `/dev/earc_route` inside Płyń's webOS sandbox (SSH as root):**
   Each webOS app runs in its own jail (`/var/palm/jail/<app_id>/dev`). Even if `earc_route` is already loaded on the host for another app, Płyń needs `com.beb.plxnative` in the `apps` list (use `com.beb.plxnative.nightly` for Nightly or `com.beb.plxnative.debug` for debug builds):

```sh
D=/var/lib/webosbrew/earc-route-hbr
grep -qxF com.beb.plxnative "$D/apps" 2>/dev/null \
  || echo com.beb.plxnative >> "$D/apps"
sh "$D/earc-route-hbr.sh" refresh
sh "$D/earc-route-hbr.sh" status
```

Confirm `hbr: active` and `app.com.beb.plxnative=node` in the output, then fully close and reopen Płyń.

4. **Enable in Płyń:** Open **Settings → Video & playback** and set **Receiver audio passthrough** to **High-bitrate eARC**, with **Direct Play: Auto** and **Playback engine: Standard**.

### High-bitrate eARC on webOS 26 (rooted, TrueHD only)

webOS 26 (version 11.x) plays sound through `lgaudiosink` instead of `liblxa`. Płyń sends **TrueHD / Atmos** there; **DTS** and **DTS-HD** stay on the regular audio path, and **DTS 5.1 core** is not offered (it played as noise in the test below). Tested on one television, an OLED65G33LA on 11.2.0 with a Sonos Arc.

The TV settings and step 4 above are the same. The module and its device node differ:

1. **Load `earc_route` for your kernel.** Any loader that creates `/dev/earc_route` will do. The television above uses the one in [DTS Enabler (`dts_restore_plus`)](https://github.com/josippapez/dts_restore_plus).
2. **Create the node in Płyń's jail.** **Receiver audio passthrough** appears in Settings only when the node exists as Płyń starts. The device number can change when the television restarts, so read it each time. As root, after the module has loaded (`com.beb.plxnative.nightly` or `com.beb.plxnative.debug` for those builds):

```sh
JAIL=/var/palm/jail/com.beb.plxnative
ID=$(cat /sys/devices/virtual/misc/earc_route/dev)
rm -f "$JAIL/dev/earc_route"
mknod "$JAIL/dev/earc_route" c "${ID%%:*}" "${ID##*:}"
chmod 666 "$JAIL/dev/earc_route"
```

3. **Repeat it at boot** from a script in `/var/lib/webosbrew/init.d/`. Wait in the background until `/sys/devices/virtual/misc/earc_route/dev` exists, because the module may load later.

Fully close and reopen Płyń, then select **High-bitrate eARC**.

### Quick log check

Check `/tmp/plxnative-events.log` (or `/tmp/com.beb.plxnative.nightly/plxnative-events.log` for Nightly) right after trying a title, before reopening Płyń:

| Log line or symptom | Meaning & fix |
| --- | --- |
| `receiver passthrough: ... -> AC3 PLUS carrier` | Płyń requested High-bitrate eARC while preparing the stream (logged before `Load`). Check the lines that follow for any `HBR earc_route lease refused`, `KADP_AUDIO_FeedRenderer seam unavailable`, or `withdrawn` error before treating it as active. |
| `receiver passthrough: ... -> PCM 48000Hz 16bit 2ch` | Płyń prepared DTS 5.1 core passthrough (optical / legacy ARC). Check that no later `withdrawn` line follows. |
| `receiver passthrough: HBR unavailable — /dev/earc_route unavailable: os error 2` | `/dev/earc_route` is missing inside Płyń's sandbox jail (`/var/palm/jail/com.beb.plxnative/dev/earc_route`). Run the SSH `apps` + `refresh` commands above (on webOS 26, create the node) and reopen Płyń. |
| `receiver passthrough: HBR refused — earc_route ...` | The kernel module is loaded with the wrong parameters. Reload `earc_route` with `es_ch=8 es_rate=192000 es_out=1`. |
| `receiver passthrough: HBR earc_route lease refused (...)` or `KADP_AUDIO_FeedRenderer seam unavailable` | Opening the `/dev/earc_route` lease or arming the audio hook failed at `Load`; Płyń withdraws passthrough for that play and falls back to the standard path (or steps down to DTS 5.1 core if the TV also switched to optical). |
| `lgao feed hook: bypass start described as MAT` | webOS 26: the TV's sink is set up for the TrueHD carrier. `a field was REFUSED` after it means the firmware did not take the whole description: select `Off`. |
| `receiver passthrough: withdrawn (...)` | TV sound output is not suitable (e.g. TV speakers or simultaneous output) or changed mid-stream; Płyń switched to the standard path automatically. |
| DD+ / E-AC-3 Atmos sounds slow, deep, or drifts on a soundbar | TV **Digital Sound Output** is set to **PCM**. Switch it to **Auto** or **Pass Through** — see [Troubleshooting](troubleshooting.md#audio-is-slow-deep-or-drifting-out-of-sync-on-a-soundbar). |

## When playback falls back

When the television rejects an audio track or a passthrough requirement changes mid-stream, Płyń follows these recovery branches automatically:

<!-- pipeline:audio_fallbacks:start -->
- **TV refuses audio track before picture appears** (for example, DTS or TrueHD rejected by the TV's decoder):
  - **`Direct Play: Auto`**
    - *Plex server can convert:* converts audio only and playback continues. Remembered for the current app launch (immediately if the TV named the codec, or after 2 clean recoveries for an unnamed error like `601`).
    - *Server cannot convert (last resort, DTS only):* Płyń decodes DTS locally; surround is mixed to stereo (marked "played in stereo"). TrueHD is not decoded locally in release builds.
  - **`Force Direct Play`**
    - *Stereo DTS:* Płyń decodes locally to 2 ch PCM (48 kHz).
    - *Anything else (5.1+ DTS / TrueHD):* refused; the codec is named and Auto is offered.
- **`High-bitrate eARC` unavailable or TV sound output changes** (missing `/dev/earc_route` in Płyń's jail, wrong module params, or TV leaves eARC):
  - *Active output is optical (or non-HBR ARC), webOS 6:* steps down to DTS 5.1 core for 48 kHz DTS tracks.
  - *TV speakers, Bluetooth, or simultaneous output:* stops and reopens on the standard audio path so raw bitstream bursts never reach TV speakers.
  - *Note on plain DTS 5.1 over eARC:* stays on the standard path while High-bitrate eARC is active (see [DTS 5.1 core](#dts-51-core-optical--legacy-arc-no-root) above).
<!-- pipeline:audio_fallbacks:end -->

## Related guides

- [Playback settings](playback-settings.md) — Direct Play, Playback engine, Dolby Vision, and subtitle style controls.
- [Dolby Vision](dolby-vision.md) — Profiles 5, 7, and 8.1, container support, and firmware quirks.
- [ASS & SSA subtitles](ass-subtitles.md) — Native `libass` rendering and bundled fallback fonts.
- [Troubleshooting](troubleshooting.md) — Collecting logs, AV1/VP9 checks, and soundbar sync.
- [Technical playback routing trees](playback-routing.md) — Mermaid decision graphs mirroring Płyń's routing logic (for contributors).
