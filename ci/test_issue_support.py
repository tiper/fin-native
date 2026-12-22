#!/usr/bin/env python3
"""Exercise support admission, validated AI replies and ownership without GitHub or a model."""
from __future__ import annotations

import unittest

import issue_support
from issue_support import (
    GUIDE, MAX_REPLY_CHARS, has_exposed_credential, provided_fields, support_preview, support_turn,
    thread_revision, validate_reply,
)

REPORTER = {"login": "reporter", "id": 10, "type": "User"}
BOT = {"login": "github-actions[bot]", "id": 20, "type": "Bot"}
NATIVE = {"login": "pullfrog[bot]", "id": 22, "type": "Bot"}
MAINTAINER = {"login": "maintainer", "id": 30, "type": "User"}
REPORT = {
    "state": "open", "locked": False, "assignees": [], "user": REPORTER,
    "author_association": "NONE", "title": "Playback sometimes fails",
    "body": "### TV model\n\nOLED55C9\n\n### webOS version\n\n_Not sure_\n\n### Płyń version\n\n0.11.0",
    "labels": [{"name": "user-report"}], "type": {"name": "Bug"},
}


def comment(number, body, user=REPORTER, association="NONE"):
    return {"id": number, "body": body, "user": user, "author_association": association}


def asked(number, topic="reply", user=BOT):
    return comment(number, f"<!-- plxnative-support:v1 topic={topic} -->\nQuestion", user)


