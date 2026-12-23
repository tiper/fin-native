// Audio and text track selection state for one PlxPlayer session: isolated from P/Invoke and threading so the
// state transitions can be unit-tested against firmware quirks (issue #1761).
//
// WHY TEXT TRACK SELECTION IS DEFERRED UNTIL PLAYING (issue #1761):
// On a retail Samsung QN65S85FAFXZC (Tizen 10.0), calling player_select_track(PLAYER_STREAM_TYPE_TEXT, 1) while
// the player was still in READY (before the resume Seek and player_start) returned 0 in all three epochs, yet
// the player kept delivering track 0's cues until player_select_track(TEXT, ...) was called again in PLAYING.
// Deferring a non-current text track's native player_select_track call until DoPlay has transitioned the player
// to PLAYING (after the initial resume seek has landed) avoids both the READY-state drop and any firmware-side
// cache that might treat a repeat select of the same index as a no-op; cues stay off until that PLAYING-time
// selection succeeds so track 0's cues cannot leak through. If that deferred selection fails (native error or
// throw), OnStarted reports it to DoPlay so DoPlay posts PLAYER_ERROR instead of PLAYER_STARTED, letting the
// driver fail/recover rather than leaving the accepted track silently missing. OnStarted and OnSeekDone also
// read player_get_current_track so any drift across start or a mid-play seek is logged and restored.

using System;
using System.Collections.Generic;

namespace PlxHost
{
    internal interface ITrackNative
    {
        int SelectTrack(int streamType, int index);
        int GetCurrentTrack(int streamType, out int index);
    }

    // The player's audio (or text) tracks as read ONCE at PREPARED: the count, the current index and each track's language code in the player's own
    // order (null = none given). The language reads are what the library's track choice needs; the log line is built from the same read.
    internal sealed class NativeTracks
    {
        internal const int NativeThrew = int.MinValue;

        internal int RcCount = NativeThrew, Count;
        internal int RcCurrent = NativeThrew, Current = -1;
        internal readonly List<string> Languages = new List<string>();
        internal readonly List<string> Notes = new List<string>(); // for the log line: why a language is missing
    }

    internal readonly struct TrackStartResult
    {
        internal readonly bool CuesReady;
        internal readonly bool DeferredTextFailed;
        internal readonly int DeferredTextRc;

        private TrackStartResult(bool cuesReady, bool deferredTextFailed, int deferredTextRc)
        {
            CuesReady = cuesReady;
            DeferredTextFailed = deferredTextFailed;
            DeferredTextRc = deferredTextRc;
        }

        internal static TrackStartResult Ok(bool cuesReady)
        {
            return new TrackStartResult(cuesReady, false, 0);
        }

        internal static TrackStartResult DeferredFailure(int rc)
        {
            return new TrackStartResult(false, true, rc);
        }
    }

    internal sealed class TrackSelectionState
    {
        internal const long TrackRefused = -1;

        internal readonly uint Epoch;
        internal NativeTracks AudioTracks;
        internal NativeTracks TextTracks;
        internal bool CueCallbackSet;
        internal volatile bool CuesOn;

        // The audio/text track index the library last asked for and had accepted (>= 0), or -1 if none yet.
        internal int WantedAudio = -1;
        internal int WantedText = -1;
        // True when WantedText was accepted while the player was not PLAYING (READY or PAUSED) and its native
        // player_select_track call is waiting for DoPlay to enter PLAYING.
        internal bool TextDeferred;

        internal TrackSelectionState(uint epoch)
        {
            Epoch = epoch;
        }

        internal void Reset()
        {
            CuesOn = false;
            WantedAudio = -1;
            WantedText = -1;
            TextDeferred = false;
        }

