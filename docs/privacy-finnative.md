# FinNative Privacy Policy

Applies to FinNative builds made from this repository. Last updated 26 December 2026. The same
policy is in the app, under Settings → Legal → Privacy policy.

## Who is responsible for FinNative data

Tiago ([github.com/tiper](https://github.com/tiper)), who maintains FinNative, is responsible only
for the data FinNative stores on this television.

## Your Jellyfin server

To sign you in, browse and play your media and keep your watch progress, FinNative talks only to
the Jellyfin server you sign in to, and, while you sign in, looks for Jellyfin servers on your home
network. It tells that server this app's name and version, the device name “LG TV” with this
television's model and a random device identifier, and reports what you play and how far you got,
so the server can keep your progress and list this television among its devices. Those requests are
handled by the server and whoever runs it, under their own terms. FinNative's developer does not
receive them.

## SyncPlay

SyncPlay lets people signed in to the same Jellyfin server watch the same title together. It runs
on that server's SyncPlay and on nothing else: FinNative connects to no relay or other service for
it. While you are in a group, the server receives the group's name when you create it, the titles
you start for the group, and your player's state: play, pause, seek, buffering and ready, each with
the playback position and the time it happened. Everyone in the group sees your Jellyfin user name,
the group's name and what it plays. Those requests are handled by the server and whoever runs it, under
their own terms. FinNative's developer receives none of it.

## Data stored on this television

FinNative stores the address and identifier of your Jellyfin server and the access token the server
issued when you signed in, never your password. It also keeps your Home library choices, your
recent searches, the audio and subtitle tracks you picked for each show, your playback quality,
Direct Play and app language preferences, downloaded artwork cached as bounded files for reuse
across restarts, and local technical logs: an event log and an error-output log, each emptied every
time the app launches, a crash log that is kept until the television restarts, and a bounded
storage status snapshot. It keeps no bookmark of its own for where you stopped watching: playback
position is held by your Jellyfin server. Delete all local data in Settings signs out and removes
FinNative data from this television.

## No reports

FinNative sends no crash reports, analytics or other data to its developer or to anyone else.
Apart from the requests to your Jellyfin server described above, nothing leaves this television,
and its logs stay on it. The one exception is an actor's filmography: opening a person's page asks The
Movie Database (TMDB) for that person's credits, naming only their TMDB number and the app
language. TMDB handles that request under its own privacy policy.

## Retention

Signing out removes your sign-in, your Jellyfin server's address and token, and the cached
artwork. Your app language preference belongs to this television and is kept when you sign out.
The event log and the error-output log are emptied every time the app launches, the crash log is
kept until the television restarts (the television clears its temporary storage then), and the
storage snapshot is replaced when its bounded status changes. Delete all local data removes all of
it.

## Uninstalling

Removing FinNative removes the application, but webOS gives an application no way to run code as
it is removed, so anything kept outside the application's own directory can survive. Your sign-in
is deliberately kept there so that reinstalling does not sign you out, and so is your app language
preference. Use Delete all local data **before** uninstalling if you want nothing of FinNative left
on this television.

## Contact and non-affiliation

Privacy questions: <https://github.com/tiper/fin-native/issues>. Security vulnerabilities: report
them privately, as [SECURITY.md](../SECURITY.md) describes.

FinNative is an independent, unofficial application. It is not endorsed by the Płyń project,
and it is not produced by, endorsed by, or affiliated with the Jellyfin project, Plex, Inc. or LG
Electronics Inc.

## The reporting code FinNative inherits

FinNative is built on Płyń, whose code can send optional crash reports and product analytics, but
only from a build that carries a Sentry DSN and a PostHog key. **Builds made from this repository
carry neither**, so FinNative never asks about reports and none of that happens in them. Płyń's
own policy, [PRIVACY.md](../PRIVACY.md), is the exact account of what that code would send in a
build whose maker compiled in their own keys. Whoever makes such a build is responsible for those
reports and must publish their own contact; FinNative's maintainer receives nothing from them.
