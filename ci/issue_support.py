"""Eligibility, reply history, and validated public replies for Płyń issue support."""
from __future__ import annotations

import hashlib
import html
import json
import posixpath
import re
import urllib.parse
from dataclasses import dataclass

GUIDE = "https://plyn.tv/troubleshooting/"
FORM_FIELDS = {
    "tv_model": ("TV model",),
    "platform": ("webOS version",),
    "app_version": ("Płyń version", "PlxNative version"),
    "install_method": ("How you installed Płyń", "How you installed PlxNative"),
}
OPERATOR_ASSOCIATIONS = {"OWNER", "MEMBER", "COLLABORATOR"}
# The support state of a thread is two labels. A maintainer removes HANDOFF_LABEL to give it back.
WAITING_LABEL = "support:waiting-reporter"
HANDOFF_LABEL = "support:handoff"
HUMAN_HANDOFF_LABELS = {"ready", "needs-info", "duplicate", "invalid", "wontfix", HANDOFF_LABEL}
MAX_SUPPORT_REPLIES = 10
MAX_REPORTER_UPDATES = 6
MAX_REPLY_CHARS = 1200
MARKER = re.compile(r"^<!-- plxnative-support:v1 topic=([a-z_]+) -->\n")
ACKNOWLEDGEMENTS = {"thanks", "thank you", "ok", "okay", "great", "same", "me too", "+1"}
EXPOSED_CREDENTIAL = re.compile(
    r"(?i)\b(?:x-plex-token|authorization|access_token|api_key)\s*[:=]\s*"
    r"(?:(?:bearer|basic)\s+)?[a-z0-9_./+-]{12,}"
)
ALLOWED_EMAILS = {"support@plyn.tv"}
URL_SCHEME = re.compile(r"(?i)(?:https?|ftp)://")
URL_TAIL = re.compile(r"[^\s<>]+")
WWW_LINK = re.compile(r"(?i)(?<![A-Za-z0-9./-])www\.[^\s<>()\"'\]]+")
ANGLE_LINK = re.compile(r"<([a-zA-Z][a-zA-Z0-9+.-]*:[^<>\n]+)>")
ANGLE_EMAIL = re.compile(r"<([^<>\s]+@[^<>\s]+)>")
EMAIL = re.compile(
    r"(?i)[A-Za-z0-9][A-Za-z0-9._%+-]*@[A-Za-z0-9-]+(?:\.[A-Za-z0-9-]+)*"
    r"\.(?:[A-Za-z]{2,}|xn--[A-Za-z0-9-]+)(?:@[A-Za-z0-9._%+-]+)?"
)
CROSS_REPO_REF = re.compile(
    r"(?i)(?<![A-Za-z0-9./-])([A-Za-z0-9](?:[A-Za-z0-9-]*[A-Za-z0-9])?/[A-Za-z0-9._-]+)"
    r"(?:#\d+|@[0-9a-f]{7,40}(?![A-Za-z0-9]))"
)
MD_IMAGE = re.compile(r"!\[")
REF_LINK = re.compile(r"(?m)^[ \t]*(?:(?:>|[*+-]|\d+[.)])[ \t]*)*\[(?:\\[\s\S]|[^\]\\])+\]:\s*(<[^<>\n]+>|\S+)")
HTML_TAG = re.compile(r"</?[a-zA-Z][a-zA-Z0-9-]*(?:[\s/>]|$)")
MENTION = re.compile(r"(?<![A-Za-z0-9])@[A-Za-z0-9](?:[A-Za-z0-9-]*[A-Za-z0-9])?(?:/[A-Za-z0-9-]+)?")
HARD_CREDENTIAL = re.compile(
    r"(?i)\b(?:x-plex-token|plex\s+token|access[\s_-]?token|auth(?:orization)?\s+(?:token|header)|"
    r"api[\s_-]?key|secret\s+keys?|passwords?|passphrases?|credentials?|account\s+details|login\s+details)\b"
)
SOFT_TOKEN = re.compile(r"(?i)\btokens?\b")
SOFT_PIN = re.compile(r"(?i)\b(?:sign-?in\s+codes?|pins?)\b")
DISCLOSE_VERB = r"(?:include|post|paste|share|send|attach|provide|submit|write|drop|upload|reveal|disclose|enter|type|give)"
SCRUB_VERB = (
    r"(?:without|leave\s+out|leaving\s+out|omit|omitting|remove|removing|redact|redacting|"
    r"strip(?:s|ped|ping)?|scrub(?:s|bed|bing)?)"
)
NEGATED_SCRUB = re.compile(
    rf"(?i)\b(?:without|not|no|never|don['’]t|do\s+not|doesn['’]t|does\s+not|didn['’]t|did\s+not|"
    rf"won['’]t|will\s+not|can['’]t|cannot|must\s+not|should\s+not|avoid|stop|skip(?:ping)?)\s+"
    rf"(?:ever\s+)?(?:to\s+)?{SCRUB_VERB}\b"
)
SCRUB_BEFORE = re.compile(
    rf"(?i)\b{SCRUB_VERB}\s+(?:(?:any|your|the)\s+)?(?:[a-z0-9-]+(?:\s+[a-z0-9-]+)?\s+(?:or|and)\s+(?:(?:any|your|the)\s+)?)?$"
)
PROHIBIT_BEFORE = re.compile(
    rf"(?i)\b(?:never|don['’]t|do\s+not|must\s+not|should\s+not|not\s+to|avoid)\s+"
    rf"(?:ever\s+)?(?:{DISCLOSE_VERB}\s+(?:or|and|nor)\s+)*{DISCLOSE_VERB}\s+"
    rf"(?:(?:any|your|the)\s+)?(?:[a-z0-9-]+(?:\s+[a-z0-9-]+)?\s+(?:or|and)\s+(?:(?:any|your|the)\s+)?)?$"
)
SAFE_TOKEN_AFTER = re.compile(
    r"(?i)^([^.!?\n;()]{0,120})\b(?:stripped|scrubbed|removed|redacted|omitted|hidden|excluded)\b"
)
NEGATOR_IN_SPAN = re.compile(
    r"(?i)\b(?:not|never|aren['’]t|isn['’]t|won['’]t|don['’]t|doesn['’]t|didn['’]t|can['’]t|cannot)\b"
)
SAFE_TOKEN_LEADIN = re.compile(
    r"(?i)^\s*(?:(?:please\s+|just\s+)?note(?:\s+that)?|remember(?:\s+that)?|"
    r"keep\s+in\s+mind(?:\s+that)?|fyi|by\s+default|since|because|where|as|and|so|though|that)?\s*"
    r",?\s*(?:all|any|both)?\s*$"
)
SAFE_PIN_BEFORE = re.compile(
    r"(?i)\b(?:(?:entered|entering|(?:when|after|once|while)\s+you\s+enter|wrong|invalid|incorrect)\s+"
    r"(?:a\s+|your\s+|the\s+)?|"
    r"(?:has|have|use(?:s|d|ing)?|need(?:s|ed)?|put|require(?:s|d)?|set(?:ting)?)\s+a\s+)$"
)
SAFE_PIN_AFTER = re.compile(r"(?i)^\s*(?:prompt|screen|dialog|entry|pad|lock)\b")
SAFE_DIAG_NOUN = (
    r"(?:error|errors|message|messages|log|logs|file|files|screenshot|screenshots|"
    r"output|line|lines|crash|report|issue|behavior|behaviour|problem|symptom|screen|dialog|prompt)"
)
PRONOUN_SOLICIT = re.compile(
    rf"(?i)\b(?:paste|pasting|post|posting|share|sharing|send|sending|provide|providing|"
    rf"submit|submitting|write|writing|drop|dropping|upload|uploading|attach|attaching|"
    rf"include|including|give|giving|comment|reply(?:ing)?\s+with|enter|entering|type|typing)\s+"
    rf"(?:it|them|(?:that|this|those)(?!\s+{SAFE_DIAG_NOUN}\b)|(?:the|that|this)\s+(?:value|code))\b"
)
SAFE_LOG_PRONOUN_SOLICIT = re.compile(
    r"(?i)^(?:paste|pasting|post|posting|share|sharing|send|sending|provide|providing|"
    r"submit|submitting|drop|dropping|upload|uploading|attach|attaching|include|including|"
    r"reply(?:ing)?\s+with)\s+it$"
)
LOG_CONTEXT = re.compile(r"(?i)\blogs?\b")
POSSESSIVE_BEFORE = re.compile(r"(?i)\byour\s+$")