        internal long ApplyTrack(bool text, int index, bool playing, ITrackNative native, Action<string> log)
        {
            string what = text ? "text" : "audio";
            int type = text ? MediaPlayerNative.STREAM_TYPE_TEXT : MediaPlayerNative.STREAM_TYPE_AUDIO;
            long answer = TrackRefused;
            string detail = null;
            NativeTracks tracks = (text ? TextTracks : AudioTracks) ?? new NativeTracks();
            if (index < 0)
            {
                log("player: epoch " + Epoch + ": " + what + " track " + index + " is no index");
            }
            else if (tracks.RcCount == 0 && tracks.Count == 0)
            {
                log("player: epoch " + Epoch + ": " + what + " track " + index + " asked of a source with no " + what + " track");
            }
            else if (text && !CueCallbackSet)
            {
                log("player: epoch " + Epoch + ": text track " + index + " refused: the subtitle callback was not registered at PREPARED");
            }
            else if (tracks.RcCurrent == 0 && tracks.Current == index)
            {
                answer = index; // already the current track: nothing to call
                if (text) { WantedText = index; TextDeferred = false; CuesOn = true; }
                else WantedAudio = index;
            }
            else if (index == 0 && tracks.RcCount == 0 && tracks.Count == 1)
            {
                answer = 0; // the only track is the one the player plays, whatever it says of the current index
                if (text) { WantedText = 0; TextDeferred = false; CuesOn = true; }
                else WantedAudio = 0;
            }
            else if (tracks.RcCount == 0 && index >= tracks.Count)
            {
                log("player: epoch " + Epoch + ": " + what + " track " + index + " is not one of the " + tracks.Count + " tracks");
            }
            else if (text && !playing)
            {
                // Defer native text-track selection until DoPlay enters PLAYING (see file header, issue #1761).
                // Cues stay off until that PLAYING-time selection succeeds so the previous/default track cannot leak.
                answer = index;
                WantedText = index;
                TextDeferred = true;
                CuesOn = false;
                detail = " (deferred until playing)";
            }
            else
            {
                int rc = TrySelect(native, type, what, index, log);
                if (rc == 0)
                {
                    answer = index;
                    tracks.Current = index;
                    tracks.RcCurrent = 0;
                    if (text)
                    {
                        WantedText = index;
                        TextDeferred = false;
                        CuesOn = true;
                        int rcAfter = TryGetCurrent(native, type, out int after);
                        detail = " (current=" + FormatCurrent(rcAfter, after) + ")";
                    }
                    else
                    {
                        WantedAudio = index;
                    }
                }
            }
            log("player: epoch " + Epoch + ": " + what + " track " + index + " -> " + answer + (detail ?? ""));
            return answer;
        }

        // Called in DoPlay immediately after player_start returned 0 (the player is now in PLAYING, and any
        // startup resume seek has already landed). Applies any deferred text track, restores any text or audio
        // track that drifted across start, and reports either whether cues should be enabled once s.Playing is
        // live or that a deferred text-track selection failed (so DoPlay posts PLAYER_ERROR instead of STARTED).
        internal TrackStartResult OnStarted(ITrackNative native, Action<string> log)
        {
            bool cuesReady = false;
            if (WantedText >= 0)
            {
                int rcBefore = TryGetCurrent(native, MediaPlayerNative.STREAM_TYPE_TEXT, out int before);
                if (TextDeferred || (rcBefore == 0 && before != WantedText))
                {
                    bool wasDeferred = TextDeferred;
                    string action = wasDeferred ? "apply" : "restore";
                    TextDeferred = false;
                    int rcSel = TrySelect(native, MediaPlayerNative.STREAM_TYPE_TEXT, "text", WantedText, log);
                    int rcAfter = TryGetCurrent(native, MediaPlayerNative.STREAM_TYPE_TEXT, out int after);
                    log("player: epoch " + Epoch + ": text track " + action + " (start): want=" + WantedText
                        + " before=" + FormatCurrent(rcBefore, before) + " rc=" + rcSel
                        + " after=" + FormatCurrent(rcAfter, after));
                    if (rcSel == 0)
                    {
                        if (TextTracks != null) { TextTracks.Current = WantedText; TextTracks.RcCurrent = 0; }
                        cuesReady = true;
                    }
                    else
                    {
                        CuesOn = false;
                        SyncActualCurrent(TextTracks, rcAfter, after, rcBefore, before);
                        if (wasDeferred) return TrackStartResult.DeferredFailure(rcSel);
                    }
                }
                else
                {
                    cuesReady = true;
                }
            }
            if (WantedAudio >= 0)
            {
                int rcBefore = TryGetCurrent(native, MediaPlayerNative.STREAM_TYPE_AUDIO, out int before);
                if (rcBefore == 0 && before != WantedAudio)
                {
                    int rcSel = TrySelect(native, MediaPlayerNative.STREAM_TYPE_AUDIO, "audio", WantedAudio, log);
                    int rcAfter = TryGetCurrent(native, MediaPlayerNative.STREAM_TYPE_AUDIO, out int after);
                    log("player: epoch " + Epoch + ": audio track restore (start): want=" + WantedAudio
                        + " before=" + FormatCurrent(rcBefore, before) + " rc=" + rcSel
                        + " after=" + FormatCurrent(rcAfter, after));
                    if (rcSel == 0 && AudioTracks != null) { AudioTracks.Current = WantedAudio; AudioTracks.RcCurrent = 0; }
                    else if (rcSel != 0) SyncActualCurrent(AudioTracks, rcAfter, after, rcBefore, before);
                }
            }
            return TrackStartResult.Ok(cuesReady);
        }

