# Third-party notices

This file accompanies the **FinNative** application package (`io.github.tiper.finnative`), an
unofficial native Jellyfin client for LG webOS televisions. FinNative is a modified version of
**Płyń**, formerly PlxNative (<https://github.com/plyn-tv/plyn>), Copyright (c) 2026 Gleb Linnik and
contributors; FinNative's changes are Copyright (c) 2026 Tiago. Both are distributed under
GPL-3.0-or-later (see `LICENSE`; the brand reservation and the non-affiliation statements are in
`TRADEMARKS.md`, alongside it in both the repository and this package). FinNative's source is at
<https://github.com/tiper/fin-native>.

Where this file says **PlxNative** (now Płyń), it means that engine, which FinNative ships whole: everything
said here about PlxNative's binary, libraries and releases holds for FinNative's package and its
releases too. Code FinNative takes from other Jellyfin clients is in section 2.10.

The file is organised by **relationship**. Both the applicable license and the actual
relationship affect obligations; dynamic linking is not a blanket exemption:

1. **Redistributed in this package** — third-party code or assets that are physically inside the
   files you received (compiled into the `plxnative` binary, embedded in it, or shipped beside
   it). These carry real attribution obligations, discharged here and in `licenses/`.
2. **Dynamically linked, not redistributed** — libraries that already exist on your television
   and are loaded at run time by SONAME. No copy of them is contained in this package.
3. **Not determined** — components we could not establish a licence for, listed as unknown
   rather than guessed.

Full licence texts are **not** repeated inline. They are in the `licenses/` directory of this
package; the exact required contents of that directory are listed in section 5.

---

## 1. LGPL-2.1 components and your right to modify and replace them

Two different situations, and the difference matters for what we owe you.

### 1.1 FFmpeg — **redistributed inside this package**

PlxNative **ships its own build of FFmpeg**. Earlier releases linked against the television's copy;
they no longer do, because the TV's version moves with the firmware (libavformat 55, 57, 58, 59 and
60 across webOS 2 to 11) and the components compiled into it cannot be determined from outside.

| Shipped file | Upstream | Licence |
|---|---|---|
| `libavutil-plx.so.61`, `libswresample-plx.so.7`, `libavcodec-plx.so.63`, `libavformat-plx.so.63` | FFmpeg **9.1**, unmodified | LGPL-2.1-or-later |

**These libraries are covered by the GNU Lesser General Public License, version 2.1 or later.** A
complete copy of that licence is supplied with this package at `licenses/LGPL-2.1.txt`.

**Complete corresponding source.** The exact upstream tarball these were built from —
`ffmpeg-9.1.tar.xz`, sha256 `1a4d394ae63d190a526cd052eb4415c156b5c5e2df37efab41a7de0b8fde2433`,
from <https://ffmpeg.org/releases/> — is attached to every PlxNative release alongside the `.ipk`.
The sources are **unmodified**: no patches are applied. The complete configure invocation that
produced them, including every enabled component, is `ci/build-ffmpeg.sh` in the PlxNative
repository, which is also attached to each release. The attached script takes the version, the
digest and the tarball from its environment, so it needs no network and none of the manifest
tooling: from a checkout of the release's tag (or its source bundle), with the attached tarball,
`FFMPEG_VERSION=9.1 FFMPEG_SHA256=1a4d394ae63d190a526cd052eb4415c156b5c5e2df37efab41a7de0b8fde2433 FFMPEG_TARBALL=/path/to/ffmpeg-9.1.tar.xz ci/build-ffmpeg.sh`
(the script also reads the checkout's `ci/arm-cc.py` and `ci/check-link-evidence.py`, which it
has always done).

**Configuration.** Built with `--disable-everything` plus an explicit component list, **without**
`--enable-gpl`, `--enable-version3` or `--enable-nonfree`, so no GPL-licensed or non-free FFmpeg
component is present. Only demuxers, parsers, bitstream filters, *subtitle* decoders and the
LGPL audio decoders the app runs itself are enabled — video and, in the ordinary case, audio are
decoded by the television's hardware, not by FFmpeg. FLAC, ALAC and LPCM are decoded by the app
because the television's player has no input for them; the result is fed to it as PCM. The DTS core is decoded by the app (`dca`) where Force Direct Play has no native path for it or a refused open falls back to it. The one external library enabled is **zlib**,
the television's own `libz.so.1` (not redistributed — see section 3), which the Matroska demuxer
needs to inflate compressed subtitle tracks.

**FinNative's additions.** FinNative's FFmpeg also enables the `ac3` encoder (Settings > Playback >
Convert audio) and libswresample, which ship beside the three libraries above, and it also decodes
TrueHD, Opus, Vorbis and further PCM formats in the app so that it can re-encode them to AC3. All of
it is LGPL-2.1-or-later, built from the same unmodified FFmpeg source.

**You may modify and replace them.** They are ordinary shared libraries, loaded at run time by
`dlopen` from the application's own directory; no FFmpeg code is linked into the `plxnative`
executable. Build your own from the source above and put it in the app directory under the same
file name, and PlxNative will load yours instead, with no change to the application. The `-plx`
suffix in the file names exists so these cannot be confused with — or accidentally replace — the
television's own FFmpeg; it denotes nothing about their content, which is stock upstream.

One disclosure, so the claim is not overstated: the application reads FFmpeg struct fields at
byte offsets fixed for the ABI of the versions above, and refuses to demux at all if the library
it loads reports different majors. A replacement built from the same upstream release works; one
built from a different release will be declined rather than misread.

### 1.2 Native ASS rendering — redistributed inside this package

