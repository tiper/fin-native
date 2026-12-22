# Formats & audio

How Płyń routes audio, video, Dolby Vision, and subtitles on LG webOS TVs — what plays directly on the TV, when the Plex server steps in, and how to set up receiver passthrough.

Where to find these settings in Płyń: **Settings → Video & playback** (`Direct Play`, `Dolby Vision`, `Playback engine`, and `Receiver audio passthrough`). Every setting is saved per Plex Home profile.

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
| **TrueHD (without HBR eARC)** (incl. TrueHD Atmos) | No root / Dev Mode | `Auto` | Converts to AC-3 (keeps up to 5.1; Atmos dropped) | Passes through | AC-3 | TV decodes it |
| **MP3, Vorbis, other** (unsupported by TV pipeline) | No root / Dev Mode | `Auto` | Converts to AC-3 or compatible stereo | Passes through | AC-3 | TV decodes it |
| **TrueHD, DTS 5.1+, surround PCM** (TV cannot decode it) | No TV decoder | `Force` | — | Not played (codec is named): Force never asks Plex to convert and never mixes surround down to stereo. Use Auto. | — | — |

- **Sound out (speakers, optical, HDMI ARC / eARC, Bluetooth):** Follows the TV's **Digital Sound Output** setting. For DD+ / E-AC-3 Atmos on a soundbar, use **Auto** or **Pass Through** (not **PCM**).
- **Receivers (AVR):** TV-decoded audio follows the TV's Digital Sound Output setting. App-decoded PCM stays 2 ch PCM.
- **Sync:** Płyń compensates for typical LG PCM lead (~0.4 s depending on output) to keep audio in sync with picture.
- **Playback speed other than 1×:** Any audio track on any route is decoded and time-stretched in Płyń to 2 ch 48 kHz PCM.
- **Direct Play: Disabled:** Skips original-file Direct Play altogether; Plex remuxes or transcodes the stream.
<!-- pipeline:audio_standard:end -->

## Video, Dolby Vision & subtitles

### Video codecs

<!-- pipeline:video_codecs:start -->
| Video format | TV / capability | Direct Play | Plex server | Płyń app | Result on TV |
| --- | --- | --- | --- | --- | --- |
| **HEVC / H.264 8-bit · HDR10 / HLG** (MKV, MP4, M4V) | No root / Dev Mode | `Auto` | Sends original file (Direct Play) | Standard or Experimental engine (Experimental on webOS 4–11 with no selected sub) | Native hardware decode (full resolution with HDR10 / HLG) |
| **H.264 10-bit (anime Hi10P)** (10-bit AVC profile) | No HW decoder | `Auto` | Transcodes if server or TV refuses (not pre-filtered by client profile) | Auto recovers via Plex transcode (Force cannot add a hardware decoder) | Recovers via server transcode (LG TVs lack a hardware 10-bit H.264 decoder) |
| **AV1** (depends on TV generation) | Newer LG SoC | `Auto` | Direct Play if supported; otherwise server transcodes | Checks TV hardware capability (older LG sets lack AV1 decode) | Native on newer LG; transcoded on older |
| **VP9 (8-bit and 10-bit)** (10-bit VP9 is webOS 4 only) | webOS 4 for 10-bit | `Auto` | Direct Play if supported (10-bit VP9 transcoded on webOS 5+) | Routes by webOS capability | Native 8-bit; 10-bit Direct Play on webOS 4 only |
<!-- pipeline:video_codecs:end -->