        // Called in OnSeekDone. For a seek while PLAYING, checks whether the native player drifted off the
        // selected text or audio track and restores it; a READY-time startup seek is handled by OnStarted.
        internal void OnSeekDone(bool playing, ITrackNative native, Action<string> log)
        {
            if (!playing) return;
            if (WantedText >= 0)
            {
                int rcBefore = TryGetCurrent(native, MediaPlayerNative.STREAM_TYPE_TEXT, out int before);
                if (rcBefore == 0 && before != WantedText)
                {
                    int rcSel = TrySelect(native, MediaPlayerNative.STREAM_TYPE_TEXT, "text", WantedText, log);
                    int rcAfter = TryGetCurrent(native, MediaPlayerNative.STREAM_TYPE_TEXT, out int after);
                    log("player: epoch " + Epoch + ": text track restore (seek): want=" + WantedText
                        + " before=" + FormatCurrent(rcBefore, before) + " rc=" + rcSel
                        + " after=" + FormatCurrent(rcAfter, after));
                    if (rcSel == 0)
                    {
                        if (TextTracks != null) { TextTracks.Current = WantedText; TextTracks.RcCurrent = 0; }
                        CuesOn = true;
                    }
                    else
                    {
                        // Do not keep delivering cues from the drifted track as WantedText, and record the
                        // actual native track so a later re-selection of WantedText retries natively.
                        CuesOn = false;
                        SyncActualCurrent(TextTracks, rcAfter, after, rcBefore, before);
                    }
                }
                else
                {
                    log("player: epoch " + Epoch + ": text track after seek: want=" + WantedText
                        + " current=" + FormatCurrent(rcBefore, before));
                }
            }
            if (WantedAudio >= 0)
            {
                int rcBefore = TryGetCurrent(native, MediaPlayerNative.STREAM_TYPE_AUDIO, out int before);
                if (rcBefore == 0 && before != WantedAudio)
                {
                    int rcSel = TrySelect(native, MediaPlayerNative.STREAM_TYPE_AUDIO, "audio", WantedAudio, log);
                    int rcAfter = TryGetCurrent(native, MediaPlayerNative.STREAM_TYPE_AUDIO, out int after);
                    log("player: epoch " + Epoch + ": audio track restore (seek): want=" + WantedAudio
                        + " before=" + FormatCurrent(rcBefore, before) + " rc=" + rcSel
                        + " after=" + FormatCurrent(rcAfter, after));
                    if (rcSel == 0 && AudioTracks != null) { AudioTracks.Current = WantedAudio; AudioTracks.RcCurrent = 0; }
                    else if (rcSel != 0) SyncActualCurrent(AudioTracks, rcAfter, after, rcBefore, before);
                }
            }
        }

        private static void SyncActualCurrent(NativeTracks tracks, int rcAfter, int after, int rcBefore, int before)
        {
            if (tracks == null) return;
            if (rcAfter == 0) { tracks.Current = after; tracks.RcCurrent = 0; }
            else if (rcBefore == 0) { tracks.Current = before; tracks.RcCurrent = 0; }
        }

        private int TrySelect(ITrackNative native, int type, string what, int index, Action<string> log)
        {
            try
            {
                int rc = native.SelectTrack(type, index);
                if (rc != 0) log("player: epoch " + Epoch + ": player_select_track(" + what + ", " + index + ") returned " + rc);
                return rc;
            }
            catch (Exception e)
            {
                // An entry point missing on some firmware is a refused track, not a failed player (plx_host.h, PLAYER_TRACK).
                log("player: epoch " + Epoch + ": player_select_track threw " + e.GetType().Name + ": " + e.Message);
                return NativeTracks.NativeThrew;
            }
        }

        private static int TryGetCurrent(ITrackNative native, int type, out int index)
        {
            try
            {
                return native.GetCurrentTrack(type, out index);
            }
            catch (Exception)
            {
                index = -1;
                return NativeTracks.NativeThrew;
            }
        }

        private static string FormatCurrent(int rc, int index)
        {
            return rc == 0 ? index.ToString() : (rc == NativeTracks.NativeThrew ? "threw" : "rc " + rc);
        }
    }
}
