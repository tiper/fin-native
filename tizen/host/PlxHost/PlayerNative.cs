// The device's media player library, as the host calls it: the C API of libcapi-media-player (Tizen Native `player.h`).
//
// WHY P/INVOKE AND NOT Tizen.Multimedia.Player. The window the library draws into is an Ecore_Wl2_Window* that libplx.so made itself
// (rust-modules/platform-tizen/src/ecore.rs, `ecore_wl2_window_new`), and at TFM tizen80 (TizenFX API8) the managed `Display` class has only
// three constructors, none of which takes a raw window: `Display(MediaView)`, `Display(ElmSharp.Window)` and `Display(NUI.Window)`. The NUI one
// is the one that reaches an Ecore window, and it does so by calling `player_set_ecore_wl_display(handle, OVERLAY, window, x, y, w, h)`. This
// file makes that same call with our window. TizenFX is a thin wrapper over these entry points, so it is also the reference for the call order
// and the error codes (https://github.com/Samsung/TizenFX, branch API8: src/Tizen.Multimedia.MediaPlayer/Interop/Interop.Player.cs,
// Interop.Display.cs, Player/Player.Properties.cs `ApplyEcoreWindow`). The same library is what the field project nuvio's tizen-tpk/Video.cs
// P/Invokes (`player_set_display_mode`). MEASURED on the emulator 2026-11-22 (TV 10.0 x86_64, a probe on a scratch branch, a local clip): this
// whole chain returns PLAYER_ERROR_NONE on every call; prepare_async completes in 250-520 ms; the play position advances in real time; the
// completed callback fires at the end with the native state still PLAYING until player_stop (so the host does not read the state to validate
// a completion); a player with NO display does not advance, so the display is bound before prepare. UNVERIFIED on a Samsung set
// (docs/tizen.md, "The media player").
//
// The library is the device's own, opened by name at run time. It is not in the package (tizen/package.py ALLOWED_BIN/ALLOWED_LIB are
// unchanged) and THIRD-PARTY-NOTICES.md section 2.8 lists it with the other libraries opened by name.
//
// Every int return is a player_error_e: 0 is PLAYER_ERROR_NONE. `player_h` is a pointer (IntPtr). A C99 `bool` argument is passed as an int,
// which is what the register holds on both x86_64 and ARM.

using System;
using System.Runtime.InteropServices;

namespace PlxHost
{
    internal static class MediaPlayerNative
    {
        internal const string MediaLib = "libcapi-media-player.so.0";

        // The Ecore side, to find the window libplx.so made (the library is the one libplx.so itself opens by name; THIRD-PARTY-NOTICES.md 2.8).
        internal const string EcoreLib = "libecore_wl2.so.1";

        // Ecore_Wl2_Display *ecore_wl2_connected_display_get(const char *name); NULL name = the default display (the one libplx connected).
        [DllImport(EcoreLib, CallingConvention = CallingConvention.Cdecl)]
        internal static extern IntPtr ecore_wl2_connected_display_get(IntPtr name);

        // Ecore_Wl2_Window *ecore_wl2_display_window_find(Ecore_Wl2_Display *display, unsigned int id).
        [DllImport(EcoreLib, CallingConvention = CallingConvention.Cdecl)]
        internal static extern IntPtr ecore_wl2_display_window_find(IntPtr display, uint id);

        // player_display_type_e: PLAYER_DISPLAY_TYPE_OVERLAY.
        internal const int DISPLAY_TYPE_OVERLAY = 0;

        // player_display_mode_e: PLAYER_DISPLAY_MODE_LETTER_BOX.
        internal const int DISPLAY_MODE_LETTER_BOX = 0;

        // void (*)(void *user_data): prepared, completed and seek-completed.
        [UnmanagedFunctionPointer(CallingConvention.Cdecl)]
        internal delegate void VoidCallback(IntPtr userData);

        // void (*)(int value, void *user_data): error (error code), buffering (percent) and interrupted (interrupted code).
        [UnmanagedFunctionPointer(CallingConvention.Cdecl)]
        internal delegate void IntCallback(int value, IntPtr userData);

        [DllImport(MediaLib, CallingConvention = CallingConvention.Cdecl)]
        internal static extern int player_create(out IntPtr player);

        [DllImport(MediaLib, CallingConvention = CallingConvention.Cdecl)]
        internal static extern int player_destroy(IntPtr player);

        [DllImport(MediaLib, CallingConvention = CallingConvention.Cdecl)]
        internal static extern int player_set_uri(IntPtr player, [MarshalAs(UnmanagedType.LPUTF8Str)] string uri);

        // player_set_ecore_wl_display(player, type, Ecore_Wl2_Window *window, x, y, w, h). The window is the one libplx.so made, found with the two calls above.
        [DllImport(MediaLib, CallingConvention = CallingConvention.Cdecl)]
        internal static extern int player_set_ecore_wl_display(IntPtr player, int type, IntPtr ecoreWindow, int x, int y, int width, int height);

        [DllImport(MediaLib, CallingConvention = CallingConvention.Cdecl)]
        internal static extern int player_set_display_mode(IntPtr player, int mode);

        [DllImport(MediaLib, CallingConvention = CallingConvention.Cdecl)]
        internal static extern int player_prepare_async(IntPtr player, VoidCallback prepared, IntPtr userData);

        [DllImport(MediaLib, CallingConvention = CallingConvention.Cdecl)]
        internal static extern int player_unprepare(IntPtr player);

        [DllImport(MediaLib, CallingConvention = CallingConvention.Cdecl)]
        internal static extern int player_start(IntPtr player);

