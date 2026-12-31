# Dolby Vision Profile 7 in Standard Feed

Under Playback → Dolby Vision, **Auto** tries the Full Enhancement Layer
on a supported set. Choose **P7 → 8.1 (FEL off)** to keep Dolby Vision but
discard the enhancement layer. **Off** still disables Dolby Vision.

Auto requires LG Starfish, a release build of GStreamer, the `shvc-layer`
marker in LG's video decoder and a working app-local parser. The loader
checks the plugin configuration entry point, factory ownership and both
pads before committing to Profile 7. A failed check keeps eligible files
on the existing 8.1 conversion.

The native Load worker probes the runtime and reserves the parser off the
UI thread. The same decision sets the Load profile and tells demux whether
to convert packets. Each open has its own channel so stopping a movie
can cancel the wait without carrying a late result into the next open.

- GStreamer 1.16 is the only verified major/minor pair. It uses the driver's `vdec_lite_model` flag.
  N means four spare picture buffers per layer and Y means two. When the
  flag cannot be opened, only the known o20n C1 configuration retains the
  four-buffer default. Unknown values fall back to 8.1. The parser keeps
  upstream's small-layer restriction for the 19-buffer hardware limit.
- All other versions, including newer releases, skip plugin loading and
  use 8.1. Verify the matching parser on hardware before extending the
  allowlist.

The buffer rules come from the pinned DTS Enabler sources
`compat-fel-114.h`, `felshvc.c` and `gstdovifel.c`. The app does not
require DTS Enabler settings or a system-wide plugin installation.

## Building

Use the usual webOS NDK and run `make ipk`. The public Feed build uses
`ci/build-fel.py` and the SHA-256 pins in `ci/fel-sources.txt`. It compiles
DTS Enabler's webOS 6 compatibility variant with GStreamer 1.14.4 headers
as upstream does. The header version is **not** a runtime allowlist.
The ARM development libraries are link inputs only. The TV supplies the
runtime libraries. The parser has no automatic GStreamer rank.

For a separate rebuild, run `make -B pkg/libgstdovifel.so` in the matching
source checkout. The IPK includes the adapted C sources under `licenses/fel`.
To rebuild local changes to those sources, apply them in the source preparation
step of `ci/build-fel.py` before compilation. Never commit generated libraries.

## Reference picture retention

After playback starts, the parser can wait for up to eight more pictures
to tell which references are still needed. It retains uncertain references
and drains the queue at end of stream. This backports only the `felshvc.c`
changes from [DTS Restore Plus](https://github.com/josippapez/dts_restore_plus/commit/c194014531be0532bd05d025612a21706adc86dd).
It leaves the GStreamer wrapper and frame-rate policy unchanged.

Run `python3 ci/check-fel-retention.py` from the repository root with Git,
curl and a host C compiler. It downloads checksum-pinned upstream test
inputs into a temporary directory. On the 48-frame fixture, the original
parser retains unused references 52 times and the patched parser does so
zero times for both spare-buffer settings. This measures references in
the output stream. Only a hardware run can measure decoder drops.

## Verification before merge

Run `make check-c-unit`, the ELF tests and the normal package checks. Verify
the Store and URI-only artifacts exclude the loader, interposer and parser.
Capture the final revision, firmware, setting, version line and outcome for
each run, including the C1 regression check. Remove usernames, media URLs, tokens and local paths from logs.

- Auto with a known FEL diagnostic. Record the visible indicator. A successful
  parser reservation alone says nothing about the enhancement on screen.
- Auto with a movie. Seek, pause, resume, then switch to non-P7 content and
  verify the ordinary parser is used.
- Repeat with FEL off. Check the existing 8.1 conversion.
- Test separate packages with an absent and an unloadable parser. Both must
  select 8.1 before Load and before the demux worker sends a packet.

A decoder error after playback has started is distinct from plugin load or
construction failure. The implementation does not replay a failed live
session automatically.