`libass-plx.so.0` contains the PlxNative facade and this pinned, statically linked stack.
The macOS simulator uses the same sources in `libass-plx.0.dylib`; the Linux simulator
uses `libass-plx-host.so.0`. The Tizen packages carry the same library too, as
`res/libass-plx.so.0` (armv7, the same cross build as this package's) or `res/libass-plx-host.so.0`
(the emulator package, the Linux host build): section 2.8.

| Component | Version | Licence |
|---|---|---|
| libass | 0.17.5 | ISC (`licenses/libass-ISC.txt`) |
| FreeType | 2.15.0 | Elected FreeType License; contributed MIT and Zlib code (`licenses/FreeType.txt`, `licenses/Zlib.txt`) |
| FriBidi | 1.0.18 | LGPL-2.1-or-later (`licenses/LGPL-2.1.txt`) |
| HarfBuzz | 15.2.0 | Old MIT (`licenses/HarfBuzz-Old-MIT.txt`) |
| libunibreak | 8.0.1 | zlib (`licenses/libunibreak-Zlib.txt`) |

Portions of this software are copyright © 2026 The FreeType Project
(https://freetype.org). All rights reserved. Its built-in gzip reader contains
zlib 1.3.1, Copyright (C) 1995-2024 Jean-loup Gailly and Mark Adler. FriBidi is
Copyright (C) 1999, 2000, 2017-2019 Dov Grobgeld; 2001, 2002, 2004, 2005 Behdad Esfahbod;
2004 Sharif FarsiWeb, Inc.; and other contributors;
the complete per-file notices accompany its source. libunibreak is Copyright (C) Wu Yongwei,
Tom Hacohen, Petr Filipsky and Andreas Roever; its licence file is the upstream `LICENCE`,
verbatim. The library is used unaltered.
libass and HarfBuzz copyright notices are retained in their licence files above.

The exact upstream archives, checksums and licences are recorded in
`ci/dependencies.json`. Each versioned PlxNative source release contains all
five archives, the facade (`src/ass.c`, `src/ass_fonts.c`, `src/ass_text.c`, `src/ass_internal.h`,
`include/ass.h`), its complete build recipe (`ci/build-libass.sh`, `ci/build-libass.py`) and the
one local patch to libass. **libass carries that local patch; every other archive is unmodified.**
`ci/patches/libass-0001-grow-font-faces.patch` replaces the fixed table of ten font faces that
libass keeps for each font (`ASS_FONT_MAX_FACES`) with arrays that grow on demand, so a subtitle
track that uses many scripts is not cut off at the tenth face. It touches `libass/ass_font.c` and
`libass/ass_font.h` only, is applied to the pinned, checksum-verified libass 0.17.5 release by
`ci/build-libass.py` (which fails the build unless the files then match the digests pinned in
`ci/dependencies.json`), and is released under libass's own ISC licence.
The library is built without system font providers or external font-library
dependencies. FreeType's optional external compression/image libraries are disabled;
HarfBuzz uses FreeType and its built-in Unicode data, without ICU or platform shapers.

You may modify and rebuild the complete library, including FriBidi, using the
matching source release, then replace `libass-plx.so.0` in the app directory (in a Tizen
package the app directory is `res/`; that package is signed, so the replaced library goes into a
package you build and sign yourself, `docs/tizen.md`). The
application loads that file by absolute path and checks the PlxNative facade ABI.
This distribution supplies source for the entire combined library, including the
GPL-3.0-or-later facade, so recipients can rebuild and relink it. No library in this
stack is taken from, or installed into, the television's firmware.

### 1.3 Libraries provided by your television

PlxNative also links dynamically against the following libraries (glibc/GLib are
**LGPL-2.1-or-later**; libcurl is **curl** licensed), which are
part of your television's own system software and are **not** distributed by us:

| Library | Version on this webOS 4.5 build | SONAME(s) the app requests |
|---|---|---|
| GLib | 2.48.2 | `libglib-2.0.so.0` |
| GNU C Library (glibc) | 2.24 | `libc.so.6`, `libm.so.6`, `libpthread.so.0`, `librt.so.1`, `libdl.so.2`, `ld-linux.so.3` |
| libcurl | 7.x | `libcurl.so.4` or `libcurl.so.5` (whichever the firmware provides) |

libcurl uses the curl license, not LGPL; its distinct grant is listed in section 3.
For these libraries, PlxNative uses the ordinary shared-library mechanism (LGPL-2.1 §6(b)): no code from
them is copied into the executable, and the dynamic loader resolves them at run time against the
television's own `/usr/lib`. To use your own build, install an interface-compatible library under
the same SONAME. The GPL-3.0-or-later terms under which PlxNative is distributed permit modification of the
application for your own use and reverse engineering for debugging such modifications.

One further disclosure: small fragments of glibc's own startup and compatibility code **are**
statically linked into `plxnative` by the toolchain (`crt1.o` and objects from `libc_nonshared.a`
— this is why the binary defines `_start`, `__libc_csu_init`, `__libc_csu_fini`, `fstat64`,
`lstat64`, `fstatat64`). They are covered by the same LGPL-2.1 notice and licence copy above.
Whether those particular files additionally carry glibc's linking exception was **not verified**
for the NDK build used here.

---

## 2. Redistributed in this package

### 2.1 Pinned C source, fetched at build time and compiled into `plxnative`

**nanosvg** and **nanosvgrast** — Copyright (c) 2013-14 Mikko Mononen <memon@inside.org>
Licence: **Zlib** (`licenses/Zlib.txt`). The headers are not kept in this repository: `ci/dependencies.json` pins the upstream commit
(github.com/memononen/nanosvg) and the sha256 of each file, `ci/deps.py` fetches and verifies them,
and they are not altered.
The upstream headers credit, and we reproduce, the following derivations:

- The SVG parser is based on **Anti-Grain Geometry 2.4** SVG example — Copyright (C) 2002-2004
  Maxim Shemanarev (McSeem).
- Arc calculation code is from **canvg** (https://code.google.com/p/canvg/).
- Bounding-box calculation is based on the method described at blog.hackers-cafe.net.
- The polygon rasterizer is heavily based on the **stb_truetype** rasterizer by Sean Barrett
  (http://nothings.org/).

### 2.2 Icon artwork embedded in `plxnative`

The following SVG icons are compiled into the binary. All are visually modified from upstream
(stroke width and/or colour); modifications are stated where the licence requires it.

**Google Material Design Icons** — the `person` and `group` icons (`assets/icons/user.svg`,
`assets/icons/group.svg`)
Copyright Google LLC. Licence: **Apache License 2.0** (`licenses/Apache-2.0.txt`).
*Modified*: the transparent bounding-box path was removed and an explicit white fill added.
The upstream repository contains no `NOTICE` file, so no NOTICE content is propagated.

**Feather Icons** — the `delete` icon (`assets/icons/backspace.svg`)
Copyright (c) 2013-2023 Cole Bemis. Licence: **MIT** (`licenses/MIT.txt`).
*Modified*: stroke width 2 → 2.2, stroke colour set to white.
The three chevron icons (`chevron.svg`, `chevron-down.svg`, `chevron-up.svg`) use the same vertex
coordinates as Feather's `chevron-right` / `chevron-down` / `chevron-up`, re-expressed as paths
at stroke width 3. Whether that constitutes derivation or independent authorship of trivial
geometry was **not established**; they are credited here out of caution under the same notice.

**Heroicons** — the `check` icon (`assets/icons/check.svg`)
Copyright (c) Tailwind Labs, Inc. Licence: **MIT** (`licenses/MIT.txt`).
The path data `M5 13l4 4L19 7` on a 24×24 grid is identical to Heroicons v1
`optimized/outline/check.svg` (confirmed against upstream). *Modified*: stroke width 2 → 3,
stroke colour set to white.

The remaining icons in the application are original work by the PlxNative author. See section 4
for a trademark note that applies to some of them.

### 2.3 Fonts

**Inter** — `appfont.ttf`, `appfont-bold.ttf`
(`appfont-bold.ttf` also answers to the family name "PlxSubs", added as a name record.)
Copyright 2016 The Inter Project Authors (https://github.com/rsms/inter), per the fonts' own
name table; the licence file shipped with this package states "Copyright 2020". Version
4.001 (git-66647c0bb).
Licence: **SIL Open Font License 1.1** — the full text ships in this package as `OFL.txt`.
*Modified*: these are static instances cut from the Inter variable font at weight 400 / 700 and
optical size 18, with tabular figures frozen and a legacy `kern` table synthesised. Inter's
copyright statement declares **no Reserved Font Name**, so OFL §3 imposes no rename and the
family name "Inter" is retained. The fonts also carry the upstream trademark statement
"Inter UI and Inter is a trademark of rsms."

**Noto Sans CJK KR** — `appfont-cjk.ttf`
Copyright © 2014-2021 Adobe (https://www.adobe.com/), per the font's own name table. Version
2.004, from `github.com/notofonts/noto-cjk` release `Sans2.004`, asset
`Sans/Variable/TTF/NotoSansCJKkr-VF.ttf`.
Licence: **SIL Open Font License 1.1** — the same text that ships in this package as `OFL.txt`.
The licence body distributed with Noto CJK and the one distributed with Inter are identical; only
their copyright headers differ, and both copyright statements are reproduced here and inside each
font's own name table (IDs 0, 7, 13 and 14).
*Modified*: this is a static instance cut from the variable font at weight 400, with the `GSUB`,
`GPOS`, `GDEF`, `BASE`, `DSIG`, `vhea` and `vmtx` tables removed — all of them unreadable by
SDL2_ttf 2.0.x, which performs no shaping and no vertical layout. **No codepoint was removed**:
all 44810 ship. The recipe is `tools/cut-noto-cjk.py`, which pins the input by sha256.
The Reserved Font Name declared by this font's copyright statement is **"Source"** (Noto Sans CJK
derives from Adobe's Source Han Sans), which this package does not use, so OFL §3 imposes no
rename and the family name "Noto Sans CJK KR" is retained. The font also carries the upstream
trademark statement "Source is a trademark of Adobe in the United States and/or other countries."

*Why it ships:* it is the second link of the application's font fallback chain. Inter covers no
Hangul, Kana or Han, so without this face every Korean, Japanese and Chinese title in a Plex
library renders as empty boxes. See `rust-modules/gfx/src/text.rs` for the chain and
`rust-modules/src/fontcov.rs` for the coverage each face is required to have.

**Noto Sans <script> Bold** — `fonts/subs/NotoSans<Script>-Bold.ttf` (source: `pkg/fonts/subs/`),
22 faces: Thai, Lao, Khmer, Myanmar, Devanagari, Bengali, Gurmukhi, Gujarati, Tamil, Telugu,
Kannada, Malayalam, Sinhala, Oriya, Tibetan, Arabic, Hebrew, Thaana, Georgian, Armenian,
Ethiopic and Canadian Aboriginal. They are the faces the subtitle renderer (libass) draws those
scripts with; the application's own UI text chain does not use them.
Copyright 2022 The Noto Project Authors (https://github.com/notofonts/<script>) for each face,
except Hebrew (2024), Bengali (2025) and Tibetan ("Copyright 2015 Google Inc. All Rights
Reserved."), per each font's own name table (ID 0). Sources: the unhinted Bold TrueType files of
`github.com/notofonts/notofonts.github.io` at commit `5c3913063bb189df4edc94b766584dfb4c04a187`,
and for Tibetan the archived file of `github.com/googlefonts/noto-fonts` at commit
`ffebf8c1ee449e544955a7e813c54f9b73848eac`; every input is pinned by size and sha256 in
`tools/cut-noto-subs.py`.
Licence: **SIL Open Font License 1.1** — the same text that ships in this package as `OFL.txt`.
The licence body distributed with these fonts and the one distributed with Inter are identical
apart from one URL line; both copyright statements are reproduced here and inside each font's
own name table. None of the copyright statements declares a **Reserved Font Name**
(`tools/cut-noto-subs.py` refuses a font that does), so OFL §3 imposes no rename and each family
name ("Noto Sans Thai", ...) is retained.
*Modified*: each is subset to the codepoints of its script (everything Inter Bold or the
Latin/punctuation ranges already cover is removed; layout tables are kept), hinting is dropped,
the OS/2 and `hhea` metrics are scaled to Inter Bold's line proportions, and two name records are
added (family and full name "PlxSubs" and "Inter", under non-English language IDs) so libass
selects them as fallbacks. The recipe is `tools/cut-noto-subs.py`; the manifest
`fonts/subs/manifest.json` records every input and output hash.

**Noto Emoji** — `appfont-emoji.ttf`
Copyright 2013-2026 Google LLC, per the font's own name table. Version 3.006, the monochrome Noto
Emoji, taken from the `@fontsource/noto-emoji` npm package version 5.3.2 (file
`files/noto-emoji-emoji-400-normal.woff`, the static weight-400 build).
Licence: **SIL Open Font License 1.1**, the same text that ships in this package as `OFL.txt`.
The font declares **no Reserved Font Name**, so the family name "Noto Emoji" is retained.
*Modified*: converted from WOFF to TrueType; the `GSUB`, `vhea`, `vmtx` and `STAT` tables removed
(SDL2_ttf 2.0.x performs no shaping and no vertical layout); every codepoint above U+FFFF given a
second cmap entry in the Private Use Area (U+E000 onward) pointing at the same glyph, because
SDL2_ttf before 2.0.18 cannot address a glyph above U+FFFF; and the OFL licence description added
to the name table (ID 13). **No codepoint was removed.** The recipe is `tools/cut-noto-emoji.py`,
which pins the input by sha256.

*Why it ships:* it is the emoji link of the application's font fallback chain, so an emoji in a
library or title name draws instead of an empty box.

**Noto Kufi Arabic** — `appfont-arabic.ttf`, `appfont-arabic-bold.ttf`
Copyright 2019-2022 Google LLC, per the fonts' own name table. Version 2.110 (the
`notofonts/arabic` release `NotoKufiArabic-v2.110`), the unhinted static Regular and Bold TTFs
`fonts/NotoKufiArabic/unhinted/ttf/NotoKufiArabic-{Regular,Bold}.ttf` of
`github.com/notofonts/notofonts.github.io` at commit `5c3913063bb189df4edc94b766584dfb4c04a187`.
**Noto Sans Hebrew** — `appfont-hebrew.ttf`, `appfont-hebrew-bold.ttf`
Copyright 2024 The Noto Project Authors (https://github.com/notofonts/hebrew), per the fonts' own
name table. Version 3.001 (the `notofonts/hebrew` release `NotoSansHebrew-v3.001`), the unhinted
static Regular and Bold TTFs `fonts/NotoSansHebrew/unhinted/ttf/NotoSansHebrew-{Regular,Bold}.ttf`
of the same repository at the same commit.
Licence (all four): **SIL Open Font License 1.1**, the same text that ships in this package as
`OFL.txt`. Neither copyright statement declares a **Reserved Font Name**, so the family names
"Noto Kufi Arabic" and "Noto Sans Hebrew" are retained. The fonts carry the upstream trademark
statement "Noto is a trademark of Google LLC" (the Hebrew cut: "Google Inc.").
*Unmodified*: shipped byte for byte as published, every layout table kept (Arabic needs `GSUB`
joining and `GPOS` mark placement). The recipe is `tools/fetch-noto-rtl.py`, which pins each input
by URL, size and sha256.

*Why they ship:* they are the Arabic and Hebrew links of the application's font fallback chain.
Their runs are shaped by the bundled ASS renderer's UI text surface (HarfBuzz, FriBidi and
FreeType, section 1.2), so Arabic, Persian, Urdu and Hebrew titles draw joined and in reading
order instead of as empty boxes.

**Subtitle font** — `subfont-arimo-bold.ttf`
The face the subtitle Font choice offers besides Inter and the television's own LG Display (which is
read from the set and not shipped): the upstream static Bold TrueType, shipped byte for byte
(**unmodified**):

- **Arimo Bold** — Copyright 2026 The Arimo Project Authors (https://github.com/googlefonts/arimo).
  sha256 `d7a8b187cf8444d4cfee102e8eae9e3043682fd5106d5d33ed677fe268a0e2ba`.

Licence: **SIL Open Font License 1.1**; the font's copyright statement and the licence text ship in
this package as `OFL-subtitle-fonts.txt`. The copyright statement declares no **Reserved Font
Name**, so the family name is retained.

*Why it ships:* text subtitles are drawn in the face the viewer picks (`player::text_style`'s
`FontFace`); letters a face lacks fall back to Inter and the Noto subtitle faces above.

### 2.4 Rust code statically linked into `plxnative`

The application core is Rust. The Rust standard library (the pinned stable toolchain's
prebuilt armv7 `std`) is linked in, together with the crates below. All of this code is
redistributed in the binary. Where a package offers a choice of licences, our election is
stated; election does not alter your rights under the other arms.

**Elected MIT** (`licenses/MIT.txt`), with the copyright holders required by that licence:

<!-- BEGIN GENERATED notices:elected-mit (edit ci/third-party-crates.json, run python3 ci/gen-third-party-notices.py) -->

| Package | Version(s) | Declared licence | Copyright |
|---|---|---|---|
| The Rust standard library (`core`, `alloc`, `std`, `panic_unwind`, `unwind`, and the `rustc-std-workspace-*` shims) | rustc 1.100.1 (20ddd0171 2026-11-25) | MIT OR Apache-2.0 | The Rust Project Developers |
| — its in-tree backtrace support (`library/backtrace`) | 0.3.76 | MIT OR Apache-2.0 | 2014 Alex Crichton |
| — its in-tree mpmc channels (`library/std/src/sync/mpmc`) | in-tree | MIT OR Apache-2.0 | 2019 The Crossbeam Project Developers |
| addr2line | 0.27.1 | Apache-2.0 OR MIT | The `addr2line` authors |
| adler2 | 2.0.1 | 0BSD OR MIT OR Apache-2.0 | Jonas Schievink, oyvindln |
| anyhow | 1.0.104 | MIT OR Apache-2.0 | David Tolnay |
| bitflags | 2.13.0 | MIT OR Apache-2.0 | 2014 The Rust Project Developers |
| bitstream-io | 4.10.0 | MIT/Apache-2.0 | 2017 Brian Langenberger |
| bytemuck | 1.25.0 | Zlib OR Apache-2.0 OR MIT | 2019 Daniel "Lokathor" Gee |
| byteorder-lite | 0.1.0 | Unlicense OR MIT | 2015 Andrew Gallant |
| cfg-if | 1.0.4 | MIT OR Apache-2.0 | 2014 Alex Crichton |
| chardetng | 1.0.0 | Apache-2.0 OR MIT | Mozilla Foundation |
| crc | 3.4.0 | MIT OR Apache-2.0 | 2017 crc-rs Developers |
| crc-catalog | 2.5.0 | MIT OR Apache-2.0 | Akhil Velagapudi |
| crc32fast | 1.5.0 | MIT OR Apache-2.0 | 2018 Sam Rijs, Alex Crichton and contributors |
| ed25519-compact | 2.6.1 | MIT | 2020-2026 Frank Denis |
| either | 1.18.0 | MIT OR Apache-2.0 | Copyright (c) 2015 (the upstream notice names no holder) |
| encoding_rs | 0.8.44 | (Apache-2.0 OR MIT) AND BSD-3-Clause | Mozilla Foundation. Its encoding tables derive from the WHATWG Encoding Standard, whose data files are BSD-3-Clause (`licenses/WHATWG-BSD-3-Clause.txt`) |
| equivalent | 1.0.3 | Apache-2.0 OR MIT | 2016–2023 The equivalent authors |
| fdeflate | 0.3.7 | MIT OR Apache-2.0 | The image-rs Developers |
| flate2 | 1.1.9 | MIT OR Apache-2.0 | 2014-2026 Alex Crichton |
| getrandom | 0.4.3 | MIT OR Apache-2.0 | 2018–2026 The rust-random Project Developers; 2014 The Rust Project Developers |
| gimli | 0.34.0 | MIT OR Apache-2.0 | The `gimli` authors |
| hashbrown | 0.17.1 | MIT OR Apache-2.0 | Amanieu d'Antras |
| image | 0.25.10 | MIT OR Apache-2.0 | The image-rs Developers |
| image-webp | 0.2.5 | MIT OR Apache-2.0 | The image-rs Developers |
| indexmap | 2.14.2 | Apache-2.0 OR MIT | 2016–2017 The indexmap authors |
| itoa | 1.0.18 | MIT OR Apache-2.0 | David Tolnay |
| libc | 0.2.191 and 0.2.189 | MIT OR Apache-2.0 | The Rust Project Developers |
| memchr | 2.8.3 and 2.8.2 | Unlicense OR MIT | 2015 Andrew Gallant |
| miniz_oxide | 0.9.1 and 0.8.9 | MIT OR Zlib OR Apache-2.0 | 2013-2014 RAD Game Tools and Valve Software; 2010-2014 Rich Geldreich and Tenacious Software LLC; (c) 2017 Frommi; (c) 2017-2024 oyvindln |
| no_std_io2 | 0.9.4 | Apache-2.0 OR MIT | 2020-2021 Brendan Molloy |
| num-traits | 0.2.19 | MIT OR Apache-2.0 | 2014 The Rust Project Developers |
| object | 0.39.1 | Apache-2.0 OR MIT | The `object` authors |
| png | 0.18.1 | MIT OR Apache-2.0 | 2015 nwin |
| quick-error | 2.0.1 | MIT OR Apache-2.0 | 2015 The quick-error Developers |
| rustc-demangle | 0.1.28 | MIT/Apache-2.0 | Alex Crichton |
| scopeguard | 1.2.0 | MIT OR Apache-2.0 | 2016-2019 Ulrik Sverdrup "bluss" and scopeguard developers |
| serde | 1.0.229 | MIT OR Apache-2.0 | Erick Tryzelaar, David Tolnay |
| serde_core | 1.0.229 | MIT OR Apache-2.0 | Erick Tryzelaar, David Tolnay |
| serde_json | 1.0.154 | MIT OR Apache-2.0 | Erick Tryzelaar, David Tolnay |
| smallvec | 1.16.2 | MIT OR Apache-2.0 | Copyright (c) 2018 The Servo Project Developers |
| stable_deref_trait | 1.2.1 | MIT OR Apache-2.0 | Copyright (c) 2017 Robert Grosse |
| tinyvec | 1.13.3 | Zlib OR Apache-2.0 OR MIT | 2019 Daniel "Lokathor" Gee |
| typed-path | 0.13.0 | MIT OR Apache-2.0 | The typed-path authors |
| zip | 9.2.2 | MIT | 2014 Mathijs van de Nes |
| zune-core | 0.5.5 | MIT OR Apache-2.0 OR Zlib | The zune-image developers |
| zune-jpeg | 0.5.17 | MIT OR Apache-2.0 OR Zlib | The zune-image developers |

<!-- END GENERATED notices:elected-mit -->

**MIT only — no alternative arm** (`licenses/MIT.txt`):

<!-- BEGIN GENERATED notices:mit-only (edit ci/third-party-crates.json, run python3 ci/gen-third-party-notices.py) -->

| Package | Version | Copyright |
|---|---|---|
| bitvec | 1.1.1 | Copyright (c) 2018 myrrlyn (Alexander Payne) |
| bitvec_helpers | 4.0.2 | Copyright (c) 2026 quietvoid |
| core_maths | 0.1.1 | Copyright (c) 2024 Robert Bastian |
| dolby_vision | 3.4.0 | Copyright (c) 2026 quietvoid. Parses and rewrites Dolby Vision RPUs for the Profile 7 to 8.1 conversion (`plx_play_feed`'s `ff.rs`); used unmodified, with no optional features |
| funty | 2.0.0 | Copyright (c) 2020 myrrlyn (Alexander Payne) |
| libm | 0.2.16 | Copyright (c) 2018 Jorge Aparicio and the third-party copyright notices preserved verbatim in `licenses/libm.txt` |
| qrcodegen | 1.8.0 | Copyright (c) Project Nayuki. The complete upstream MIT notice is preserved in `licenses/qrcodegen.txt` |
| radium | 0.7.0 | Copyright (c) 2019 kneecaw (Nika Layzell) |
| simd-adler32 | 0.3.9 | (c) 2021 Marvin Countryman |
| tap | 1.0.1 | Copyright (c) 2017 Elliot Linder |
| wyz | 0.5.1 | Copyright (c) 2018 myrrlyn (Alexander Payne) |
| zmij | 1.0.21 | David Tolnay (a Rust port of Victor Zverovich's C++ `zmij`) |
| rust-lang/libm — compiled *inside* `compiler_builtins` and exposed as intrinsics on this target | as vendored in rustc 1.100.1 | (c) 2018 Jorge Aparicio; musl libc (c) 2005-2020 Rich Felker, et al.; CORE-MATH; and the fdlibm-derived notice: (c) 1993, 2004 Sun Microsystems; (c) 2003-2011 David Schultz; (c) 2003-2009 Steven G. Kargl; (c) 2003-2009 Bruce D. Evans; (c) 2008 Stephen L. Moshier; (c) 2017-2018 Arm Limited |

<!-- END GENERATED notices:mit-only -->

**Apache-2.0** (`licenses/Apache-2.0.txt`) — elected for `moxcms` and `pxfm`; the sole declared licence of `calendrical_calculations`:

<!-- BEGIN GENERATED notices:apache (edit ci/third-party-crates.json, run python3 ci/gen-third-party-notices.py) -->

| Package | Version | Declared licence | Copyright |
|---|---|---|---|
| calendrical_calculations | 0.2.4 | Apache-2.0 | Copyright 2023 The Unicode Consortium |
| moxcms | 0.8.1 | BSD-3-Clause OR Apache-2.0 | (c) Radzivon Bartoshyk |
| pxfm | 0.1.29 | BSD-3-Clause OR Apache-2.0 | (c) Radzivon Bartoshyk |

<!-- END GENERATED notices:apache -->

**ICU4X code and compiled locale data — Unicode-3.0** (`licenses/ICU4X.txt`).
These packages provide locale parsing, plural selection, regional number/date formatting and
supporting data structures. Their upstream licence files are byte-identical and are reproduced
verbatim in `licenses/ICU4X.txt`, including both notices:

> Copyright © 2020-2024 Unicode, Inc.
>
> Portions of ICU4X may have been adapted from ICU4C and/or ICU4J.
> ICU 1.8.1 to ICU 57.1 © 1995-2016 International Business Machines Corporation and others.

<!-- BEGIN GENERATED notices:icu (edit ci/third-party-crates.json, run python3 ci/gen-third-party-notices.py) -->

| Package | Version |
|---|---|
| fixed_decimal | 0.7.2 |
| icu_calendar | 2.1.1 |
| icu_calendar_data | 2.1.1 |
| icu_collections | 2.1.1 |
| icu_datetime | 2.1.1 |
| icu_datetime_data | 2.1.2 |
| icu_decimal | 2.1.1 |
| icu_decimal_data | 2.1.1 |
| icu_locale | 2.1.1 |
| icu_locale_core | 2.4.0 |
| icu_locale_data | 2.1.2 |
| icu_pattern | 0.4.2 |
| icu_plurals | 2.1.1 |
| icu_plurals_data | 2.1.1 |
| icu_provider | 2.4.0 |
| icu_time | 2.1.1 |
| icu_time_data | 2.1.1 |
| ixdtf | 0.6.6 |
| litemap | 0.8.3 |
| potential_utf | 0.1.6 |
| tinystr | 0.8.5 |
| writeable | 0.6.4 |
| yoke | 0.8.4 |
| zerofrom | 0.1.8 |
| zerotrie | 0.2.5 |
| zerovec | 0.11.9 |

<!-- END GENERATED notices:icu -->

`calendrical_calculations` implements algorithms from *Calendrical Calculations* by Reingold &
Dershowitz, Cambridge University Press, 4th edition (2018), released as Lisp code under
Apache-2.0. Its package licence carries the Unicode Consortium copyright reproduced above;
its source retains the upstream algorithm attribution. It ships no separate `NOTICE` file.
`core_maths` also identifies Rust standard-library method signatures, implementations and
documentation as its source; the Rust notices above apply to that material.

The registry `libm` package is an ICU4X dependency in addition to the compiler's vendored math
implementation. `licenses/libm.txt` preserves its complete upstream licence and musl/CORE-MATH
attributions. `qrcodegen` supplies the QR code linking viewers to the translation contribution
guide; its source-header licence notice is preserved verbatim in `licenses/qrcodegen.txt`.

The versions above are the ones in `rust-modules/Cargo.lock` (and, for the standard library's own
crates, the pinned toolchain's `library/Cargo.lock`), which `cargo tree --locked --no-default-features
--target armv7-unknown-linux-gnueabi --edges normal,no-proc-macro` resolves to the ARM runtime graph. CI
(`ci.yml`, host-lint) runs `ci/gen-third-party-notices.py --check --verify-graph` on every pull request: the
set of crates in that graph must equal the rows above, and no listed version may be one that only a build
or dev dependency uses. Dev dependencies, build dependencies and host proc-macro implementations are not
shipped and have no row. A second version of `libc` below is the standard library's own, as the pinned
release built it (its corresponding source ships in the GPL source bundle).

The four package tables above are generated, not typed: `ci/gen-third-party-notices.py` fills the
version column from `rust-modules/Cargo.lock` (and, for the standard library's own crates, from the
`library/Cargo.lock` of the pinned toolchain), keeps the licence and copyright columns from
`ci/third-party-crates.json`, and `make check` fails when this section disagrees with the lockfile.
After a dependency bump, run `make notices` and commit the result.

**Conjunctive licence — no election possible:**

**compiler_builtins 0.1.160**, declared `MIT AND Apache-2.0 WITH LLVM-exception AND (MIT OR
Apache-2.0)`. Both `licenses/MIT.txt` and `licenses/Apache-2.0.txt` together with
`licenses/LLVM-exception.txt` apply. It contains code derived from **LLVM's compiler-rt**
(https://llvm.org/): work derived from compiler-rt prior to 2019-01-19 is used under the MIT
licence with the copyright "Copyright (c) 2009-2016 by the contributors listed in CREDITS.TXT"
(https://github.com/llvm/llvm-project/blob/main/compiler-rt/CREDITS.TXT); work derived after
that date is used under Apache-2.0 with the LLVM exception. The LLVM exception waives Apache-2.0
§4(a), (b) and (d) for portions embedded into object form by compilation; it waives nothing in
MIT, so the MIT notice above is required and is given.

**Unicode Character Database tables in Rust `core`**
(`library/core/src/unicode`, statically linked; reached by character classification and case
mapping): Copyright © 1991-2024 Unicode, Inc. Licence: **UNICODE LICENSE V3**
(`licenses/Unicode-3.0.txt`). That licence permits this notice to appear in associated
documentation, which is what this file is.

**Independent JPEG Group acknowledgement.** The `image` crate contains a Rust translation of
`jfdctint.c` from the Independent JPEG Group's libjpeg version 9a
(`src/codecs/jpeg/transform.rs`), reached through the JPEG encoder used by the application's
capture module, which is compiled into every configuration of the binary. As required by IJG
condition (2) for distribution of executable code:

> This software is based in part on the work of the Independent JPEG Group.

IJG code is copyright (C) 1991-2014, Thomas G. Lane, Guido Vollbeding.

**Not in the binary, listed to prevent a false conclusion.** `serde_derive`, `proc-macro2`,
`quote`, `syn`, `unicode-ident`, `autocfg`, `synstructure`, `yoke-derive`,
`zerofrom-derive` and `zerovec-derive` are host build-time machinery and contribute no
code to the shipped binary. `foldhash` appears in the Rust source tree but is **not** compiled
here (the standard library takes `hashbrown` with default features disabled, which does not
enable it) — verified absent from the binary. `rustc-literal-escaper`, `proc_macro`,
`panic_abort` are standard-library source components; final object inclusion is recorded in the linker evidence. `std_detect` supplies CPU capability detection in the Rust runtime and is covered by the Rust notices above.

### 2.5 Compiler runtime fragments statically linked into `plxnative`

- **GCC runtime startup objects** (`crtbegin.o`, `crtend.o`) from the webOS NDK's GCC 12.2.0.
  Licence: GPL-3.0-or-later **WITH GCC-exception-3.1**. The GCC Runtime Library Exception
  permits distributing eligible compilation output under the application terms; the exception
  text is supplied as `licenses/GCC-exception-3.1.txt`. Like the glibc startup objects, these are
  part of the NDK's compiler and C runtime (webosbrew native-toolchain) and are System Libraries
  under GPL section 1.
- **PlxNative auxv compatibility seam** (`src/compat/getauxval.c`), GPL-3.0-or-later. It supplies a bounded immutable process snapshot for the Rust runtime. Project-local linker guards exclude the old NDK `libglibc_polyfills.a` from every newly built ELF.

### 2.6 Native crash capture

**Sentry Native 0.17.8** — Copyright (c) 2019 Sentry and individual contributors. Licence:
**MIT** (`licenses/MIT.txt`). Its client library is statically linked into `plxnative`; the
out-of-process `sentry-crash` handler is shipped beside it. The handler is built with its HTTP
transport disabled: it writes a crash envelope for PlxNative's consent-aware sender to deliver on
the next launch. The source is patched for webOS's glibc 2.12 syscall surface and the 32-bit ARM
APCS frame layout; the pinned source hash is in `ci/dependencies.json` and the complete patch is
`ci/patches/sentry-native-0001-webos-arm32.patch`.

**libunwind** (the copy vendored by Sentry Native) — Copyright (c) 2002 Hewlett-Packard Co.
Licence: **MIT** (`licenses/MIT.txt`). It is statically linked into both the client and crash
handler and is used to initialise the ARM unwind machinery outside signal context.

### 2.7 Public CA root certificates

**ISRG Root X1, ISRG Root X2, ISRG Root YR and ISRG Root YE** — `le-roots.pem`. Four self-signed
root *certificates* (public keys and names, no private material) of the Internet Security Research
Group, the operator of Let's Encrypt, copied unmodified from https://letsencrypt.org/certificates/.
They carry no copyright licence of their own; they are published by their issuer for exactly this
use, to be installed in trust stores. Each certificate's SHA-256 fingerprint is in the file's own
header comments.

*Why it ships:* a Plex Media Server's `*.plex.direct` certificate is issued by Let's Encrypt, and
a television whose trust store predates the 2025 roots cannot verify a chain that ends in
ISRG Root YR or YE. For a `*.plex.direct` host whose verification against the television's own
store failed for that reason, the application retries once against this file, with the
certificate chain, its dates and the host name all still checked. Among Plex requests it is offered for
no other host name, and only after the television's own store has said no (for ten minutes after it has verified a
host, a request to that host starts there instead of repeating the handshake the store failed). A
redirect is a request of its own, verified against the television's own store, and is offered this
file only if its target is itself a `*.plex.direct` name that fails the same way.

The Watch Party runtime's `wss://` connections to the Open Watch Party relays (2.9) take the same
retry, for any host name: when the television's own store lacks the issuer, the connection is
retried once against this file (`rust-modules/net/src/net/connect_only.rs`).

### 2.8 The Tizen package: SDL2, SDL2_ttf and FreeType, statically linked into `libplx.so`, and the ASS renderer beside it

This section applies to the **Tizen** packages (`PlxNative-x86_64.tpk` from `make PLATFORM=tizen tizen-tpk`,
and `plxnative-tizen-v<label>-armv7.tpk` from `make PLATFORM=tizen TIZEN_ARCH=armv7 RELEASE=1 tizen-tpk-nightly`; see `docs/tizen.md`), not to the
webOS `.ipk`. A Tizen television carries no SDL, so that package links its own, statically, into its one native library
`lib/libplx.so`, and exports none of it. Both are fetched at build time from the pins in `ci/dependencies.json` (`sdl2`, `sdl2-ttf`: the
upstream release archives and their sha256), compiled unaltered by `tizen/build-sdl.sh`, and are not kept in this repository:

| Component | Version | Licence | Note |
|---|---|---|---|
| SDL2 | 2.32.10 | Zlib (`licenses/Zlib.txt`) | Copyright (C) 1997-2025 Sam Lantinga and contributors (surface and dummy-video half only; SDL never opens a window in this package) |
| SDL2_ttf | 2.24.0 | Zlib (`licenses/Zlib.txt`) | Copyright (C) 1997-2025 Sam Lantinga and contributors; built without HarfBuzz |
| FreeType | the copy bundled inside the SDL2_ttf 2.24.0 archive (`external/freetype`); its version was not read from a build | Elected FreeType License; contributed MIT and Zlib code (`licenses/FreeType.txt`, `licenses/Zlib.txt`) | Credit required by the FreeType License, given below |

Portions of this software are copyright © The FreeType Project (https://freetype.org). All rights reserved.

The package also carries the ASS renderer of section 1.2, unchanged: the PlxNative facade over the statically linked libass, FreeType (its
own copy, 2.15.0, separate from SDL2_ttf's), FriBidi, HarfBuzz and libunibreak, built by the same recipe (`ci/build-libass.py`) from the same
pinned archives, as `res/libass-plx.so.0` (armv7: the webOS cross build itself, from the same NDK) or `res/libass-plx-host.so.0` (x86_64, the
emulator package: the recipe's Linux host build), staged by `tizen/package.py` and checked by `ci/check-tizen-so.py verify --ass` (its
`DT_NEEDED` is the C runtime only and it exports only the `plx_ass_*` functions of `include/ass.h`). `libplx.so` opens it by absolute path from
the application directory (`res/`): the subtitle renderer (`rust-modules/media/src/player/ass.rs:1272`) and the right-to-left text path
(`rust-modules/gfx/src/rtl.rs:55`, Arabic and Hebrew). It is not linked into `libplx.so`. Section 1.2's terms, its FriBidi offer and its
statement of the complete corresponding source apply to it as written; the five archives are in the release's source bundle with the rest.

The Tizen package carries this file as `res/THIRD-PARTY-NOTICES.md` and the licence texts it names as `res/licenses/` (`tizen/package.py`,
`stage_notices`: `LICENSE`, `LICENSING.md`, `TRADEMARKS.md` and every `licenses/*.txt`; `OFL.txt` ships as `res/OFL.txt`), and refuses a package
without them. This entry is ADDITIONAL. The LINK-time inputs of `libplx.so` are the whole-archived `libplx_platform_tizen.a` (the application and its Rust crates,
the main input), `svg.o`, SDL2_ttf, SDL2 and the system libraries (`mk/platform-tizen.mk`, the `cc -shared` line); `tizen-verify` refuses any other
undefined symbol or `DT_NEEDED` entry (`ci/check-tizen-so.py`: `NEEDED_ALLOWED`, `NEEDED_REQUIRED`). The library also opens libraries BY NAME at run
time (`plx_base::dynlib!`; the crates it compiles are the `cargo tree` of `plx_platform_tizen` with `TIZEN_FEATURES`). Those are:
the renderer above, which the package carries; `libcurl.so.4` or `libcurl.so.5` (`rust-modules/net/src/net.rs:91`, `curlio.rs:179`, `net/connect_only.rs:14`); `libEGL.so.1`
(`rust-modules/platform-tizen/src/egl.rs:27`); `libecore_wl2.so.1`, `libecore_input.so.1` and `libwayland-egl.so.1`
(`rust-modules/platform-tizen/src/ecore.rs:40-114` and `:423-427`; `libecore_wl2` brings in `libwayland-client`, which this library does not name); and, only
if the user starts a playback trace in Settings, `libgstreamer-1.0.so.0` (`rust-modules/os/src/playback_trace.rs:29`); and, only if the user runs Settings >
Diagnostics > Packet player test, the elementary-stream player `libesplusplayer.so` and `libcapi-media-player.so.0`, whose media-stream push symbols it only looks
up (`rust-modules/platform-tizen/src/esprobe/api.rs`, `esprobe/run.rs` `fallback_presence`). The .NET host also opens
two by name when it P/Invokes them (`tizen/host/PlxHost/PlayerNative.cs`): the device's media player library `libcapi-media-player.so.0`, which plays the
video the application asks for (the host's `player_open` and `player_verb`; it is probed with `dlopen` at start and a device without it simply plays nothing),
and `libecore_wl2.so.1` again, to find the window `libplx.so` made. All of them are the Tizen image's own; none is staged. The Tizen packages built with `tizen-ffmpeg` carry the bundled FFmpeg trio in `res/` (`res/libavutil-plx.so.61`, `res/libavcodec-plx.so.63`, `res/libavformat-plx.so.63`), built by `ci/build-ffmpeg.sh` with `TIZEN_ARCH=armv7|x86_64` and `--disable-swscale` (so `libswscale-plx` is never shipped) and checked by `ci/check-tizen-so.py verify --ffmpeg`; those libraries dynamically load the television's own `libz.so.1`. The library also tries names this package does NOT ship, which fail to open: the dev capture's scaler (`libswscale-plx`), the renderer's name of the OTHER architecture (each package carries one of `libass-plx.so.0` and `libass-plx-host.so.0`) and, in a `devtriggers` build with the dev capture on, `libturbojpeg.so.0` in the application directory (`rust-modules/src/capture.rs:472`).
Not compiled into this library at all: the webOS port (`libhelpers.so.2`, `rust-modules/platform-webos/src/system.rs:985`), the separate storage
service binary (`luna-service2` and `glib-2.0`, `rust-modules/os/src/storage_service/bus.rs:23,42`), Sentry Native (declared by the webOS platform, `rust-modules/platform-webos/src/crash_capture.rs`) and zlib (the `lab-diagnostics` feature, `rust-modules/base/src/diag.rs:7`, which
`TIZEN_FEATURES` does not enable). EGL lookups by `rust-modules/gfx/src/egl.rs:110` only look at an EGL already mapped (`RTLD_NOLOAD`) and open nothing.
The package's only assemblies are our own `bin/PlxHost.dll` (with its `bin/PlxHost.pdb`) and its only native libraries are `lib/libplx.so`, the
renderer in `res/`, and the three bundled FFmpeg libraries in `res/` (`res/libavutil-plx.so.61`, `res/libavcodec-plx.so.63`, `res/libavformat-plx.so.63`; beside them it holds the manifest, the signatures, `PlxHost.deps.json`, the rest of `res/` and `shared/res/`). `PlxHost.deps.json` of the emulator-run package gives runtime
assets for `PlxHost/1.0.0` alone, and lists four referenced packages with no runtime or native assets: `Tizen.NET` and `Tizen.NET.API8` (both
8.0.0.15631), which the device's runtime provides; `Tizen.NET.Sdk` 1.1.9, which is build-time only; and `Microsoft.NETCore.Platforms` 3.1.0, a metadata
package with no assemblies. None of them is carried. `verify_tpk`
(`tizen/package.py`, `ALLOWED_BIN`, `ALLOWED_LIB`, `ASS_NAMES`, `FFMPEG_NAMES`) refuses a package with any other file under `bin/` or `lib/` or any other ELF object
outside `lib/`, so a new assembly or native library needs an entry in this section first. Every other heading of this file has exactly one disposition for the `.tpk`:

- **1.1 FFmpeg: applies as written**, to packages built with `tizen-ffmpeg`, which stage `res/libavutil-plx.so.61`, `res/libavcodec-plx.so.63`, and `res/libavformat-plx.so.63` (`--disable-swscale`, so `libswscale-plx` is omitted); the "app directory" there is `res/`. The bundled FFmpeg dynamically loads the television's own `libz.so.1` (not redistributed; Tizen 6.0 provides zlib 1.2.11).
- **1.2 Native ASS rendering: applies as written**, to the renderer in `res/` (above); the "app directory" there is `res/`. The FreeType and zlib
  texts section 5 attributes to 1.2 serve this section's SDL2_ttf FreeType as well.
- **1.3 Libraries provided by your television: applies with a difference.** `libplx.so` links the Tizen image's glibc dynamically
  (`libc.so.6` is required; `libm.so.6`, `libdl.so.2`, `libpthread.so.0`, `librt.so.1` and `libutil.so.1` appear as `--as-needed` leaves them), under
  the ordinary shared-library mechanism of LGPL-2.1 §6(b) and the reading of 1.3, at THAT image's version, not the table's; `licenses/LGPL-2.1.txt`
  travels with the package. The renderer links the same glibc the same way (`libc.so.6`, and `libm.so.6`, `libpthread.so.0` and `librt.so.1` as its
  build leaves them; `ci/check-tizen-so.py`, `ASS_NEEDED_ALLOWED`). libcurl is opened at run time by name, the image's own, as on webOS (and under the curl licence, as 1.3 says), at
  that image's version; GLib is not used. 1.3's last paragraph (glibc's startup fragments linked in by the webOS NDK) is the
  webOS binary's: see 2.5.
- **2.1 Pinned C source (nanosvg): applies as written.** `svg.o` is linked into `libplx.so`.
- **2.2 Icon artwork: applies as written.** The icons are compiled into the library (`include_str!`).
- **2.3 Fonts: applies as written.** Inter (`res/appfont.ttf`, `res/appfont-bold.ttf`), the Noto CJK, Emoji, Arabic and Hebrew faces
  (`res/appfont-*.ttf`), Arimo (`res/subfont-arimo-bold.ttf`), the Noto Sans script faces and their manifest (`res/fonts/subs/`),
  `res/OFL.txt`, and `res/OFL-subtitle-fonts.txt` are staged.
- **2.4 Rust code: applies as written.** The same crates, built for `x86_64-unknown-linux-gnu`.
- **2.5 Compiler runtime fragments: does not apply.** The startup objects named there are the webOS NDK's and `src/compat/getauxval.c` is built for
  32-bit ARM Linux only. This library is linked by the build host's own compiler; GCC's startup objects, if that compiler is GCC, are under the
  same GCC Runtime Library Exception, whose text (`licenses/GCC-exception-3.1.txt`) the package carries anyway.
- **2.6 Native crash capture: does not apply.** The webOS platform declares the Sentry Native symbols. The Tizen package has no native crash handler.
- **2.7 Public CA root certificates: does not apply.** `le-roots.pem` is not staged.
- **2.8** (this section): the Tizen package's own entry for SDL2, SDL2_ttf and FreeType, and where it carries the 1.2 renderer.
- **2.9 The Open Watch Party relay list: applies as written.** It is part of `plx_owp`, which the library links.
- **3 Dynamically linked: applies with a difference.** It describes the webOS television's libraries. For the Tizen package every library below
  is the Tizen image's own, at that image's versions (none is the table's), and none is distributed here: glibc and `libgcc_s.so.1` (linked,
  `DT_NEEDED`); `libGLESv2.so.2` (linked, required; see 4); libcurl, `libEGL.so.1`, `libecore_wl2.so.1`, `libecore_input.so.1`, `libwayland-egl.so.1`,
  `libwayland-client` (through Ecore_Wl2), `libcapi-media-player.so.0` (opened by the host at run time, above) and, on request, `libgstreamer-1.0.so.0` and
  `libesplusplayer.so` (opened at run time, above). SDL2, SDL2_ttf and FreeType are NOT
  dynamically linked (statically linked, above), and the renderer's FreeType, FriBidi, HarfBuzz, libunibreak and libass are its own (1.2), never
  the image's. Not loaded by `libplx.so`: luna-service2 and GLib (above); `libz.so.1` is loaded by the bundled FFmpeg in `res/`.
- **4 Not determined: applies with a difference.** Its "licence not established" list is the `.ipk`'s (LG's `libGLESv2.so.2`, `libAcbAPI`,
  `libplayerAPIs`, `libpf`); the Tizen library does not link the last three. The Tizen image's own `libGLESv2.so.2` is required by the library and
  its licence is likewise not established; the licences of the other Tizen-image libraries listed in 3 (libEGL, Ecore, `libwayland-egl`,
  `libwayland-client`, `libcapi-media-player`, `libgstreamer`, `libesplusplayer`) have not been read here, and none is distributed. The historical NDK archive paragraph does not apply (ARM
  webOS builds). The non-affiliation paragraph and the third-party-brands paragraph apply as written, and PlxNative is likewise not affiliated with
  Samsung or Tizen, whose names are their owners'.
- **5 The `licenses/` directory: applies with a difference.** Its table is written for the `.ipk` (it names FFmpeg, libass and Sentry Native).
  The `.tpk` ships the same `licenses/*.txt` set under `res/licenses/` (and `LICENSE`, `LICENSING.md`, `TRADEMARKS.md` beside them rather than at a
  package root); the texts this package's contents need are `Zlib.txt` and `FreeType.txt` (this section and 1.2), `libass-ISC.txt`,
  `HarfBuzz-Old-MIT.txt` and `libunibreak-Zlib.txt` (1.2), `MIT.txt`, `Apache-2.0.txt`, `LLVM-exception.txt`, `Unicode-3.0.txt`, `ICU4X.txt`,
  `libm.txt` and `qrcodegen.txt` (2.2, 2.4, 2.9), `LGPL-2.1.txt` (1.1's FFmpeg, 1.2's FriBidi, 1.3), `res/OFL.txt`, and `res/OFL-subtitle-fonts.txt` (2.3). `verify_tpk` refuses a package without
  the 1.2 texts.
- **6 Deliberately not listed: applies as written.** libjpeg-turbo (looked up in the application directory by the dev capture, and not staged),
  jsmpeg and the Open Watch Party test data are not in the `.tpk` either (nothing of them is staged or linked).
- **Source-only attribution: applies with a difference.** The Frank Muller paragraph applies as written, and the last paragraph (no SDL2, GLES2 or KHR headers or
  sources in the repository) names this package's SDL2, SDL2_ttf and FreeType (this section). The first paragraph (the historical polyfill archive, checked by `ci/check-link-evidence.py` and `ci/check-packaged-elf.py`)
  is the webOS ELF's; `tizen-verify` checks this library's `DT_NEEDED`, undefined symbols, exports and static SDL/SDL_ttf/FreeType symbols, which is not
  the exact-linker-input proof `ci/check-link-evidence.py` gives the webOS ELF.

### 2.9 The Open Watch Party public relay list

**`relays.json`** — the list of the public Open Watch Party relays, copied unchanged from
[edde746/openwatchparty](https://github.com/edde746/openwatchparty) at revision `d8c3c2abc753`.
Licence: **Apache-2.0** (`licenses/Apache-2.0.txt`; the repository's own copy is
`rust-modules/owp/fixtures/LICENSE`). It is compiled into `plx_owp` (`EMBEDDED_PUBLIC_LIST`): a watch
party starts from it until its first refresh (SDK.md §3.1). A release `plxnative` starts a watch party on
the public relays once the viewer has accepted the privacy notice, so the list is installed with it. The rest of
`rust-modules/owp/fixtures/` is test data and is not installed (section 6).

### 2.10 Code adapted from other Jellyfin clients for webOS

FinNative takes code and designs from three other Jellyfin clients for LG webOS. Each one is
credited at the place it is used, in the source file named below.

| Project | Licence | What FinNative takes, and where |
|---|---|---|
| **Native Jelly** — <https://github.com/sostk/native-jelly>, by sostk, itself a fork of PlxNative | GPL-3.0-or-later | The BlurHash decoder that turns a Jellyfin image's BlurHash into the four ambient corner colours (`rust-modules/jellyfin/src/jellyfin/blurhash.rs`) |
| **Butaca** — <https://github.com/gnacho/butaca>, by gnacho, itself a fork of PlxNative | GPL-3.0-or-later | Asking the server for its playback decision with a device profile, `POST /Items/{id}/PlaybackInfo` (`rust-modules/jellyfin/src/jellyfin/playback_info.rs`) |
| **WebOS-Jellyfin-Native** — <https://github.com/SchulzCode/WebOS-Jellyfin-Native>, Copyright (C) 2026 SchulzCode, at commit `63daba7` | 0BSD | Converting audio the television cannot decode to AC3 (`rust-modules/media/src/ff_audio.rs`, from its `src/player/audio.rs`), and opening an item from the launch parameters (`rust-modules/src/app/launch.rs`, from its `src/app.rs`) |

Native Jelly and Butaca are GPL-3.0-or-later, the licence of this package, so their code is covered
by `LICENSE`. 0BSD asks for no notice; WebOS-Jellyfin-Native is credited all the same.

The BlurHash decoder follows Wolt's reference algorithm, **BlurHash** (<https://github.com/woltapp/blurhash>),
Copyright (c) 2018 Wolt Enterprises, MIT (`licenses/MIT.txt`).

---

## 3. Dynamically linked, not redistributed

*This section describes the webOS package.* The libraries below are part of your television's software. This package contains no copy of
them; PlxNative loads them at run time. Their upstream terms and the applicable GPL linking basis must be assessed separately; absence
of a bundled copy alone does not establish that no obligation applies.

| Library | Version on this build | Licence | Note |
|---|---|---|---|
| FFmpeg (libavformat / libavcodec / libavutil) | **9.1, shipped in this package** | LGPL-2.1-or-later | See section 1.1 |
| GLib | 2.48.2 | LGPL-2.1-or-later | See section 1 |
| GNU C Library | 2.24 | LGPL-2.1-or-later | See section 1 |
| SDL2 (LG fork) | 2.0.4 | Zlib | Copyright (C) 1997-2016 Sam Lantinga |
| zlib | 1.2.11 on this build (1.2.7 to 1.3.1 across the firmware inventories) | Zlib | Copyright (C) 1995-2017 Jean-loup Gailly and Mark Adler. Loaded by the bundled FFmpeg, not by `plxnative` |
| SDL2_ttf | 2.0.14 | Zlib | Zlib-licensed since 2.0.11 |
| libcurl | 7.53.1 (LG SONAME `libcurl.so.5`) | curl (MIT/X derivate) | Copyright (c) 1996 - 2017, Daniel Stenberg, <daniel@haxx.se>, and many contributors |
| libwayland-client | 0.3.0 | MIT | Copyright © 2008-2012 Kristian Høgsberg; © 2010-2012 Intel Corporation; © 2011 Benjamin Franzke; © 2012 Collabora, Ltd. The licence of *this LG build specifically* was not read off the device |
| luna-service2 | 3.21.2 | Apache-2.0 | Licence taken from the webOS OSE upstream project; not read off this LG build |
| libgcc_s | the television's own | GPL-3.0-or-later WITH GCC-exception-3.1 | Version not determined; its exported symbol versions stop at `GCC_4.7.0`. Exact source and applicable Runtime Library Exception require audit |
| FreeType | libtool 6.16.0, i.e. release 2.9.0 (inferred from the so-version, not read from the binary) | FTL OR GPL-2.0-or-later | **Not** linked by the webOS package of PlxNative — reached only inside the television's own SDL2_ttf (the Tizen package links its own FreeType, section 2.8). Credit given voluntarily: *Portions of this software are copyright © The FreeType Project (www.freetype.org). All rights reserved.* |

---

## 4. Not determined, and matters outside licensing

**Licence not established.** The following are used but we could not determine a licence, and we
decline to guess one:

- `libGLESv2.so.2` — the television's OpenGL ES 2.0 implementation (an LG shim over the ARM Mali
  driver). Proprietary; no published licence located.
- `libAcbAPI.so.1`, `libplayerAPIs.so.1` (StarfishMediaAPIs), `libpf-1.0.so.1` — LG proprietary
  media components of webOS. No published licence located. PlxNative uses locally declared
  interoperability interfaces; the owner has closed the review of their provenance and GPL/platform
  basis, treating them as GPL-3.0 section 1 System Libraries never redistributed with the
  application.
**Historical NDK archive:** pre-migration builds included `libglibc_polyfills.a`, whose licence was not established. It is excluded from new linker inputs. This does not grant permission for previously distributed copies.

**Non-affiliation.** PlxNative is an independent, unofficial application. It is not affiliated
with, endorsed by, or sponsored by LG Electronics, Plex GmbH, Fandango Media (Rotten Tomatoes),
IMDb.com, or The Movie Database. "webOS", "LG", "Plex", "Rotten Tomatoes", "IMDb", "TMDB" and all
other trademarks are the property of their respective owners. Where those names appear in the
application, they identify whose review score is being shown and nothing more.

**Third-party brands in the interface (not a licence matter).** Review scores fetched from the
user's own Plex Media Server are labelled with the name of the service that published them, set
as ordinary text. No third-party logo, wordmark or brand colour is reproduced: the only glyphs
beside a score are two original drawings — a tomato and a group of people — that indicate the
verdict, not the vendor. Nothing here is owed under any licence in this file.

*This paragraph previously described a set of shipped icons depicting the Rotten Tomatoes fruit
and popcorn marks, and IMDb/TMDB rendered as name-and-brand-colour chips. Those eleven assets were
removed in favour of the above; the notice is kept accurate rather than deleted, because a stale
disclosure that over-states what a package contains is its own problem.*

---

## 5. The `licenses/` directory

This package must contain the following licence texts, verbatim, plus the project and
runtime notices listed below:

| File | Required by |
|---|---|
| `licenses/LGPL-2.1.txt` | FFmpeg, FriBidi, GLib, GNU C Library (§1) — GNU Lesser General Public License, version 2.1 |
| `licenses/MIT.txt` | Feather Icons, Heroicons, the MIT-elected Rust packages, Sentry Native, libunwind and BlurHash (§2.2, §2.4, §2.6, §2.10). One copy of the MIT text; the copyright holders it refers to are the ones named in this file |
| `licenses/Apache-2.0.txt` | Google Material Design Icons; calendrical_calculations; moxcms; pxfm; compiler_builtins; the Open Watch Party relay list (§2.2, §2.4, §2.9) |
| `licenses/LLVM-exception.txt` | compiler_builtins (§2.4) |
| `licenses/Unicode-3.0.txt` | Unicode Character Database tables in Rust `core` (§2.4) — UNICODE LICENSE V3, "Copyright © 1991-2024 Unicode, Inc." |
| `licenses/ICU4X.txt` | ICU4X runtime code and compiled locale data, including its Unicode and IBM notices (§2.4) |
| `licenses/libm.txt` | Registry libm and its upstream musl/CORE-MATH attributions (§2.4) |
| `licenses/qrcodegen.txt` | Project Nayuki QR code generator, complete upstream MIT notice (§2.4) |
| `licenses/jsmpeg.txt` | jsmpeg, complete upstream MIT licence (§6): a development tool, downloaded from its pinned upstream commit and not in the package; the text is kept with the others |
| `licenses/Zlib.txt` | nanosvg (§2.1), FreeType's built-in gzip reader (§1.2) |
| `licenses/libass-ISC.txt` | libass (§1.2), including its copyright notice |
| `licenses/FreeType.txt` | FreeType's elected FTL and contributed module notices (§1.2) |
| `licenses/HarfBuzz-Old-MIT.txt` | HarfBuzz and its copyright holders (§1.2) |
| `licenses/libunibreak-Zlib.txt` | libunibreak, complete upstream licence with its copyright holders (§1.2) |

`OFL.txt` (SIL Open Font License 1.1, for **Inter, Noto Sans CJK KR and the Noto Sans script faces** — §2.3) already ships at
the root of this package. Keep it there; do not add a second copy under `licenses/`, and do not
add a second copy for the other fonts: the upstream licence bodies are identical (the Noto Sans
script faces' differs by one URL line), and
what differs between them (the copyright statement and the Reserved Font Name) is reproduced in
§2.3 and carried inside each font's own name table.

No BSD-3-Clause text is required because Apache-2.0 is elected for `moxcms` and `pxfm`. The full GPLv3 text is supplied at the package root as `LICENSE`; `LICENSING.md` states
the GPL-3.0-or-later election. Also retain `licenses/GCC-exception-3.1.txt` and
`licenses/PlxNative-historical-MIT.txt`.

---

## 6. Deliberately not listed

Three third-party components exist in the PlxNative source repository but are **not** part of this
package, and therefore carry no obligation discharged here: **libjpeg-turbo**
(`libturbojpeg.so.0`, copied to developer televisions by the development deploy step only),
**jsmpeg** (a host-side development tool; `tools/stream-screen.py` downloads it at the upstream commit
`ci/dependencies.json` pins, so no copy of it is in the repository; its licence is `licenses/jsmpeg.txt`), and
the **Open Watch Party** conformance data described below. None of the three is present in the installed application,
apart from the relay list of the third that a build may carry (§2.9).

The Open Watch Party data in `rust-modules/owp/fixtures/` holds test vectors,
descriptor and `setMedia` examples and the public relay list, copied unchanged from
[edde746/openwatchparty](https://github.com/edde746/openwatchparty) at revision `d8c3c2abc753`
(Apache-2.0, its text in `rust-modules/owp/fixtures/LICENSE`, the file list and hashes in that
directory's `README.md`). The `plx_owp` tests read them, and none of them is installed except the relay
list `relays.json`, which is compiled into `plx_owp` and which a build may carry (§2.9).

## Source-only attribution

The historical polyfill entry describes the pre-migration build and does not license it. Every
ELF that ships in the package is checked for its exact linker inputs by `ci/check-link-evidence.py`
and `ci/check-packaged-elf.py`, which is what proves the old archive is absent from new builds.

**Frank Muller** contributed the server connection port fix in commit
`11b867a34b54dda5a9c6b99127b9dffdf90a23fd` (`plex/origin.rs`, `plex/probe.rs`) under the
then-current MIT grant. That original grant and Gleb Linnik notice are preserved in
`licenses/PlxNative-historical-MIT.txt`; no ownership transfer is claimed.

The repository carries no copy of the SDL2, GLES2 or KHR headers or sources; `include/` holds only the project's own `ass.h` facade. The Tizen
package's SDL2, SDL2_ttf and FreeType (section 2.8) are fetched by pinned hash at build time, like the other pinned C sources.
