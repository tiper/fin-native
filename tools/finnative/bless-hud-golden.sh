#!/bin/sh
# Regenerate the player HUD's failure read-out golden with FinNative's wording.
#
# Upstream's golden (rust-modules/appkit/src/player_hud/failure_readout.golden) is written from a
# PlxNative build; FinNative's build lays the locales-finnative/ overlay over the catalog, so the
# same test run writes the FinNative words. Run it in an upstream merge, after the locale overlay
# is complete (tools/finnative/locale-overlay.py --write), instead of editing the golden by hand:
#
#   tools/finnative/bless-hud-golden.sh        # rewrite, then prove the pin passes
#
# It never commits. `git diff --stat -- '*.golden'` shows what changed; a diff beyond brand and
# server wording is a behaviour change from upstream, not something to bless blindly.
set -eu
cd "$(dirname "$0")/../.."
export PATH="$HOME/.cargo/bin:$PATH"
PLX_BLESS_FAILURE_GOLDEN=1 make test-crate C=plx_appkit T=failure_readout_is_pinned
make test-crate C=plx_appkit T=failure_readout_is_pinned
git diff --stat -- 'rust-modules/appkit/src/player_hud/*.golden' || true
