# FinNative's additions to the Makefile, so upstream's recipes stay byte-identical (the one hook is the
# `include` at the end of the Makefile).

# Every install keeps its runtime files under /tmp/<app id>, the stable one too (AGENTS.md), where
# upstream's stable install uses /tmp itself.
ifneq ($(STORE),1)
RUNDIR = /tmp/$(APPID)
endif

# `make check-ffmpeg` also runs the audio converter's tests: the decoders, libswresample and the AC3 encoder
# the bundled FFmpeg carries for "Convert audio: on the TV" (ci/finnative-ffmpeg.sh), a run of their own.
# They live in plx_play_feed, which upstream's recipe does not test.
check-ffmpeg: check-ffmpeg-audio

check-ffmpeg-audio: $(FFMPEG_HOST_STAGED)
	cd rust-modules && CARGO_INCREMENTAL=0 PLX_FFMPEG_DIR=$(CURDIR)/pkg PATH="$$HOME/.cargo/bin:$$PATH" \
	  cargo +$(RUST_TOOLCHAIN) test --lib -p plx_play_feed --features test-support -- ff::audio::tests --ignored

.PHONY: check-ffmpeg-audio