        [DllImport(MediaLib, CallingConvention = CallingConvention.Cdecl)]
        internal static extern int player_pause(IntPtr player);

        [DllImport(MediaLib, CallingConvention = CallingConvention.Cdecl)]
        internal static extern int player_stop(IntPtr player);

        // player_set_play_position(player, int millisecond, bool accurate, player_seek_completed_cb callback, void *user_data)
        [DllImport(MediaLib, CallingConvention = CallingConvention.Cdecl)]
        internal static extern int player_set_play_position(IntPtr player, int millisecond, int accurate, VoidCallback seekCompleted, IntPtr userData);

        [DllImport(MediaLib, CallingConvention = CallingConvention.Cdecl)]
        internal static extern int player_get_play_position(IntPtr player, out int millisecond);

        [DllImport(MediaLib, CallingConvention = CallingConvention.Cdecl)]
        internal static extern int player_get_duration(IntPtr player, out int duration);

        [DllImport(MediaLib, CallingConvention = CallingConvention.Cdecl)]
        internal static extern int player_get_video_size(IntPtr player, out int width, out int height);

        [DllImport(MediaLib, CallingConvention = CallingConvention.Cdecl)]
        internal static extern int player_set_completed_cb(IntPtr player, VoidCallback completed, IntPtr userData);

        [DllImport(MediaLib, CallingConvention = CallingConvention.Cdecl)]
        internal static extern int player_set_error_cb(IntPtr player, IntCallback error, IntPtr userData);

        [DllImport(MediaLib, CallingConvention = CallingConvention.Cdecl)]
        internal static extern int player_set_buffering_cb(IntPtr player, IntCallback buffering, IntPtr userData);

        [DllImport(MediaLib, CallingConvention = CallingConvention.Cdecl)]
        internal static extern int player_set_interrupted_cb(IntPtr player, IntCallback interrupted, IntPtr userData);

        // The audio tracks (TizenFX API8 Interop.Player.cs GetTrackCount / SelectTrack / GetCurrentTrack / GetTrackLanguageCode, the entry points
        // PlayerTrackInfo.cs wraps). player_stream_type_e: PLAYER_STREAM_TYPE_AUDIO is 1 (PlayerEnums.cs StreamType: Audio = 1, Video, Text).
        // All four are valid only in the READY, PLAYING or PAUSED state (PlayerTrackInfo.cs ValidatePlayerState), so never before PREPARED;
        // an index is valid when 0 <= index < player_get_track_count (PlayerTrackInfo.cs `Selected`). UNVERIFIED on a Samsung set: that the
        // native index numbers the audio streams in the container's order, which is PMS's (docs/tizen.md, "The audio track is selected").
        internal const int STREAM_TYPE_AUDIO = 1;

        [DllImport(MediaLib, CallingConvention = CallingConvention.Cdecl)]
        internal static extern int player_get_track_count(IntPtr player, int type, out int count);

        [DllImport(MediaLib, CallingConvention = CallingConvention.Cdecl)]
        internal static extern int player_select_track(IntPtr player, int type, int index);

        [DllImport(MediaLib, CallingConvention = CallingConvention.Cdecl)]
        internal static extern int player_get_current_track(IntPtr player, int type, out int index);

        // player_get_track_language_code(player, type, index, char **code): `code` is allocated by the library and released by the caller with
        // free(); TizenFX frees it with LibcSupport.Free. Marshal.FreeHGlobal is free() on every non-Windows .NET runtime.
        [DllImport(MediaLib, CallingConvention = CallingConvention.Cdecl)]
        internal static extern int player_get_track_language_code(IntPtr player, int type, int index, out IntPtr code);

        // The text tracks: the same four calls with PLAYER_STREAM_TYPE_TEXT (3). MEASURED on the emulator 2026-11-26 (TV 10.0 x86_64, a probe on
        // the scratch branch claude/tizen-subtitle-probe, MKV clips with SubRip and ASS streams): the count and the ISO 639-1 codes are read in
        // READY; select returns 0 at PREPARED and mid-play (4-5 ms) and the next cue comes from the new track. On a retail Samsung QN65S85FAFXZC
        // (Tizen 10.0, issue #1761), select in READY before Seek + Start returned 0 yet kept delivering track 0 until select was called in PLAYING,
        // so TrackPolicy.cs defers non-current text-track selection until DoPlay enters PLAYING.
        internal const int STREAM_TYPE_TEXT = 3;

        // player_subtitle_updated_cb: void (*)(unsigned long duration, char *text, void *user_data). `unsigned long` is pointer-sized on both
        // LP64 x86_64 and ILP32 ARM, so it is a UIntPtr. `text` is the player's NUL-terminated UTF-8, valid only during the call.
        [UnmanagedFunctionPointer(CallingConvention.Cdecl)]
        internal delegate void SubtitleCallback(UIntPtr duration, IntPtr text, IntPtr userData);

        // player_set_subtitle_updated_cb(player, callback, user_data). MEASURED on the emulator 2026-11-26: returns 0 before prepare and in
        // READY; with it the embedded text track's cues arrive WITHOUT player_set_subtitle_path, on a thread of the player's own, each when it
        // is due (a 2000 ms cue at a 2003 ms position), an EMPTY text with duration 0 when it ends and right after a seek, none while paused;
        // SubRip tags and ASS override blocks are already removed and a line break is "\n". The player draws no subtitle of its own, with or
        // without the callback.
        [DllImport(MediaLib, CallingConvention = CallingConvention.Cdecl)]
        internal static extern int player_set_subtitle_updated_cb(IntPtr player, SubtitleCallback callback, IntPtr userData);
    }
}
