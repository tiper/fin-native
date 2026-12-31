# Playback routing decision trees

Engineering reference for Płyń's playback routing logic across audio, receiver passthrough, video codecs, Dolby Vision, and subtitles. For the user-facing format guide and setup instructions, see [Formats & audio](formats-and-audio.md).

## 1. Audio & receiver passthrough

Mirrors `rust-modules/media/src/route/decision.rs` and `rust-modules/media/src/route/receiver.rs`.

```mermaid
flowchart TD
    Track["Audio track in file"] --> Speed{"Playback speed == 1x?"}
    Speed -->|"No (speed != 1x)"| AppPcm["Plyn decodes & time-stretches to 2ch 48 kHz PCM"]
    Speed -->|"Yes (1x)"| Mode{"Direct Play setting"}

    Mode -->|"Disabled"| PmsConv["Plex remuxes / converts audio to AC-3 (up to 5.1)"]
    Mode -->|"Auto or Force"| CheckPT{"Receiver passthrough enabled? (Auto + Standard + liblxa, or lgaudiosink on webOS 26)"}

    CheckPT -->|"High-bitrate eARC + TrueHD / DTS-HD MA"| HbrGate{"eARC output + /dev/earc_route in jail + valid params?"}
    HbrGate -->|"Yes"| HbrOut["HBR eARC bitstream (8ch 192 kHz via KADP or libaabase carrier)"]
    HbrGate -->|"No (optical or ARC without earc_route + 48 kHz DTS)"| DtsCore
    HbrGate -->|"No (other)"| RegularPath

    CheckPT -->|"High-bitrate eARC + plain DTS 5.1 over eARC"| RegularPath
    CheckPT -->|"DTS 5.1 core + 48 kHz DTS (optical / legacy ARC)"| DtsCore["IEC 61937 DTS 5.1 core (48 kHz stereo PCM bursts)"]
    CheckPT -->|"Off or non-passthrough track"| RegularPath{"Track category / TV native decoder"}

    RegularPath -->|"AAC, AC-3, E-AC-3, stereo Opus, native/restored DTS"| TvDec["Pass compressed track to TV (DTS-HD uses core)"]
    RegularPath -->|"Stereo FLAC, ALAC, LPCM"| AppPcmExact["Plyn decodes locally to 2ch PCM (bit-exact <=48 kHz; >48 kHz resampled)"]
    RegularPath -->|"Unsupported by TV (TrueHD, stock webOS 5-7 DTS, surround PCM, MP3/Vorbis)"| FallbackMode{"Direct Play = Auto?"}

    FallbackMode -->|"Auto"| PmsConv
    FallbackMode -->|"Force"| ForceCheck{"Stereo DTS?"}
    ForceCheck -->|"Yes"| AppPcmLossy["Plyn decodes DTS locally to stereo 48 kHz S16 PCM"]
    ForceCheck -->|"No (5.1+ DTS / TrueHD / surround PCM)"| Refuse["Refused (codec named; switch to Auto)"]

    PmsConv --> TvDec
    TvDec --> RuntimeErr{"TV refuses audio before first frame?"}
    RuntimeErr -->|"No"| Playing["Playback active"]
    RuntimeErr -->|"Yes (Auto + server can convert)"| PmsConv
    RuntimeErr -->|"Yes (Auto + server cannot convert, DTS only)"| DtsLastResort["Plyn decodes DTS locally (surround mixed to stereo); TrueHD never decoded locally in release"]
    RuntimeErr -->|"Yes (Force)"| ForceCheck
```

## 2. High-bitrate eARC pre-flight

Mirrors `rust-modules/os/src/tv/sound.rs` (`probe_earc_route_logged`, `hbr_lease`) and `rust-modules/feed-starfish/src/native_load.rs`.