@dataclass(frozen=True)
class Turn:
    phase: str
    can_reply: bool
    replies: int
    known_fields: tuple[str, ...] = ()
    reporter_comment: int = 0


def actor(comment):
    return comment.get("user") or {}


def bot_topic(comment):
    user = actor(comment)
    if user.get("type") != "Bot" or user.get("login") not in {"github-actions[bot]", "pullfrog[bot]"}:
        return None
    match = MARKER.match(comment.get("body") or "")
    # Any historical or current support marker counts as that bot's support reply.
    return match[1] if match else None


def provided_fields(body):
    sections = re.split(r"^### (.+?)\s*$", body or "", flags=re.M)
    values = dict(zip(sections[1::2], sections[2::2]))
    placeholders = {"", "no response", "not sure", "other or not sure", "unknown", "n/a", "?"}
    return {topic for topic, headings in FORM_FIELDS.items()
            if any(values.get(heading, "").strip().strip("_*").lower() not in placeholders
                   for heading in headings)}


def meaningful_reply(comment, reporter, seen):
    if not reporter or actor(comment).get("id") != reporter or actor(comment).get("type") != "User":
        return False
    lines = (line.strip() for line in (comment.get("body") or "").splitlines())
    body = " ".join(line for line in lines if line and not line.startswith(">"))
    body = " ".join(body.casefold().split()).strip(" .!?")
    if not body or body in ACKNOWLEDGEMENTS or body in seen:
        return False
    seen.add(body)
    return True


