# Upstream issue triage for the Rust port

Source: `milind-soni/OpenMausBot`, read only. Open issues on 2026-12-16: 1229. This file covers only the issues checked so far; the rest are not triaged.

| Issue | Behaviour the Rust port copies | Rust status | Action |
| --- | --- | --- | --- |
| #9950 redaction overlap | `redact` in `template_privacy/credentials.rs` | Bearer leak fixed on `rust/bearer-redaction` (`a19bdf68`); Node pinned keeps the leak (deliberate deviation) | merge the branch |
| #9865 skill approval stuck after auto-approval | Ask-mode cards | auto-approval not ported yet; the `ask-grants` session has the issue | check when that branch lands |
| #9949 CJK paragraphs stall until newline | live streaming | not confirmed; Rust streams line-delimited frames, the paragraph gate is not located | needs a probe |
| #9726 bot reads another project's `.env` | bot file access | no Landlock or path boundary found in Rust `src`; Rust runs Claude with the same working folder model as Node | open security gap, not fixed |
| #9210 `GET /api/bots` returns archived threads | bot projection | `projection.rs` has an `is_open` filter; the route was not checked | needs a probe |
| #9829 "Streaming idle timeout elapsed" wording | watchdog message | no such string in Rust `src`; the wording was not compared | needs a probe |
| #9337 upstream cause dropped from log | error logging | no match in Rust `src`; not compared | needs a probe |
| #9113 team dispatch ignores changed model | dispatch model resolution | not checked | needs a probe |
| #9958 OpenAI-compatible tool-call IDs over 256 characters | server validation of tool-call IDs in the OpenAI-compatible route | not ported; the openai-compat endpoints are an audit gap in `upstream-features.json` | carry into the openai-compat inventory row when it is ported |
| #9957 Codex calls `select_computer(local)` and stops | provider tool routing, Codex browser surface | not in Rust scope yet | provider-specific, no owning session |

Not in scope for the backend port: iOS, Android and desktop UI issues, feature requests, and provider login issues (Grok, Antigravity).
| #9978 Routines report "Nothing new" and never run after v0.1.209 | backend-behaviour: scheduled routine runs do not invoke the agent | routines runner (`server/routine-schedules.ts`); inventory row `routines` | not ported; no owning session, reported to user |
