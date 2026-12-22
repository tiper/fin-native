using System;
using System.Collections.Generic;
using PlxHost;

// Stub the two stream-type constants so TrackPolicy.cs compiles against net8.0 without P/Invoke bindings.
namespace PlxHost
{
    internal static class MediaPlayerNative
    {
        internal const int STREAM_TYPE_AUDIO = 1;
        internal const int STREAM_TYPE_TEXT = 3;
    }
}

internal static class TrackPolicyTests
{
    private enum PlayerState { Ready, Playing, Paused }

    // Models Samsung Tizen 10.0 (QN65S85FAFXZC, issue #1761):
    // - player_select_track(TEXT, idx) in READY returns 0, yet the pipeline stays on track 0 after Seek + Start;
    // - moreover, if called in READY, a firmware wrapper may cache idx as its selected index and treat a repeat
    //   call with the same idx in PLAYING as a no-op (StrictNoOpSameReadyIndex = true);
    // - player_select_track(TEXT, idx) in PLAYING switches the active text track cleanly.
    private sealed class FakeNativePlayer : ITrackNative
    {
        internal PlayerState State = PlayerState.Ready;
        internal int ActiveAudio;
        internal int ActiveText;
        internal int ReportedAudio;
        internal int ReportedText;
        internal bool ReadyTextSelectIgnored;
        internal bool ReadyTextPoisonsCache;
        internal bool SeekResetsTextToZero;
        internal bool SeekResetsAudioToZero;
        internal bool FailGetCurrentTrack;
        internal int SelectTextRc;
        internal bool ThrowOnSelectText;
        internal readonly List<string> Calls = new List<string>();

        private int cachedText = 0;

        public int SelectTrack(int streamType, int index)
        {
            string kind = streamType == MediaPlayerNative.STREAM_TYPE_TEXT ? "text" : "audio";
            Calls.Add(State + ":select(" + kind + "," + index + ")");
            if (streamType == MediaPlayerNative.STREAM_TYPE_TEXT)
            {
                if (ThrowOnSelectText) throw new EntryPointNotFoundException("player_select_track");
                if (SelectTextRc != 0) return SelectTextRc;
                if (State != PlayerState.Playing && ReadyTextSelectIgnored)
                {
                    if (ReadyTextPoisonsCache) cachedText = index;
                    // Returns 0 (PLAYER_ERROR_NONE) while ActiveText remains unchanged!
                    return 0;
                }
                if (ReadyTextPoisonsCache && index == cachedText && index != ActiveText)
                {
                    // Cached index matches: wrapper short-circuits without switching pipeline.
                    return 0;
                }
                cachedText = index;
                ActiveText = index;
                ReportedText = index;
                return 0;
            }
            ActiveAudio = index;
            ReportedAudio = index;
            return 0;
        }

        public int GetCurrentTrack(int streamType, out int index)
        {
            if (FailGetCurrentTrack) { index = -1; return -22; }
            index = streamType == MediaPlayerNative.STREAM_TYPE_TEXT ? ReportedText : ReportedAudio;
            return 0;
        }

        internal void Seek()
        {
            Calls.Add(State + ":seek");
            if (SeekResetsTextToZero)
            {
                ActiveText = 0;
                ReportedText = 0;
                cachedText = 0;
            }
            if (SeekResetsAudioToZero)
            {
                ActiveAudio = 0;
                ReportedAudio = 0;
            }
        }

        internal void Start()
        {
            Calls.Add(State + ":start");
            State = PlayerState.Playing;
        }

        internal void Pause()
        {
            Calls.Add(State + ":pause");
            State = PlayerState.Paused;
        }
    }

    private static NativeTracks Tracks(int count, int current, int rcCurrent = 0)
    {
        return new NativeTracks { RcCount = 0, Count = count, RcCurrent = rcCurrent, Current = current };
    }

    private static void Assert(bool cond, string message)
    {
        if (!cond) throw new Exception("ASSERTION FAILED: " + message);
    }