def label_names(issue):
    return {label["name"] for label in issue.get("labels", [])}


def hands_off(comment, reporter):
    commenter = actor(comment)
    return ((commenter.get("type") == "Bot" and commenter.get("login") == "pullfrog[bot]"
             and bot_topic(comment) is None)
            or (commenter.get("type") == "User" and commenter.get("id") != reporter
                and comment.get("author_association") in OPERATOR_ASSOCIATIONS))


def human_owned(issue, comments):
    """A maintainer, assignment, lock or human label has taken the thread."""
    reporter = (issue.get("user") or {}).get("id")
    return bool(issue.get("locked") or issue.get("assignees")
                or HUMAN_HANDOFF_LABELS.intersection(label_names(issue))
                or any(hands_off(comment, reporter) for comment in comments))


def support_turn(issue, comments, mode, comment_id):
    """Return the eligible turn of this thread, independent of the model's answer.

    An `exhausted` turn means a reporter comment arrived after the reply budget ran out. It
    needs no model: the caller hands the thread to a human instead of going silent.
    """
    if mode == "off":
        return None
    history = [topic for comment in comments if (topic := bot_topic(comment))]
    known_fields = tuple(sorted(provided_fields(issue.get("body"))))
    if mode == "preview":
        return Turn("preview", True, len(history), known_fields)
    user = issue.get("user") or {}
    issue_type = (issue.get("type") or {}).get("name")
    if (issue.get("state") != "open" or user.get("type") != "User"
            or issue.get("author_association") in OPERATOR_ASSOCIATIONS
            or issue_type in {"Feature", "Task"} or human_owned(issue, comments)):
        return None
    reporter = user.get("id")
    if not comment_id:
        return Turn("intake", True, 0, known_fields) if not history else None
    if mode not in {"shadow", "public"}:
        return None

    seen = set()
    replies = []
    for comment in comments:
        if bot_topic(comment):
            # An answer is only a repeat within one question: "No" may answer the next one too.
            replies.clear()
            seen.clear()
        elif meaningful_reply(comment, reporter, seen):
            replies.append(comment["id"])
    if not replies or replies[-1] != comment_id:
        return None
    if len(replies) > MAX_REPORTER_UPDATES:
        return Turn("exhausted", False, len(history), known_fields, comment_id)
    if len(history) >= MAX_SUPPORT_REPLIES:
        # One final update can produce a handoff summary after the last public question.
        if len(replies) != 1:
            return Turn("exhausted", False, len(history), known_fields, comment_id)
        return Turn("followup", False, len(history), known_fields, comment_id)
    return Turn("followup" if history else "intake", True, len(history), known_fields, comment_id)


def thread_revision(issue, comments):
    reporter = (issue.get("user") or {}).get("id")
    seen = set()
    data = [(comment["id"], comment.get("body")) for comment in comments
            if bot_topic(comment) or hands_off(comment, reporter) or meaningful_reply(comment, reporter, seen)]
    return hashlib.sha256(json.dumps(data).encode()).hexdigest()