On webOS 26 (`lgaudiosink`) only TrueHD enters this tree (`ReceiverOffer::TrueHdHbr`); every DTS track takes the standard audio path. The seam there is libaabase's `module_appsrc_push_data` / `module_appsrc_push_event` (`src/lgao_feed.c`), and the lease value is 1.

```mermaid
flowchart TD
    Start["Play TrueHD / Atmos or DTS-HD MA / DTS:X"] --> C1{"HBR eARC + Direct Play Auto + Engine Standard + 1x?"}
    C1 -->|"No"| Std1["Standard audio path (passthrough inactive)"]
    C1 -->|"Yes"| C2{"Active TV sound output == external_arc?"}
    C2 -->|"No (optical)"| StepDown["Step down to DTS 5.1 core (48 kHz DTS) or standard path"]
    C2 -->|"No (TV speakers / BT / simultaneous)"| Std2["Reopen on standard path (never send raw bursts to speakers)"]
    C2 -->|"Yes"| C3{"/dev/earc_route exists inside /var/palm/jail/<app_id>/dev?"}
    C3 -->|"No (HBR unavailable: os error 2)"| FixJail["Add app ID to earc-route-hbr/apps and run refresh"]
    C3 -->|"Yes"| C4{"Sysfs module params: es_ch=8, es_rate=192000, es_out=1?"}
    C4 -->|"Wrong values (HBR refused)"| FixParams["Reload earc_route with es_ch=8 es_rate=192000 es_out=1"]
    C4 -->|"Valid (or sysfs unreadable from jail)"| C5{"Audio seam + lease write (liblxa: KADP_AUDIO_FeedRenderer, 2; lgaudiosink: libaabase, 1)?"}
    C5 -->|"Failed"| Std2
    C5 -->|"Armed"| Lock["AVR locks TrueHD Atmos / DTS-HD MA / DTS:X over eARC"]
```

## 3. Video, Dolby Vision & subtitles

Mirrors `rust-modules/media/src/route/plan.rs`, `rust-modules/media/src/route/decision.rs`, `rust-modules/media/src/route/uri_preflight.rs`, `docs/dolby-vision.md`, `docs/playback-settings.md`, and `docs/ass-subtitles.md`.

```mermaid
flowchart TD
    File["Video + Subtitles"] --> VideoCodec{"Video codec & profile"}

    VideoCodec -->|"AV1 on TV without AV1 decoder"| Transcode["Plex transcodes video"]
    VideoCodec -->|"VP9 10-bit on webOS 5+ (or VP9 unsupported)"| Transcode

    VideoCodec -->|"Dolby Vision P5"| Dv5Check{"DV-capable TV (webOS 4+) and DV = Auto?"}
    Dv5Check -->|"Yes"| DvNative["Direct Play with DV declaration (Standard, or Experimental URI on MP4/M4V or webOS 10.3+ MKV with no selected embedded or picture sub — see Section 4)"]
    Dv5Check -->|"No (non-DV / webOS 3 / DV Off)"| Dv5Fallback{"Direct Play = Auto?"}
    Dv5Fallback -->|"Auto"| Transcode
    Dv5Fallback -->|"Force"| Dv5Refuse["Refused (P5 has no HDR10 base layer; never plays green/purple)"]

    VideoCodec -->|"Dolby Vision P8.1"| Dv8Check{"DV-capable TV (webOS 4+) and DV = Auto?"}
    Dv8Check -->|"Yes"| DvNative
    Dv8Check -->|"No"| HdrBase["Direct Play HDR10 / SDR / HLG base layer (no DV declaration)"]

    VideoCodec -->|"Dolby Vision P7 (Blu-ray MEL/FEL)"| Dv7Check{"DV-capable TV (webOS 4+) and DV = Auto?"}
    Dv7Check -->|"Yes"| Dv7Conv["Plyn converts P7 -> P8.1 in app (FEL residual dropped) -> Native DV. Experimental on a dts_restore_plus set (webOS 10.3+): offered to the TV's player — see Section 4"]
    Dv7Check -->|"No"| HdrBase

    VideoCodec -->|"HEVC / H.264 / HDR10 / HLG / supported AV1 or VP9 (10-bit VP9 webOS 4 only)"| Engine{"Engine = Experimental?"}
    Engine -->|"Yes: MKV/MP4/M4V, webOS 4-11, no selected embedded or picture subtitle (multi-audio verified via sourceInfo)"| Uri["LG URI player (1 automatic fallback to Standard)"]
    Engine -->|"No (or ineligible)"| Standard["Standard engine Direct Play (runtime refusal e.g. Hi10P recovers via Plex in Auto)"]

    DvNative --> Subs{"Subtitles selected?"}
    Dv7Conv --> Subs
    HdrBase --> Subs
    Standard --> Subs

    Subs -->|"SRT / WebVTT / ASS / SSA (Direct Play, any sidecar on copy remux, or local embedded remux when LAN speed fits; 30 Mbps fallback if unmeasured)"| Libass["Plyn renders natively via libass (keeps Direct Play & HDR/DV)"]
    Subs -->|"PGS / VobSub (Direct Play on Standard)"| Bitmap["Plyn renders bitmap overlay (keeps Direct Play)"]
    Subs -->|"None"| Done["Native hardware video output"]

    Transcode --> Burn["Video re-encode burns every selected subtitle (sidecars included) on Plex server"]
```

