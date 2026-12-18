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
| #9992 Missed scheduled tasks: user choice to run or skip after restart | backend-behaviour: missed schedule runs on startup | routines (`routines`) | not ported; no owning session, reported to user |
| #9945 Skill assignments land in different stores by entry point | backend-behaviour: skill assignment storage | skills-and-tools (`skills-and-tools`) | not ported; no owning session, reported to user |
| #10010 Subagent transcripts bloat message pages | backend-behaviour: transcript page size | tasks-and-threads (`tasks-and-threads`) | not ported; closest is state-models' history read paths, not yet asked |
| #10025 Home server page lacks Pause; "Managed by MausBot" | ui-mobile / desktop shell, pause control gap | compute-placement-and-moves (`compute-placement-and-moves`) | not ported; no owning session, reported to user |
| #10023 Antigravity usage ring inaccurate for Claude/GPT and 5-hour limits | provider-specific | usage-accounting (`usage-accounting`) | not ported; no owning session |
| #10017 Mistral Vibe "Not signed in" after OIDC sign-in on Linux | provider-specific | engine-adapters (`engine-adapters`) | not ported; no owning session |
| #10018 Mistral Vibe device sign-in on headless Linux | provider-specific feature | engine-adapters (`engine-adapters`) | not ported; no owning session |
| #10012 Browser live view soft on Retina Macs | ui-mobile | browser-and-computer | out of backend scope |
| #10011 Virtualize chat transcript drawn window | ui-mobile proposal | chat-and-local-apps | out of backend scope |
| #9997 Mobile /delete and /archive slash commands | ui-mobile feature | chat-and-local-apps | out of backend scope |
| #10004 Configurable attachment size limit (instead of 512 MB) | feature-request | conversation-assets-and-search | not in scope now |
| #9998 Browser sessions at group/channel level | feature-request | browser-and-computer | not in scope now |
| #9994 Bots list, archive, move room threads; thread_id from post_to_room | feature-request | rooms-teams-and-delegation | not in scope now |