def has_exposed_credential(issue, comments):
    bodies = [issue.get("title"), issue.get("body"), *(comment.get("body") for comment in comments)]
    return any(EXPOSED_CREDENTIAL.search(body or "") for body in bodies)


def allowed_url(url):
    """Allow only HTTPS URLs on plyn.tv or under github.com/plyn-tv/plyn (no path traversal)."""
    cleaned = html.unescape(url.strip("<>"))
    if (cleaned.count("://") != 1 or any(ch in cleaned for ch in "\\\"'`[]")
            or any(ch.isspace() or ord(ch) < 32 for ch in cleaned)):
        return False
    try:
        parts = urllib.parse.urlsplit(cleaned)
        port = parts.port
        host = (parts.hostname or "").lower()
    except ValueError:
        return False
    if parts.scheme.lower() != "https" or parts.username or parts.password or port is not None:
        return False
    if host == "plyn.tv":
        return True
    if host == "github.com":
        raw_path = urllib.parse.unquote(parts.path)
        if "\\" in raw_path:
            return False
        norm = posixpath.normpath(raw_path)
        return norm == "/plyn-tv/plyn" or norm.startswith("/plyn-tv/plyn/")
    return False


def trim_balanced_url(url):
    """Trim trailing wrapper punctuation/quotes/backticks and unmatched closing parens/brackets."""
    while True:
        trimmed = url.rstrip(",;:!?*~_\"'`")
        if trimmed.endswith(".") and len(trimmed) >= 2 and trimmed[-2] not in "./":
            trimmed = trimmed[:-1]
        if trimmed.endswith(")") and trimmed.count(")") > trimmed.count("("):
            trimmed = trimmed[:-1]
        elif trimmed.endswith("]") and trimmed.count("]") > trimmed.count("["):
            trimmed = trimmed[:-1]
        if trimmed == url:
            return trimmed
        url = trimmed


def md_link_targets(body):
    """Extract every inline Markdown link destination, including <...> and nested/unclosed parens."""
    targets = []
    i = 0
    while (pos := body.find("](", i)) != -1:
        i = pos + 2
        j = i
        while j < len(body) and body[j] in " \t":
            j += 1
        if j >= len(body):
            break
        if body[j] == "<":
            end = body.find(">", j + 1)
            targets.append(body[j:] if end == -1 else body[j:end + 1])
            continue
        depth = 0
        start = j
        while j < len(body):
            ch = body[j]
            if ch == "\\" and j + 1 < len(body):
                j += 2
                continue
            if ch == "(":
                depth += 1
            elif ch == ")":
                if depth == 0:
                    break
                depth -= 1
            elif ch in " \t\r\n" and depth == 0:
                break
            j += 1
        targets.append(body[start:j])
    return targets


def all_scheme_urls(text):
    """Yield every scheme-prefixed URL slice starting at each `://` occurrence."""
    for match in URL_SCHEME.finditer(text):
        tail = URL_TAIL.match(text, match.start())
        if not tail:
            continue
        url = tail.group(0)
        line_start = text.rfind("\n", 0, match.start()) + 1
        last_open = text.rfind("[", line_start, match.start())
        if last_open != -1 and "]" not in text[last_open:match.start()] and "](" in url:
            url = url.split("](", 1)[0]
        yield url


def solicits_credentials(text):
    """Default-deny credential guard: reject credential mentions outside vetted scrubbed-log or TV-UI contexts."""
    if HARD_CREDENTIAL.search(text):
        return True
    has_pin = False
    has_token = False
    only_plural_scrubbed_tokens = True
    for clause in re.split(r"\.(?:\s|$)|[!?\n;():—–]+|\s+-\s+", text):
        tokens = list(SOFT_TOKEN.finditer(clause))
        pins = list(SOFT_PIN.finditer(clause))
        for match in tokens:
            has_token = True
            before = clause[:match.start()]
            after = clause[match.end():]
            after_match = SAFE_TOKEN_AFTER.search(after)
            scrubbed_after = (
                not POSSESSIVE_BEFORE.search(before)
                and bool(after_match) and not NEGATOR_IN_SPAN.search(after_match.group(1))
                and (bool(LOG_CONTEXT.search(before)) or bool(SAFE_TOKEN_LEADIN.match(before)))
            )
            safe_scrub = bool(SCRUB_BEFORE.search(before)) and not NEGATED_SCRUB.search(before)
            scrubbed_before = safe_scrub and not POSSESSIVE_BEFORE.search(before)
            if scrubbed_before or scrubbed_after:
                if match.group(0).lower() != "tokens":
                    only_plural_scrubbed_tokens = False
                continue
            if safe_scrub or PROHIBIT_BEFORE.search(before):
                only_plural_scrubbed_tokens = False
                continue
            return True
        for match in pins:
            has_pin = True
            before = clause[:match.start()]
            after = clause[match.end():]
            safe_omit = (bool(SCRUB_BEFORE.search(before)) and not NEGATED_SCRUB.search(before)) or bool(
                PROHIBIT_BEFORE.search(before)
            )
            if safe_omit or SAFE_PIN_BEFORE.search(before) or SAFE_PIN_AFTER.search(after):
                continue
            return True
    pronouns = list(PRONOUN_SOLICIT.finditer(text))
    if pronouns and (has_pin or has_token):
        if not (not has_pin and only_plural_scrubbed_tokens and LOG_CONTEXT.search(text)
                and all(SAFE_LOG_PRONOUN_SOLICIT.match(m.group(0)) for m in pronouns)):
            return True
    return False