**About the Experimental playback engine:** In **Settings → Video & playback → Playback engine**, **Experimental** hands eligible original files (`MKV`, `MP4`, or `M4V` with no selected subtitle; multi-audio originals are verified against the TV's `sourceInfo` and fall back to Standard if unmatched or ambiguous) directly to LG's URI player. It is tested on webOS 4, 5, 10, and 11 (webOS 6–9 are admitted without device runs). LG's URI Matroska demuxer does not pass Dolby Vision before webOS 10.3. Turning on **Experimental** disables **Receiver audio passthrough** — keep **Playback engine** on **Standard** if you use passthrough. If URI fails to start, Płyń falls back once automatically to **Standard**. See [Playback settings](playback-settings.md#playback-engine) for the full list of conditions.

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
- **`HBR eARC` unavailable or TV sound output changes** (missing `/dev/earc_route` in Płyń's jail, wrong module params, or TV leaves eARC):
  - *Active output is optical (or non-HBR ARC):* steps down to DTS 5.1 core for 48 kHz DTS tracks.
  - *TV speakers, Bluetooth, or simultaneous output:* stops and reopens on the standard audio path so raw bitstream bursts never reach TV speakers.
  - *Note on plain DTS 5.1 over eARC:* while High-bitrate eARC is active, plain DTS 5.1 stays on the standard path (native decode if restored, else AC-3) because webOS 6 flags PCM bursts over eARC as 2 ch LPCM.
<!-- pipeline:audio_fallbacks:end -->

## Receiver audio passthrough (opt-in)

Most setups — TV speakers, Bluetooth, and Dolby Digital Plus (E-AC-3) Atmos soundbars — work best with **Receiver audio passthrough: Off** and the TV's **Digital Sound Output** set to **Auto** or **Pass Through**.

Turn on **Settings → Video & playback → Receiver audio passthrough** only if you connect an AV receiver over optical, HDMI ARC, or HDMI eARC on **webOS 5 or 6** (`liblxa` audio stack) and want raw DTS or lossless HD bitstreams. It applies to original files with **Direct Play: Auto**, **Playback engine: Standard**, and **1×** speed.

<!-- pipeline:audio_passthrough:start -->
| Audio in file | TV / capability | Passthrough | Plex server | Płyń app | Sent to TV as | TV |
| --- | --- | --- | --- | --- | --- | --- |
| **DTS (48 kHz, up to 8 ch)** (optical or legacy ARC, webOS 5–6) | No root / Dev Mode | `DTS core` | Sends as is | Wraps DTS 5.1 core packed as 48 kHz stereo PCM bursts | DTS 5.1 bursts (48 kHz stereo container) | Passes raw bursts (no TV decode) |
| **TrueHD, DTS-HD MA** (Atmos / DTS:X, webOS 6 eARC) | Root + `earc_route`, Experimental | `HBR eARC` | Sends as is | Sends lossless bitstream (leases `/dev/earc_route`, 8 ch 192 kHz) | Lossless HBR stream (8 ch, 192 kHz) | `earc_route` to eARC (bypasses LG mixer) |

- **AV Receiver:** Optical or legacy ARC receives a DTS 5.1 core bitstream. Rooted webOS 6 over eARC receives lossless TrueHD Atmos and DTS-HD MA / DTS:X.
<!-- pipeline:audio_passthrough:end -->

### DTS 5.1 core (optical / legacy ARC, no root)

Works on **webOS 5 and 6** without root (including Developer Mode). Set the TV's **Digital Sound Output** to **Pass Through** (or **Auto**) and select **DTS 5.1 core** in Płyń.

- Extracts the 5.1 core from 48 kHz DTS and DTS-HD tracks (up to 8 source channels) and sends it as 48 kHz PCM bursts that optical and legacy HDMI ARC receivers lock as DTS 5.1.
- Over HDMI **eARC**, webOS 6 flags PCM output as linear PCM, so eARC receivers treat those bursts as 2 ch LPCM rather than a DTS bitstream. Use **High-bitrate eARC** on rooted webOS 6 or leave passthrough **Off** over eARC.

### High-bitrate eARC setup (rooted webOS 6)

Sends lossless **TrueHD / Atmos** and **DTS-HD MA / DTS:X** over HDMI eARC on rooted webOS 6 TVs (`liblxa`). Płyń never bundles, downloads, or installs kernel modules — you install [`earc_route`](https://github.com/Mokto/earc_route) yourself on the TV.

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

### Quick log check

Check `/tmp/plxnative-events.log` (or `/tmp/com.beb.plxnative.nightly/plxnative-events.log` for Nightly) right after trying a title, before reopening Płyń:

| Log line or symptom | Meaning & fix |
| --- | --- |
| `receiver passthrough: ... -> AC3 PLUS carrier` | Płyń requested High-bitrate eARC while preparing the stream (logged before `Load`). Check the lines that follow for any `HBR earc_route lease refused`, `KADP_AUDIO_FeedRenderer seam unavailable`, or `withdrawn` error before treating it as active. |
| `receiver passthrough: ... -> PCM 48000Hz 16bit 2ch` | Płyń prepared DTS 5.1 core passthrough (optical / legacy ARC). Check that no later `withdrawn` line follows. |
| `receiver passthrough: HBR unavailable — /dev/earc_route unavailable: os error 2` | `/dev/earc_route` is missing inside Płyń's sandbox jail (`/var/palm/jail/com.beb.plxnative/dev/earc_route`). Run the SSH `apps` + `refresh` commands above and reopen Płyń. |
| `receiver passthrough: HBR refused — earc_route ...` | The kernel module is loaded with the wrong parameters. Reload `earc_route` with `es_ch=8 es_rate=192000 es_out=1`. |
| `receiver passthrough: HBR earc_route lease refused (...)` or `KADP_AUDIO_FeedRenderer seam unavailable` | Opening the `/dev/earc_route` lease or arming the audio hook failed at `Load`; Płyń falls back to the standard path (or DTS 5.1 core on optical). |
| `receiver passthrough: withdrawn (...)` | TV sound output is not suitable (e.g. TV speakers or simultaneous output) or changed mid-stream; Płyń switched to the standard path automatically. |
| DD+ / E-AC-3 Atmos sounds slow, deep, or drifts on a soundbar | TV **Digital Sound Output** is set to **PCM**. Switch it to **Auto** or **Pass Through** — see [Troubleshooting](troubleshooting.md#audio-is-slow-deep-or-drifting-out-of-sync-on-a-soundbar). |

## Related guides

- [Playback settings](playback-settings.md) — Direct Play, Playback engine, Dolby Vision, and subtitle style controls.
- [Dolby Vision](dolby-vision.md) — Profiles 5, 7, and 8.1, container support, and firmware quirks.
- [ASS & SSA subtitles](ass-subtitles.md) — Native `libass` rendering and bundled fallback fonts.
- [Troubleshooting](troubleshooting.md) — Collecting logs, AV1/VP9 checks, and soundbar sync.
- [Technical playback routing trees](playback-routing.md) — Mermaid decision graphs mirroring Płyń's routing logic (for contributors).