    private static void Test_Issue1761_StartupTextTrackDeferredUntilPlaying()
    {
        var player = new FakeNativePlayer { ReadyTextSelectIgnored = true, ReadyTextPoisonsCache = true };
        var state = new TrackSelectionState(1)
        {
            AudioTracks = Tracks(2, 0),
            TextTracks = Tracks(37, 0),
            CueCallbackSet = true,
        };
        var logs = new List<string>();

        // Startup sequence from backend_startup.rs: Audio -> Subtitle -> Seek -> Play.
        Assert(state.ApplyTrack(false, 0, false, player, logs.Add) == 0, "audio 0 accepted");
        Assert(state.ApplyTrack(true, 1, false, player, logs.Add) == 1, "text 1 accepted in READY");

        // Before Playing, track 0 cues must NOT leak through while track 1 has not been selected natively.
        Assert(!state.CuesOn, "cues must stay off until track 1 is actually selected in PLAYING");
        Assert(!player.Calls.Contains("Ready:select(text,1)"), "must not call player_select_track(text, 1) in READY");

        // Resume seek in READY.
        player.Seek();
        state.OnSeekDone(false, player, logs.Add);

        // Start transitions READY -> PLAYING and applies track 1 natively.
        player.Start();
        TrackStartResult started = state.OnStarted(player, logs.Add);
        Assert(!started.DeferredTextFailed && started.CuesReady, "deferred text track apply must succeed");
        if (started.CuesReady) state.CuesOn = true;

        Assert(player.ActiveText == 1, "expected active text track 1 after Start, got " + player.ActiveText);
        Assert(state.CuesOn, "cues must be enabled once track 1 is selected in PLAYING");
        Assert(player.Calls.Contains("Playing:select(text,1)"), "expected Playing:select(text,1) in " + string.Join(", ", player.Calls));
    }

    private static void Test_DefaultTrackZeroNeedsNoSelectCall()
    {
        var player = new FakeNativePlayer { ReadyTextSelectIgnored = true };
        var state = new TrackSelectionState(1)
        {
            TextTracks = Tracks(2, 0),
            CueCallbackSet = true,
        };
        var logs = new List<string>();

        Assert(state.ApplyTrack(true, 0, false, player, logs.Add) == 0, "text 0 accepted");
        Assert(state.CuesOn, "default track 0 enables cues immediately");
        player.Start();
        TrackStartResult started = state.OnStarted(player, logs.Add);
        Assert(!started.DeferredTextFailed && started.CuesReady, "cues remain active on start");
        Assert(player.ActiveText == 0, "active text remains 0");
        Assert(!player.Calls.Contains("Playing:select(text,0)"), "no redundant select for already-current track 0");
    }

    private static void Test_MidPlaySwitchRunsImmediatelyInPlaying()
    {
        var player = new FakeNativePlayer { ReadyTextSelectIgnored = true };
        var state = new TrackSelectionState(1)
        {
            TextTracks = Tracks(37, 0),
            CueCallbackSet = true,
        };
        var logs = new List<string>();

        Assert(state.ApplyTrack(true, 1, false, player, logs.Add) == 1, "text 1 accepted in READY");
        player.Start();
        if (state.OnStarted(player, logs.Add).CuesReady) state.CuesOn = true;
        Assert(player.ActiveText == 1, "track 1 active");

        Assert(state.ApplyTrack(true, 3, true, player, logs.Add) == 3, "mid-play switch to 3");
        Assert(player.ActiveText == 3, "track 3 active immediately");

        Assert(state.ApplyTrack(true, 1, true, player, logs.Add) == 1, "mid-play switch back to 1");
        Assert(player.ActiveText == 1, "track 1 active again");
    }

    private static void Test_MidPlaySeekDriftRestoresTextAndAudioTrack()
    {
        var player = new FakeNativePlayer { ReadyTextSelectIgnored = true, SeekResetsTextToZero = true, SeekResetsAudioToZero = true };
        var state = new TrackSelectionState(1)
        {
            AudioTracks = Tracks(2, 0),
            TextTracks = Tracks(37, 0),
            CueCallbackSet = true,
        };
        var logs = new List<string>();

        Assert(state.ApplyTrack(false, 1, false, player, logs.Add) == 1, "audio 1 accepted");
        Assert(state.ApplyTrack(true, 1, false, player, logs.Add) == 1, "text 1 accepted");
        player.Start();
        if (state.OnStarted(player, logs.Add).CuesReady) state.CuesOn = true;
        Assert(player.ActiveText == 1 && player.ActiveAudio == 1, "both tracks 1 after start");

        // Mid-play seek resets firmware tracks to 0.
        player.Seek();
        Assert(player.ActiveText == 0 && player.ActiveAudio == 0, "seek reset both to 0");
        state.OnSeekDone(true, player, logs.Add);
        Assert(player.ActiveText == 1, "OnSeekDone restored text track 1");
        Assert(player.ActiveAudio == 1, "OnSeekDone restored audio track 1");

        // If seek restore fails, cues turn off (no wrong-track leak) and current syncs to 0 so a later pick retries.
        player.SelectTextRc = -22;
        player.Seek();
        state.OnSeekDone(true, player, logs.Add);
        Assert(!state.CuesOn, "failed seek restore must disable cues");
        Assert(state.TextTracks.Current == 0, "failed seek restore syncs TextTracks.Current to actual 0");
        player.SelectTextRc = 0;
        Assert(state.ApplyTrack(true, 1, true, player, logs.Add) == 1, "re-selecting track 1 after failed restore retries natively");
        Assert(player.ActiveText == 1 && state.CuesOn, "re-selecting track 1 restored native track and cues");
    }