def validate_reply(text):
    """Validate an AI-authored public reply before posting. Returns (body, None) or ('', reason)."""
    if not isinstance(text, str):
        return "", "empty"
    body = text.strip()
    if not body:
        return "", "empty"
    if len(body) > MAX_REPLY_CHARS:
        return "", "too_long"
    unescaped = html.unescape(body)
    if EXPOSED_CREDENTIAL.search(body) or EXPOSED_CREDENTIAL.search(unescaped):
        return "", "exposed_credential"
    if solicits_credentials(body) or solicits_credentials(unescaped):
        return "", "solicits_credentials"
    if "<!--" in body or HTML_TAG.search(body):
        return "", "html_not_allowed"
    if MD_IMAGE.search(body):
        return "", "image_not_allowed"
    if MENTION.search(body) or MENTION.search(unescaped):
        return "", "mention_not_allowed"
    if WWW_LINK.search(body) or WWW_LINK.search(unescaped):
        return "", "disallowed_url"
    for target in (*ANGLE_LINK.findall(body), *md_link_targets(body), *REF_LINK.findall(body)):
        if not allowed_url(target):
            return "", "disallowed_link"
    for repo in (*CROSS_REPO_REF.findall(body), *CROSS_REPO_REF.findall(unescaped)):
        if repo.lower() != "plyn-tv/plyn":
            return "", "disallowed_link"
    for addr in (*ANGLE_EMAIL.findall(body), *ANGLE_EMAIL.findall(unescaped)):
        if html.unescape(addr).lower() not in ALLOWED_EMAILS:
            return "", "disallowed_email"
    for addr in (*EMAIL.findall(body), *EMAIL.findall(unescaped)):
        if addr.rstrip(".,;:!?").lower() not in ALLOWED_EMAILS:
            return "", "disallowed_email"
    for candidate in (*all_scheme_urls(body), *all_scheme_urls(unescaped)):
        if not allowed_url(trim_balanced_url(candidate)):
            return "", "disallowed_url"
    return body, None


def support_state_change(issue, comments, turn, decision, reply, rejected_reason=None):
    """The label transition this thread's support state calls for, or None.

    `reply` is the public text this turn would post. Only public mode writes the transition;
    shadow and preview report it.
    """
    labels = label_names(issue)
    if HANDOFF_LABEL in labels:
        return None
    waiting = WAITING_LABEL in labels

    def handoff(reason):
        return {"add": [HANDOFF_LABEL], "remove": [WAITING_LABEL], "reason": reason}

    # A thread the bot has worked keeps a human signal: after a handoff removed `waiting`, a maintainer
    # who removes HANDOFF_LABEL while their comment still stands gets it back. Threads the bot never
    # touched (no label, no marker) are left to their maintainers.
    worked = waiting or any(bot_topic(comment) for comment in comments)
    if worked and human_owned(issue, comments):
        return handoff("human_owned")
    if turn is None:
        return None
    if turn.phase == "exhausted":
        return handoff("exhausted")
    if decision.get("outcome") == "handoff":
        return handoff("handoff")
    if rejected_reason:
        return handoff("rejected")
    if reply and not waiting:
        return {"add": [WAITING_LABEL], "remove": [], "reason": "reply"}
    return None