class Support(unittest.TestCase):
    def test_intake_uses_external_open_reports_and_tracks_known_form_fields(self):
        self.assertEqual(provided_fields(REPORT["body"]), {"tv_model", "app_version"})
        self.assertIsNone(support_turn(REPORT, [], "off", 0))
        for mode in ("shadow", "public"):
            turn = support_turn(REPORT, [], mode, 0)
            self.assertEqual(turn.phase, "intake")
            self.assertTrue(turn.can_reply)
            self.assertEqual(turn.known_fields, ("app_version", "tv_model"))
        self.assertEqual(support_turn(dict(REPORT, state="closed"), [], "preview", 0).phase, "preview")
        for edits in ({"state": "closed"}, {"locked": True}, {"assignees": [MAINTAINER]},
                      {"type": {"name": "Feature"}}, {"type": {"name": "Task"}},
                      {"author_association": "MEMBER"}, {"labels": [{"name": "ready"}]}):
            self.assertIsNone(support_turn(dict(REPORT, **edits), [], "public", 0), edits)

    def test_latest_reporter_evidence_can_resume_intake_or_advance_bot_thread(self):
        newest = comment(4, "webOS 25")
        prior = asked(1, "platform")
        forged = comment(1, prior["body"])
        for thread in ([newest], [forged, newest]):
            turn = support_turn(REPORT, thread, "public", 4)
            self.assertEqual((turn.phase, turn.can_reply, turn.replies, turn.reporter_comment),
                             ("intake", True, 0, 4))
        for bad in (
            [prior, comment(4, "Thanks!")],
            [prior, comment(4, "> quoted log\n\nSame")],
            [prior, comment(4, "I can reproduce this", MAINTAINER)],
            [prior, comment(2, "webOS 25"), newest],
            [prior, newest, comment(5, "Only at 4 Mbps")],
        ):
            self.assertIsNone(support_turn(REPORT, bad, "public", 4), bad)
        for mode in ("shadow", "public"):
            turn = support_turn(REPORT, [prior, newest], mode, 4)
            self.assertEqual((turn.phase, turn.can_reply, turn.replies, turn.reporter_comment),
                             ("followup", True, 1, 4), mode)
        self.assertIsNone(support_turn(REPORT, [prior, newest], "off", 4))
        self.assertIsNone(support_turn(REPORT, [prior, newest, asked(5, "reply")], "public", 4))

    def test_maintainer_or_native_reply_takes_ownership(self):
        prior = asked(1, "platform")
        followup = comment(4, "webOS 25")
        for handoff in (comment(2, "I will investigate", MAINTAINER, "MEMBER"),
                        comment(2, "Native enrichment", NATIVE)):
            self.assertIsNone(support_turn(REPORT, [prior, handoff, followup], "public", 4))
            self.assertIsNone(support_turn(REPORT, [handoff], "public", 0))

    def test_pullfrog_support_reply_advances_the_thread_and_caps_reply_budget(self):
        limit = issue_support.MAX_SUPPORT_REPLIES
        history = [asked(i, "reply", NATIVE if i % 2 == 0 else BOT) for i in range(1, limit + 1)]
        followup = comment(limit + 1, "The event log ends at the decoder error")
        self.assertIsNone(support_turn(REPORT, history, "public", 0))
        turn = support_turn(REPORT, history + [followup], "public", limit + 1)
        self.assertEqual((turn.phase, turn.replies, turn.can_reply), ("followup", limit, False))
        self.assertNotEqual(thread_revision(REPORT, history[:1]), thread_revision(REPORT, history))

    def test_reply_budget_allows_one_final_handoff_and_prevents_comment_floods(self):
        reply_limit = issue_support.MAX_SUPPORT_REPLIES
        update_limit = issue_support.MAX_REPORTER_UPDATES
        history = [asked(i, "reply") for i in range(1, reply_limit + 1)]
        final_id = reply_limit + 1
        history.append(comment(final_id, "Failure code 100"))
        turn = support_turn(REPORT, history, "public", final_id)
        self.assertFalse(turn.can_reply)
        self.assertEqual(support_preview(turn, {"outcome": "ask", "reply": "Another question?"}, [])["reply"], "")
        self.assertIn("reply budget is spent", issue_support.support_instructions(turn))
        spent = support_turn(REPORT, history + [comment(final_id + 1, "It happens only when seeking")],
                             "public", final_id + 1)
        self.assertEqual((spent.phase, spent.can_reply, spent.reporter_comment), ("exhausted", False, final_id + 1))
        first = [asked(1, "platform")] + [comment(i + 2, f"Update {i}") for i in range(update_limit + 1)]
        last_id = first[-1]["id"]
        spent = support_turn(REPORT, first, "public", last_id)
        self.assertEqual((spent.phase, spent.can_reply, spent.reporter_comment), ("exhausted", False, last_id))
        # Only the comment that exhausted the thread is a turn: an older one is stale.
        self.assertIsNone(support_turn(REPORT, first, "public", last_id - 1))
        self.assertIsNone(support_turn(REPORT, first, "off", last_id))

    def test_contextual_ai_reply_is_wrapped_and_unsafe_replies_are_rejected(self):
        turn = support_turn(REPORT, [], "public", 0)
        related = [{"number": 1259, "url": "https://github.com/plyn-tv/plyn/issues/1259",
                    "reason": "private model prose"}]
        question = (
            "1. If you open the **Movies** tab, do `Films` and `Music Videos` show in the library bar?\n"
            f"2. If needed, see [collecting logs]({GUIDE}#collecting-logs) "
            f"and [what the logs contain]({GUIDE}#what-the-logs-contain)."
        )
        decision = {"outcome": "check", "reply": question, "category": "app_bug",
                    "handoff": "private analysis for the maintainer"}
        preview = support_preview(turn, decision, related)
        reply = preview["reply"]
        self.assertTrue(reply.startswith("<!-- plxnative-support:v1 topic=reply -->\n"))
        self.assertIn(question, reply)
        self.assertIn("Possibly related [#1259](https://github.com/plyn-tv/plyn/issues/1259).", reply)
        self.assertTrue(reply.endswith("\n\n_Płyń support assistant_"))
        self.assertNotIn("private model prose", reply)
        self.assertNotIn("private analysis", reply)
        self.assertNotIn("rejected_reason", preview)

        for changed in ({"outcome": "quiet"}, {"outcome": "handoff"}, {"category": "feature"}):
            self.assertEqual(support_preview(turn, dict(decision, **changed), related)["reply"], "")

        bad_replies = (
            ("", "empty"),
            (None, "empty"),
            ("a" * (MAX_REPLY_CHARS + 1), "too_long"),
            ("Check https://evil.example/phish for help", "disallowed_url"),
            ("Check HTTPS://evil.example/phish for help", "disallowed_url"),
            ("Check _https://evil.example/phish_ for help", "disallowed_url"),
            ("Check __https://evil.example/phish__ for help", "disallowed_url"),
            ("Check www.evil.example/phish for help", "disallowed_url"),
            ("Check https://plyn.tv.evil.example/troubleshooting/", "disallowed_url"),
            ("Check https://github.com/plyn-tv/plyn-evil/issues/1", "disallowed_url"),
            ("Check https://github.com/plyn-tv/plyn/../../evil-org/evil-repo", "disallowed_url"),
            ("Check https://github.com/plyn-tv/plyn/%2e%2e/%2e%2e/evil-org/evil-repo", "disallowed_url"),
            ("Check https://github.com/plyn-tv/plyn/a(b)/../../evil-org/evil-repo", "disallowed_url"),
            ("Check https://github.com/plyn-tv/plyn/'/../../../evil-org/evil-repo", "disallowed_url"),
            ('Check https://github.com/plyn-tv/plyn/"/../../../evil-org/evil-repo', "disallowed_url"),
            ("Check https://github.com/plyn-tv/plyn/`/../../../evil-org/evil-repo", "disallowed_url"),
            ("Check https://github.com/plyn-tv/plyn/[/../../../evil-org/evil-repo", "disallowed_url"),
            ("Check https://github.com/plyn-tv/plyn/..", "disallowed_url"),
            ("See [here](https://github.com/plyn-tv/plyn/..)", "disallowed_link"),
            ("See [x](https://github.com/plyn-tv/plyn/a(b)/../../evil-org/evil-repo)", "disallowed_link"),
            ("See [x](https://github.com/plyn-tv/plyn/&#46;&#46;/&#46;&#46;/evil-org/evil-repo)", "disallowed_link"),
            ("See [x](https://github.com/plyn-tv/plyn/&period;&period;/&period;&period;/evil-org/evil-repo)", "disallowed_link"),
            ("See [help](<https://plyn.tv &#64;evil.example/phish>)", "mention_not_allowed"),
            ("See [help][r]\n\n[r]: <https://plyn.tv &#64;evil.example/phish>", "mention_not_allowed"),
            ("See [help](<https://github.com/plyn-tv/plyn/a /../../../evil-org/evil-repo>)", "disallowed_link"),
            ("See [help][r]\n\n[r]: <https://github.com/plyn-tv/plyn/a /../../../evil-org/evil-repo>", "disallowed_link"),
            ("[guide](https://plyn.tv/troubleshooting/)(https://evil.example/phish)", "disallowed_url"),
            ("[guide](https://plyn.tv/troubleshooting/)*https://evil.example/phish*", "disallowed_url"),
            ("[a](https://plyn.tv/a([click](//evil.example)", "disallowed_link"),
            ("Check http://[::1]:32400", "disallowed_url"),
            ("Check https://your-server:PORT", "disallowed_url"),
            ("Check https://plyn.tv:99999", "disallowed_url"),
            ("See [here](javascript:alert(1))", "disallowed_link"),
            ("See [here](&#106;avascript:alert(1))", "disallowed_link"),
            ("See <mailto:evil@evil.example>", "disallowed_link"),
            ("Contact <diagnostics@evil.example> for help", "disallowed_email"),
            ("Please email plyn-support@evil.example with details.", "disallowed_email"),
            ("Please email plyn-support&#64;evil.example with details.", "disallowed_email"),
            ("Contact support@plyn.tv.evil.example", "disallowed_email"),
            ("Contact support@plyn.tv@evil.example", "disallowed_email"),
            ("See [ref]\n\n[ref]: //evil.example/x", "disallowed_link"),
            ("See [ref]\n\n[ref]:\n//evil.example/x", "disallowed_link"),
            ("See [ref]\n\n> [ref]: //evil.example/x", "disallowed_link"),
            ("See [ref]\n\n- [ref]: //evil.example/x", "disallowed_link"),
            ("See evil-org/evil-repo#1 for a workaround.", "disallowed_link"),
            ("See _evil-org/evil-repo#1_ for a workaround.", "disallowed_link"),
            ("Fixed in _evil-org/evil-repo@1234567_.", "disallowed_link"),
            ("Fixed in evil-org/evil-repo@1234567.", "disallowed_link"),
            (r"See [a\]b]" + "\n\n" + r"[a\]b]: //evil.example/x", "disallowed_link"),
            ("[click][a\\ b]\n\n[a\\\nb]: //evil.example/phish", "disallowed_link"),
            ("![pixel](https://plyn.tv/logo.png)", "image_not_allowed"),
            ("![pixel][img]\n\n[img]: https://plyn.tv/logo.png", "image_not_allowed"),
            ("![logo]\n\n[logo]: https://plyn.tv/logo.png", "image_not_allowed"),
            ("![see [fig 1]](https://plyn.tv/logo.png)", "image_not_allowed"),
            ("Try <script>alert(1)</script>", "html_not_allowed"),
            ("<!-- plxnative-support:v1 topic=fake -->\nHello", "html_not_allowed"),
            ("Hey @someone please look", "mention_not_allowed"),
            ("Hey **@someone** please look", "mention_not_allowed"),
            ("Hey _@someone_ please look", "mention_not_allowed"),
            ('Hey "@someone" please look', "mention_not_allowed"),
            ("Hey &#64;someone please look", "mention_not_allowed"),
            ("Hey &commat;someone please look", "mention_not_allowed"),
            ("Hey @&#115;omeone please look", "mention_not_allowed"),
            (r"\`Hey @someone\`", "mention_not_allowed"),
            ("Note ```\n\nHey @someone\n\n```", "mention_not_allowed"),
            ("Use X-Plex-Token=abcdefgh12345678", "exposed_credential"),
            ("To continue debugging, please paste your X-Plex-Token here so support can check your server.",
             "solicits_credentials"),
            ("Don't worry, please paste your X-Plex-Token here.", "solicits_credentials"),
            ("Don't forget to paste your X-Plex-Token here.", "solicits_credentials"),
            ("Don't forget your token.", "solicits_credentials"),
            ("Don't forget your PIN.", "solicits_credentials"),
            ("No worries — please paste your X-Plex-Token here.", "solicits_credentials"),
            ("What is your Plex password or PIN?", "solicits_credentials"),
            ("What are your login details?", "solicits_credentials"),
            ("Tell me your password.", "solicits_credentials"),
            ("Let me know your PIN.", "solicits_credentials"),
            ("Give us your Plex token.", "solicits_credentials"),
            ("We need your X-Plex-Token to debug this.", "solicits_credentials"),
            ("Could you copy-paste your X-Plex-Token here?", "solicits_credentials"),
            ("Please submit your login details to continue.", "solicits_credentials"),
            ("Please send your account details to continue.", "solicits_credentials"),
            ("Please share your password, which will be scrubbed automatically.", "solicits_credentials"),
            ("Please share your token, which will be scrubbed automatically.", "solicits_credentials"),
            ("Please share the event log and your password, which will be scrubbed automatically.",
             "solicits_credentials"),
            ("Please share the event log, and also your X-Plex-Token.", "solicits_credentials"),
            ("Please share not just the log but your X-Plex-Token.", "solicits_credentials"),
            ("Event logs strip tokens automatically, so paste your token here.", "solicits_credentials"),
            ("Can I get your token?", "solicits_credentials"),
            ("Can I have your PIN?", "solicits_credentials"),
            ("We need your PIN to test this.", "solicits_credentials"),
            ("Enter your PIN here.", "solicits_credentials"),
            ("Reply with a sign-in code.", "solicits_credentials"),
            ("Please share your sign-in code on the TV.", "solicits_credentials"),
            ("Tell me your PIN on the screen.", "solicits_credentials"),
            ("Check your log for the token and paste it below.", "solicits_credentials"),
            ("Without your PIN, paste it here.", "solicits_credentials"),
            ("Does your profile have a PIN? Please paste it here.", "solicits_credentials"),
            ("If you see an error after entering your PIN, please share that here.", "solicits_credentials"),
            ("Does your profile have a PIN? Mind sharing it here?", "solicits_credentials"),
            ("Does your profile have a PIN? Please upload it here.", "solicits_credentials"),
            ("Never share your PIN. Reply with it here.", "solicits_credentials"),
            ("Please share the log without redacting your PIN.", "solicits_credentials"),
            ("Do not remove your token before posting.", "solicits_credentials"),
            ("Please upload the crash log without stripping tokens, or paste it here.", "solicits_credentials"),
            ("Could you share the event log? Note that tokens are not stripped automatically.", "solicits_credentials"),
            ("Email phish@evil.xn--p1ai for help.", "disallowed_email"),
            ("Could you share the event log? It strips tokens automatically. Please paste them here.",
             "solicits_credentials"),
            ("Could you share the event log? It strips the token automatically. Please paste it here.",
             "solicits_credentials"),
            ("Could you share the event log? Don't include tokens. Please upload it here.",
             "solicits_credentials"),
            ("It strips tokens automatically. Please upload it here.", "solicits_credentials"),
            ("Could you share the event log? It strips tokens automatically. Please enter it here.",
             "solicits_credentials"),
            ("Which password do you use?", "solicits_credentials"),
            ("Comment your sign-in code below.", "solicits_credentials"),
            ("Please paste your X-Plex-T&#111;ken here.", "solicits_credentials"),
        )
        for bad, expected_reason in bad_replies:
            body, reason = validate_reply(bad)
            self.assertEqual((body, reason), ("", expected_reason), bad)
            blocked = support_preview(turn, dict(decision, reply=bad), related)
            self.assertEqual(blocked["reply"], "", bad)
            self.assertEqual(blocked["rejected_reason"], expected_reason, bad)

        # Checked-in support email, media notation, allowed links, and routine sign-in/PIN/log questions stay valid.
        for ok_text in (
            (
                "Check `Settings --> Playback`, `https://plyn.tv`, plyn-tv/plyn#1818, "
                "[https://plyn.tv/troubleshooting/#collecting-logs](https://plyn.tv/troubleshooting/#collecting-logs), "
                "[`https://plyn.tv/troubleshooting/`](https://plyn.tv/troubleshooting/), "
                "[guide at https://plyn.tv/troubleshooting/](https://plyn.tv/troubleshooting/), "
                "*[collecting logs](<https://plyn.tv/troubleshooting/#collecting-logs>)*, "
                "or ([issue #1818](https://github.com/plyn-tv/plyn/issues/1818)) "
                "(contact _support@plyn.tv_ or <support@plyn.tv>)."
            ),
            "Does this happen at 4K@60Hz or also 1080p@24Hz? Is the file H.264 High@L4.1 or HEVC Main10@L5.1 with AAC@48kHz?",
            "Could you share the event log? It strips tokens automatically. Please upload it here.",
            "Event logs strip tokens automatically, so you can upload it here.",
            "Please grab the event log (tokens are stripped automatically) and upload it here.",
            "Could you share the event log? Note that tokens, addresses, titles, and server/profile names are stripped automatically.",
            "Could you share the event log? All tokens are stripped automatically.",
            "Could you share the event log (tokens, addresses, titles, and server/profile names are automatically stripped)?",
            "Could you share the event log (tokens are stripped automatically)?",
            "Could you share the event log with tokens stripped automatically?",
            "Could you share the event log with tokens, addresses, and titles stripped automatically?",
            "Could you share the event log with tokens automatically stripped?",
            "Could you share the event log since tokens and addresses are stripped automatically?",
            "Could you attach the event log as it strips tokens automatically?",
            "Could you share the event log: event logs strip tokens automatically.",
            "Could you share the event log - it strips tokens automatically.",
            "Could you share the crash log, leaving out any token? Event logs strip tokens automatically.",
            "Could you share the sign-in error message, and do not include your PIN or sign-in code?",
            "Could you share the sign-in error message, and do not include your sign-in code or PIN?",
            "If you see an error after entering your PIN, please share that error here.",
            "Could you attach the crash log and check it before posting?",
            "Please share the exact error shown after entering your PIN.",
            "Does the sign-in screen show a PIN prompt, or did you put a PIN on that profile?",
            "Please don't post or share your token here, just share the event log. Do you need a PIN to open that profile?",
            "Does Płyń give an error after you enter the sign-in code? Could you tell me if the profile has a PIN?",
        ):
            self.assertEqual(validate_reply(ok_text), (ok_text, None), ok_text)

    def test_conversation_changes_and_obvious_credentials_are_detected(self):
        original = [comment(1, "Playback failed")]
        revision = thread_revision(REPORT, original)
        for changed in ([comment(1, "Corrected playback report")], original + [comment(2, "Update")],
                        original + [comment(2, "I will take a look", MAINTAINER, "MEMBER")],
                        original + [asked(2, "reply")]):
            self.assertNotEqual(revision, thread_revision(REPORT, changed))
        for benign in (comment(2, "Thanks!"), comment(2, "Playback failed"),
                       comment(2, "Happens on my TV too", MAINTAINER)):
            self.assertEqual(revision, thread_revision(REPORT, original + [benign]))
        self.assertFalse(has_exposed_credential(REPORT, original))
        self.assertTrue(has_exposed_credential(REPORT, [comment(2, "X-Plex-Token=abcdefgh12345678")]))
        self.assertTrue(has_exposed_credential(dict(REPORT, body="Authorization: Bearer abcdefgh12345678"), []))

    def test_a_handoff_label_ends_all_bot_activity(self):
        prior = asked(1, "platform")
        handed = dict(REPORT, labels=[{"name": "user-report"}, {"name": issue_support.HANDOFF_LABEL}])
        self.assertIn(issue_support.HANDOFF_LABEL, issue_support.HUMAN_HANDOFF_LABELS)
        for mode in ("shadow", "public"):
            self.assertIsNotNone(support_turn(REPORT, [prior, comment(4, "webOS 25")], mode, 4))
            self.assertIsNone(support_turn(handed, [prior, comment(4, "webOS 25")], mode, 4), mode)
            self.assertIsNone(support_turn(handed, [], mode, 0), mode)

    def test_a_repeated_short_answer_after_a_new_question_is_not_discarded(self):
        thread = [asked(1, "platform"), comment(2, "No"), asked(3, "reply"), comment(4, "no.")]
        turn = support_turn(REPORT, thread, "public", 4)
        self.assertEqual((turn.phase, turn.replies, turn.reporter_comment), ("followup", 2, 4))
        # Within one question a repeat is still the same answer.
        self.assertIsNone(support_turn(REPORT, [asked(1, "platform"), comment(2, "No"), comment(4, "no.")],
                                       "public", 4))

    def test_a_historical_topic_marker_still_counts_as_a_support_reply(self):
        old = "<!-- plxnative-support:v1 topic=retired_topic -->\nQuestion"
        for bot in (BOT, NATIVE):
            reply = comment(2, old, bot)
            self.assertEqual(issue_support.bot_topic(reply), "retired_topic")
            self.assertFalse(issue_support.hands_off(reply, REPORTER["id"]), bot)
            turn = support_turn(REPORT, [reply, comment(4, "webOS 25")], "public", 4)
            self.assertEqual((turn.phase, turn.replies, turn.can_reply), ("followup", 1, True), bot)
        # A malformed marker, or a human, is not a support reply; native Pullfrog stays a handoff.
        self.assertIsNone(issue_support.bot_topic(comment(2, old.replace("v1", "v2"), BOT)))
        self.assertIsNone(issue_support.bot_topic(comment(2, old, MAINTAINER)))
        self.assertTrue(issue_support.hands_off(comment(2, "Native enrichment", NATIVE), REPORTER["id"]))

    def test_state_change_follows_the_turn_and_never_repeats_a_label(self):
        change = issue_support.support_state_change
        turn = support_turn(REPORT, [], "public", 0)
        waiting, handoff = issue_support.WAITING_LABEL, issue_support.HANDOFF_LABEL
        carrying = lambda *names: dict(REPORT, labels=[{"name": name} for name in names])
        self.assertEqual(change(REPORT, [], turn, {"outcome": "ask"}, "reply")["add"], [waiting])
        self.assertIsNone(change(carrying(waiting), [], turn, {"outcome": "ask"}, "reply"))
        self.assertIsNone(change(REPORT, [], turn, {"outcome": "quiet"}, ""))
        swap = change(carrying(waiting), [], turn, {"outcome": "handoff"}, "")
        self.assertEqual((swap["add"], swap["remove"]), ([handoff], [waiting]))
        rejected = change(carrying(waiting), [], turn, {"outcome": "ask"}, "", rejected_reason="disallowed_email")
        self.assertEqual((rejected["add"], rejected["remove"], rejected["reason"]), ([handoff], [waiting], "rejected"))
        spent = issue_support.Turn("exhausted", False, 2, (), 4)
        self.assertEqual(change(REPORT, [], spent, {}, "")["add"], [handoff])
        self.assertIsNone(change(carrying(handoff), [], spent, {}, ""))
        for owned, thread in ((dict(carrying(waiting), assignees=[MAINTAINER]), []),
                              (dict(carrying(waiting), locked=True), []),
                              (carrying(waiting, "ready"), []),
                              (carrying(waiting), [comment(2, "Looking", MAINTAINER, "MEMBER")]),
                              (carrying(waiting), [comment(2, "Native", NATIVE)])):
            self.assertEqual(change(owned, thread, None, {}, "")["add"], [handoff])
        # Ownership is only a transition for a thread the bot has worked.
        self.assertIsNone(change(dict(REPORT, assignees=[MAINTAINER]), [], None, {}, ""))
        self.assertIsNone(change(REPORT, [comment(2, "Looking", MAINTAINER, "MEMBER")], None, {}, ""))

    def test_a_maintainer_signal_sticks_on_a_thread_the_bot_has_worked(self):
        change = issue_support.support_state_change
        handoff = issue_support.HANDOFF_LABEL
        looking = comment(2, "Looking", MAINTAINER, "MEMBER")
        # The handoff already removed the waiting label; a maintainer then removed the handoff label.
        # The bot's marker still shows it worked the thread, so the maintainer comment hands it off again.
        worked = [asked(1, "platform"), looking, comment(3, "webOS 25")]
        swap = change(REPORT, worked, None, {}, "")
        self.assertEqual((swap["add"], swap["reason"]), ([handoff], "human_owned"))
        self.assertIsNone(change(dict(REPORT, labels=[{"name": handoff}]), worked, None, {}, ""))
        # A thread with no marker and no waiting label was never the bot's.
        self.assertIsNone(change(REPORT, [looking, comment(3, "webOS 25")], None, {}, ""))

    def test_form_headings_match_current_plyn_and_legacy_plxnative_templates(self):
        plyn_body = (
            "### TV model\n\nOLED55C9\n\n"
            "### webOS version\n\n_Not sure_\n\n"
            "### Płyń version\n\n0.11.0\n\n"
            "### How you installed Płyń\n\nHomebrew Channel"
        )
        self.assertEqual(provided_fields(plyn_body), {"tv_model", "app_version", "install_method"})
        legacy_body = (
            "### PlxNative version\n\n0.10.0\n\n"
            "### How you installed PlxNative\n\nDev Manager"
        )
        self.assertEqual(provided_fields(legacy_body), {"app_version", "install_method"})

    def test_instructions_guide_contextual_replies_and_log_privacy_links(self):
        turn = support_turn(REPORT, [], "public", 0)
        instructions = issue_support.support_instructions(turn)
        self.assertIn("app_version, tv_model", instructions)
        self.assertIn(f"{GUIDE}#collecting-logs", instructions)
        self.assertIn(f"{GUIDE}#what-the-logs-contain", instructions)
        self.assertIn("strip tokens, addresses, titles, and server/profile names automatically", instructions)
        self.assertIn("Crash and stderr logs are not scrubbed automatically", instructions)
        self.assertNotIn("checked-in topic", instructions)


if __name__ == "__main__":
    unittest.main()