## 4. Playback engine: Standard vs Experimental (URI)

Mirrors `rust-modules/media/src/route/uri_preflight.rs`, `rust-modules/media/src/route/plan.rs` (`OriginalRequest`), `rust-modules/src/app/adapters/backends.rs` (`ProductQualifier`), and `rust-modules/play-uri/src/backend.rs` (`EXPORTED_STRATA`).

```mermaid
flowchart TD
    Play["Play request"] --> OptIn{"Playback engine == Experimental?"}
    OptIn -->|"No (Standard, default)"| Std["Standard engine (Receiver passthrough eligible)"]
    OptIn -->|"Yes (disables Receiver passthrough)"| Fw{"Firmware admitted?"}

    Fw -->|"VP_EXPORTED major 12+ / unknown, or VP_NONE (NoDisplayEvidence)"| StdLog["Stay in Standard (logs uri: original declined)"]
    Fw -->|"VP_ACB (webOS 4; untested on 3) or VP_EXPORTED webOS 5-11 (EXPORTED_STRATA)"| Orig{"Original MKV/MP4/M4V + 1x + no relay/preview/enhancements + quality allows original?"}

    Orig -->|"No"| StdLog
    Orig -->|"Yes"| SubGate{"Embedded, picture or burned subtitle selected?"}
    SubGate -->|"Yes"| StdLog
    SubGate -->|"No (None, Subtitles: Off, or an external text file, drawn by Plyn)"| StdVerdict{"StandardDirectPlay (TV video, TV native audio, DV, container)?"}

    StdVerdict -->|"No (incl. app-decoded lossy DTS or wider-than-TV DTS-HD in Auto)"| StdLog
    StdVerdict -->|"Yes"| DvDts{"DV file with (DV Off, MKV < webOS 10.3, or P7 before webOS 10.3 or without a TRUEHD row), or EDID-blocked DTS?"}
    DvDts -->|"Yes"| StdLog
    DvDts -->|"No"| UriLoad["LG URI pipeline Load (subtitle.show=false when Off)"]

    UriLoad --> MultiAudio{"Multi-audio sourceInfo match?"}
    MultiAudio -->|"Absent / unmatched / ambiguous"| Fallback["1 automatic handoff to Standard engine"]
    MultiAudio -->|"Matched (or single audio)"| UriErr{"URI start / playback failure?"}
    UriErr -->|"Yes (first failure)"| Fallback
    UriErr -->|"No"| UriPlay["TV URI pipeline active (Plyn keeps player UI & controls)"]
```