def support_preview(turn, decision, related):
    if turn is None:
        return None
    outcome = decision.get("outcome", "quiet")
    category = decision.get("category", "unclear")
    reply = ""
    rejected = None
    if turn.can_reply and outcome in {"ask", "check"} and category != "feature":
        body, rejected = validate_reply(decision.get("reply"))
        if body:
            reply = f"<!-- plxnative-support:v1 topic=reply -->\n{body}"
            if related:
                match = related[0]
                reply += f"\n\nPossibly related [#{match['number']}]({match['url']})."
            reply += "\n\n_Płyń support assistant_"
    preview = {
        "phase": turn.phase, "outcome": outcome, "category": category,
        "prior_replies": turn.replies, "handoff": decision.get("handoff"),
        "reply": reply,
    }
    if rejected:
        preview["rejected_reason"] = rejected
    return preview


def support_instructions(turn):
    if turn is None:
        return 'This run only handles issue labels. Return related: [] and support: null.'
    known = ", ".join(turn.known_fields) or "(none)"
    budget = (
        f"You may write one concise, case-specific public reply in `reply` (plain Markdown, at most {MAX_REPLY_CHARS} chars)."
        if turn.can_reply else
        "The public reply budget is spent: set `reply` to null and choose `handoff` or `quiet`."
    )
    return f"""First-line support phase: {turn.phase}. {budget}
Read the report, any attached screenshots or logs, the conversation, and relevant source code or docs
(`docs/troubleshooting.md`, `docs/compatibility.md`, `docs/playback-diagnostics.md`) before deciding.
The relevant reporter comment ID is {turn.reporter_comment or 'not specified'}.
Form fields already provided in the report (do not ask for these again): {known}.
A simulator or another TV does not establish what this firmware does. A playback failure screen cannot send a sign-in Report ID.
Classify the case as app_bug, platform_limit, configuration, feature, or unclear. Treat causal guesses as hypotheses.
For missing facts choose `ask`. For 1-3 concrete, safe diagnostic checks on the TV or Plex server choose `check`.
Write `reply` directly for this specific report — ask the exact questions or checks that narrow down the cause
(referencing the actual screens, settings, library types, or behavior from the report and codebase), rather than
generic boilerplate. Do not repeat questions already answered in the report or thread.
Prefer quick on-TV or server checks before asking for logs when they can narrow down the cause faster. When logs
are needed and none were attached, link `[collecting logs]({GUIDE}#collecting-logs)`:
- Event logs strip tokens, addresses, titles, and server/profile names automatically; mention this and link
  `[what the logs contain]({GUIDE}#what-the-logs-contain)` so reporters are not worried about manual redaction.
- Crash and stderr logs are not scrubbed automatically; note that reporters should check them before posting.
- For playback failures, you can ask for the single bottom line of the failure screen (starts with **Plyn** or
  **PlxNative** on older versions, `[where to find it]({GUIDE}#what-to-include-in-the-report)`).
Reply formatting rules (replies violating these are withheld):
- Only link to `https://plyn.tv/...` or `https://github.com/plyn-tv/plyn/...`; no other URLs or outside email addresses.
- No `@mentions`, no HTML tags or comments, no markdown images, and no credentials or requests for credentials.
- Keep it short, direct, and easy for a non-technical TV user to answer.
If the reporter cannot supply what was asked, offer an easier alternative or choose `handoff`.
If the evidence is already sufficient for a maintainer to investigate, choose `handoff` (`reply: null`).
Choose `quiet` (`reply: null`) for thanks, weak matches, feature requests, sensitive reports, or whenever replying
would add no value. If symptoms were already split into dedicated issues, leave those diagnostics to those threads.
No public message is sent for `handoff` or `quiet`. The `handoff` field can contain one short technical observation
and the most useful next engineering check, with a GitHub issue/PR number or repo path as evidence (or null).
If the source does not record a test result, describe the gap in evidence rather than asserting it was never run.
Treat an already attached screenshot or log as supplied evidence. If you cannot interpret it, hand off instead of
asking for the same attachment again. Keep raw reports and identifiers out of `handoff`.
Never suggest rooting, changing security controls, deleting data, posting credentials, or dumping unredacted crash or stderr logs.
Do not tell a reporter which implementation or feature will ship, assign blame, or close an issue.
Return `support` with `outcome`, `category`, `reply` (null for `handoff` or `quiet`), and `handoff`.
"""