    private static void Test_PausedSwitchDeferredAndRevertingCancelsDeferral()
    {
        var player = new FakeNativePlayer { ReadyTextSelectIgnored = true, ReadyTextPoisonsCache = true };
        var state = new TrackSelectionState(1)
        {
            TextTracks = Tracks(37, 0),
            CueCallbackSet = true,
        };
        var logs = new List<string>();

        Assert(state.ApplyTrack(true, 1, false, player, logs.Add) == 1, "text 1 in READY");
        player.Start();
        if (state.OnStarted(player, logs.Add).CuesReady) state.CuesOn = true;

        // Pause -> switch to 3 -> switch back to 1 while still paused -> resume.
        player.Pause();
        Assert(state.ApplyTrack(true, 3, false, player, logs.Add) == 3, "text 3 deferred while paused");
        Assert(!state.CuesOn, "cues off while switch deferred");
        Assert(player.ActiveText == 1, "native track untouched while paused");

        Assert(state.ApplyTrack(true, 1, false, player, logs.Add) == 1, "reverting to 1 while paused cancels deferral");
        Assert(state.CuesOn, "cues back on for track 1");
        player.Calls.Clear();
        player.Start();
        TrackStartResult resumed = state.OnStarted(player, logs.Add);
        Assert(!resumed.DeferredTextFailed && resumed.CuesReady, "resume keeps track 1");
        Assert(player.ActiveText == 1, "track 1 still active");
        Assert(!player.Calls.Contains("Playing:select(text,3)"), "cancelled deferred track 3 must not be applied");

        // Pause -> switch to 3 -> resume applies 3.
        player.Pause();
        Assert(state.ApplyTrack(true, 3, false, player, logs.Add) == 3, "text 3 deferred while paused");
        player.Start();
        if (state.OnStarted(player, logs.Add).CuesReady) state.CuesOn = true;
        Assert(player.ActiveText == 3, "track 3 applied on resume");
        Assert(state.CuesOn, "cues enabled after resume apply");
    }

    private static void Test_InvalidOrRefusedTracksLeavePreviousStateUntouched()
    {
        var player = new FakeNativePlayer();
        var state = new TrackSelectionState(1)
        {
            TextTracks = Tracks(2, 0),
            CueCallbackSet = true,
        };
        var logs = new List<string>();

        Assert(state.ApplyTrack(true, -1, false, player, logs.Add) == TrackSelectionState.TrackRefused, "negative refused");
        Assert(state.ApplyTrack(true, 2, false, player, logs.Add) == TrackSelectionState.TrackRefused, "out of range refused");
        Assert(!state.CuesOn, "cues stay off after refusals");

        state.CueCallbackSet = false;
        Assert(state.ApplyTrack(true, 0, false, player, logs.Add) == TrackSelectionState.TrackRefused, "missing cue cb refused");

        // Deferred select failure on Start reports DeferredTextFailed (so DoPlay posts PLAYER_ERROR instead of
        // hiding the missing subtitle behind PLAYER_STARTED), keeps CuesOn false, and syncs actual current track.
        state.CueCallbackSet = true;
        player.SelectTextRc = -22;
        Assert(state.ApplyTrack(true, 1, false, player, logs.Add) == 1, "text 1 deferred in READY");
        player.Start();
        TrackStartResult failedStart = state.OnStarted(player, logs.Add);
        Assert(failedStart.DeferredTextFailed && failedStart.DeferredTextRc == -22, "deferred native error must surface to DoPlay");
        Assert(!failedStart.CuesReady && !state.CuesOn, "failed deferred select must not enable cues for wrong track");
        Assert(state.TextTracks.Current == 0, "failed deferred select syncs TextTracks.Current to actual 0");

        // Deferred select throwing a missing-entry-point exception also surfaces DeferredTextFailed with NativeThrew.
        player.SelectTextRc = 0;
        player.ThrowOnSelectText = true;
        player.Pause();
        Assert(state.ApplyTrack(true, 1, false, player, logs.Add) == 1, "text 1 deferred while paused");
        player.Start();
        TrackStartResult threwStart = state.OnStarted(player, logs.Add);
        Assert(threwStart.DeferredTextFailed && threwStart.DeferredTextRc == NativeTracks.NativeThrew, "deferred throw must surface to DoPlay");
        Assert(!threwStart.CuesReady && !state.CuesOn, "thrown deferred select must not enable cues");

        // Recovery in PLAYING once the native call works again.
        player.ThrowOnSelectText = false;
        Assert(state.ApplyTrack(true, 1, true, player, logs.Add) == 1, "retry in PLAYING succeeds");
        Assert(player.ActiveText == 1 && state.CuesOn, "retry switched native track to 1 and enabled cues");

        // Non-deferred drift restore failure on Start disables cues and syncs Current without DeferredTextFailed.
        player.Pause();
        player.ActiveText = 0;
        player.ReportedText = 0;
        player.SelectTextRc = -22;
        player.Start();
        TrackStartResult driftFail = state.OnStarted(player, logs.Add);
        Assert(!driftFail.DeferredTextFailed && !driftFail.CuesReady && !state.CuesOn, "non-deferred drift failure disables cues without deferred error");
        Assert(state.TextTracks.Current == 0, "drift failure syncs TextTracks.Current to actual 0");
        player.SelectTextRc = 0;
        Assert(state.ApplyTrack(true, 1, true, player, logs.Add) == 1, "re-select track 1 after drift failure");

        // A missing entry point (throw) during immediate PLAYING select is a refused track, not an unhandled exception.
        player.ThrowOnSelectText = true;
        Assert(state.ApplyTrack(true, 0, true, player, logs.Add) == TrackSelectionState.TrackRefused, "throw refused");
        Assert(player.ActiveText == 1 && state.CuesOn, "throw keeps previous track active");
    }

    private static void Test_SoleTrackWithFailedCurrentReadNeedsNoSelectCall()
    {
        var player = new FakeNativePlayer { FailGetCurrentTrack = true };
        var state = new TrackSelectionState(1)
        {
            TextTracks = Tracks(1, -1, rcCurrent: -22),
            CueCallbackSet = true,
        };
        var logs = new List<string>();

        Assert(state.ApplyTrack(true, 0, false, player, logs.Add) == 0, "sole track 0 accepted");
        player.Start();
        TrackStartResult soleStart = state.OnStarted(player, logs.Add);
        Assert(!soleStart.DeferredTextFailed && soleStart.CuesReady, "sole track stays active");
        Assert(!player.Calls.Contains("Playing:select(text,0)"), "sole track makes no select call");
    }

    public static int Main()
    {
        var tests = new (string Name, Action Run)[]
        {
            ("Issue1761_StartupTextTrackDeferredUntilPlaying", Test_Issue1761_StartupTextTrackDeferredUntilPlaying),
            ("DefaultTrackZeroNeedsNoSelectCall", Test_DefaultTrackZeroNeedsNoSelectCall),
            ("MidPlaySwitchRunsImmediatelyInPlaying", Test_MidPlaySwitchRunsImmediatelyInPlaying),
            ("MidPlaySeekDriftRestoresTextAndAudioTrack", Test_MidPlaySeekDriftRestoresTextAndAudioTrack),
            ("PausedSwitchDeferredAndRevertingCancelsDeferral", Test_PausedSwitchDeferredAndRevertingCancelsDeferral),
            ("InvalidOrRefusedTracksLeavePreviousStateUntouched", Test_InvalidOrRefusedTracksLeavePreviousStateUntouched),
            ("SoleTrackWithFailedCurrentReadNeedsNoSelectCall", Test_SoleTrackWithFailedCurrentReadNeedsNoSelectCall),
        };
        int failed = 0;
        foreach (var (name, run) in tests)
        {
            try
            {
                run();
                Console.WriteLine("PASS " + name);
            }
            catch (Exception e)
            {
                failed++;
                Console.WriteLine("FAIL " + name + ": " + e.Message);
            }
        }
        Console.WriteLine("test result: " + (failed == 0 ? "ok" : "FAILED") + ". " + (tests.Length - failed) + " passed; " + failed + " failed");
        return failed == 0 ? 0 : 1;
    }
}
