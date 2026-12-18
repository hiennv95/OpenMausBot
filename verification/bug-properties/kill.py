#!/usr/bin/env python3
"""Puts each defect back, runs the property that must fail, restores the file and keeps the log.

Run from the repository root with a clean backend/rust tree and OMB_VERIFY_UPSTREAM_SOURCE set.
Name mutants as arguments to run only those.
"""
import pathlib, re, subprocess, sys

ROOT = pathlib.Path("backend/rust")
LOGS = pathlib.Path("verification/bug-properties/kills")
BASE = "e85d99c3"  # the tree before the fixes made alongside these properties
CREDENTIALS = "src/template_privacy/credentials.rs"
REPLY = "src/workspace/claude_dispatch/reply.rs"
SESSIONS = "src/standalone_sessions.rs"
HOOK = "\n#[cfg(test)]\nmod properties;\n"

def lib(name):
    return ["--test", name]

def binary(filter, fixture=True):
    return (["--features", "contract-fixture"] if fixture else []) + ["--bin", "omb-backend", filter]

def original(path, hook=""):
    def apply(_):
        return subprocess.check_output(["git", "show", f"{BASE}:backend/rust/{path}"], text=True) + hook
    return apply

def replace(old, new):
    def apply(text):
        assert text.count(old) == 1, f"injection point found {text.count(old)} times: {old!r}"
        return text.replace(old, new)
    return apply

# GitHub push protection reads the shrunk proptest inputs in a kill log as real credentials.
PREFIXES = (r"omd_|omg_|sk-|sk_live_|sk_test_|rk_live_|rk_test_|xai-|gsk_|csk-|LLM\||hf_|pypi-AgE|ghp_|gho_|ghu_|ghs_"
            r"|ghr_|github_pat_|glpat-|gldt-|glrt-|glrtr-|xox[abopsr]-|xapp-|AKIA|ASIA|AIza|npm_|ntn_|pplx-|whsec_|SG\.|bak_|ya29\.")
TOKEN = re.compile(rf"(?<![A-Za-z0-9])({PREFIXES})([A-Za-z0-9_.+=/|-]{{8,}})")
STILL_TOKEN = re.compile(rf"(?:{PREFIXES})[A-Za-z0-9_.+=/|-]{{16,}}")

def mask_tokens(log):
    """Keeps the prefix and the length of every token-shaped value, so the test name, the verdict and the panic location stay."""
    return TOKEN.sub(lambda m: f"{m[1]}«{len(m[2])} chars»", log)

def caught(log, test):
    """The named test failed on its own assertion, not on a fixture that could not be built."""
    lines = log.splitlines()
    if not any(line.startswith("test ") and test in line and line.endswith("FAILED") for line in lines):
        return False
    blocks = log.split("\n---- ")[1:]
    block = next((block for block in blocks if test in block.split("\n", 1)[0]), "")
    block = block.split("\nfailures:")[0]
    # The runner's own `.unwrap()` carries the failed assertion; any other one is the fixture.
    unrelated = re.search(r"called `\w+::unwrap\(\)` on (?!an `Err` value: Fail\()", block)
    return ("Test failed:" in block or "assertion" in block) and not unrelated

def bearer_first(text):
    early = '''    output = replace(output, pattern!(r"((?-u:\\b)Bearer\\s+)([A-Za-z0-9._~+/=-]{12,})"),
        |m, _, _| Some(token(m, 2, "")));
'''
    return replace("    output = pem(output);\n", early + "    output = pem(output);\n")(text)

SINGLE_ALTERNATION = """let shapes: Vec<_> = PROVIDER_PATTERNS
        .iter()
        .map(|shape| shape.as_str().replace("(?P<exact>)", ""))
        .collect();
    let alternation = Regex::new(&shapes.join("|")).expect("one alternation");
    output = replace(output, &alternation, |m, _, _| Some(mask(&m[0])));
    for pattern in PROVIDER_PATTERNS.iter().take(0) {"""

# name, file, injection, cargo test arguments, properties that must fail
KILLS = [
    ("original-provider-alternation", CREDENTIALS,
     replace("for pattern in PROVIDER_PATTERNS.iter() {", SINGLE_ALTERNATION), lib("secret_properties"),
     ["no_key_survives_inside_a_dotted_run_of_keys", "redaction_matches_pinned_node_on_arbitrary_transcripts"]),
    ("original-live-cap-skip", REPLY, original(REPLY, HOOK), binary("reply::properties"),
     ["a_key_at_any_distance_behind_a_gitlab_token_is_never_published"]),
    ("sequential-held-replace", CREDENTIALS,
     replace("let mut output = mask_held(input, held_credentials);",
             "let mut output = input.to_owned();\n    for held in held_credentials.iter().filter(|v| !v.is_empty()) {\n        output = output.replace(held, \"••••••\");\n    }"),
     binary("reply::properties"), ["a_saved_reply_shows_no_part_of_overlapping_held_credentials"]),
    ("original-cookie-reader", SESSIONS, original(SESSIONS, HOOK), binary("standalone_sessions::properties", False),
     ["the_session_cookie_matches_pinned_node_across_repeated_fields"]),
    ("plural-key-suffix-kept", CREDENTIALS,
     replace('format!("{}={}{}", &m[1], &m[2], mask(&m[3]))', 'format!("{}s={}{}", &m[1], &m[2], mask(&m[3]))'),
     lib("secret_properties"), ["redaction_matches_pinned_node_on_arbitrary_transcripts"]),
    ("provider-passes-removed", CREDENTIALS,
     replace("for pattern in PROVIDER_PATTERNS.iter() {", "for pattern in PROVIDER_PATTERNS.iter().take(0) {"),
     lib("secret_properties"), ["a_provider_key_never_survives_redaction"]),
    ("live-provider-matcher-bypassed", REPLY,
     replace("let (delta, shapes) = self.providers.visible(delta);", "let shapes = Vec::<Range<usize>>::new();"),
     binary("reply::properties"), ["a_shaped_key_split_across_deltas_is_never_published"]),
    ("no-retained-prefix", REPLY, replace(".map(|value| value.prefix)\n", ".map(|_| 0)\n"),
     binary("reply::properties"),
     ["a_held_credential_split_across_deltas_is_never_published", "chunking_never_changes_what_is_published"]),
    ("envelope-scrub-bypassed", REPLY,
     replace("let delta = self.envelope.visible(delta);", "let delta = delta;"),
     binary("reply::properties"), ["a_private_goal_envelope_split_across_deltas_is_never_published"]),
    ("first-cookie-field-only", SESSIONS,
     replace(".get_all(header::COOKIE)\n        .iter()", ".get(header::COOKIE)\n        .into_iter()"),
     binary("standalone_sessions::properties", False),
     ["the_session_cookie_matches_pinned_node_across_repeated_fields"]),
    ("logout-ends-installation", SESSIONS,
     replace("if remove_installation && let Some(installation)", "if let Some(installation)"),
     binary("standalone_sessions::properties", False), ["logout_ends_exactly_one_session_and_expiry_ends_each"]),
    ("expiry-guard-removed", SESSIONS,
     replace("if record.expires_at <= now || !local_session", "if !local_session"),
     binary("standalone_sessions::properties", False), ["logout_ends_exactly_one_session_and_expiry_ends_each"]),
    ("delivery-filter-removed", "src/workspace.rs",
     replace("if !delivers_to(frame.person.as_deref()", "if false && !delivers_to(frame.person.as_deref()"),
     binary("workspace::properties"), ["a_stream_yields_exactly_the_frames_its_person_may_see"]),
    ("json-keys-sorted", "src/harness_mcp/json.rs",
     replace("        Ok(Json::Object(entries))", "        entries.sort_by(|a, b| a.0.cmp(&b.0));\n        Ok(Json::Object(entries))"),
     lib("wire_properties"), ["forwarded_json_keeps_the_bytes_pinned_node_would_write"]),
    ("registry-read-checkpoints", "src/registry.rs",
     replace("    db.set_db_config(DbConfig::SQLITE_DBCONFIG_NO_CKPT_ON_CLOSE, true)?;\n", "    let _ = DbConfig::SQLITE_DBCONFIG_NO_CKPT_ON_CLOSE;\n"),
     lib("wal_properties"), ["a_registry_read_sees_wal_rows_without_checkpointing_them"]),
    ("read-queue-fails-fast", "src/workspace/history.rs",
     replace("        let _waiting = self.waiting", "        if true {\n            return None;\n        }\n        let _waiting = self.waiting"),
     binary("history::properties"), ["concurrent_reads_wait_their_turn_and_only_the_overflow_is_refused"]),
    ("bearer-whole-mask-removed", CREDENTIALS, replace("    mask_values_whole(output)\n", "    output\n"),
     lib("secret_properties"),
     ["a_bearer_token_holding_a_key_is_one_mask", "redaction_matches_pinned_node_on_arbitrary_transcripts"]),
    ("url-password-whole-mask-removed", CREDENTIALS,
     replace('.map(|length| format!("{}«redacted {length} chars»@", &m[1]))', '.map(|_| m[0].to_string())'),
     lib("upstream_redaction_gaps"),
     ["a_secret_pinned_node_leaves_in_fragments_is_masked_whole",
      "a_prefix_in_a_basic_value_or_a_slashed_password_goes_with_its_token"]),
    ("url-authority-filter-removed", CREDENTIALS,
     replace('                .filter(|_| !m[2].starts_with("//"))\n', ''),
     ["--lib", "removes_secrets_outside_the_publication_patterns"],
     ["removes_secrets_outside_the_publication_patterns"]),
    ("bearer-before-other-passes", CREDENTIALS, bearer_first, lib("secret_properties"),
     ["a_secret_that_starts_inside_a_bearer_token_is_masked_whole"]),
    ("google-shape-removed", CREDENTIALS, replace(r"ya29\.[A-Za-z0-9_.+=/-]{20,}", r"zz29\.[A-Za-z0-9_.+=/-]{20,}"), lib("upstream_redaction_gaps"),
     ["a_google_access_token_is_masked_where_pinned_node_keeps_it"]),
    ("google-overlap-step-removed", CREDENTIALS, replace("output = mask_glued_google(output);", ""),
     lib("upstream_redaction_gaps"),
     ["a_google_access_token_behind_another_key_is_masked",
      "a_google_access_token_holding_another_key_is_masked_whole"]),
    ("google-pass-before-value-passes", CREDENTIALS,
     replace("output = mask_glued_google(output);",
             "output = replace(output, google(), |m, _, _| Some(mask(&m[0])));"),
     lib("upstream_redaction_gaps"), ["a_google_access_token_holding_another_key_is_masked_whole"]),
    ("google-punctuation-ends-live-run", REPLY,
     replace('self.google |= &self.tail == b"ya29.";', "self.google |= false;"), binary("reply::properties"),
     ["a_google_access_token_split_across_deltas_is_never_published"]),
]

LOGS.mkdir(parents=True, exist_ok=True)
survived, stale = [], []
for name, path, inject, args, expected in KILLS:
    if sys.argv[1:] and name not in sys.argv[1:]:
        continue
    file = ROOT / path
    saved = file.read_bytes()
    try:
        mutated = inject(saved.decode())
    except AssertionError as error:
        print(f"{name}: STALE {error}", flush=True)
        stale.append(name)
        continue
    command = ["cargo", "test", "--locked", "--offline", *args]
    clean = subprocess.run(command, cwd=ROOT, capture_output=True, text=True)
    assert clean.returncode == 0, f"{name}: fails before the injection\n{clean.stdout}{clean.stderr}"
    try:
        file.write_text(mutated)
        run = subprocess.run(command, cwd=ROOT, capture_output=True, text=True)
    finally:
        file.write_bytes(saved)
    log = run.stdout + run.stderr
    missing = [test for test in expected if not caught(log, test)]
    written = mask_tokens(f"$ {' '.join(command)}\nexit={run.returncode}\n{log}")
    (LOGS / f"{name}.log").write_text(written)
    leak = STILL_TOKEN.search(written)
    assert not leak, f"{name}: the written log still holds a token-shaped value starting {leak[0][:12]!r}"
    print(f"{name}: exit={run.returncode} {'KILLED by ' + ', '.join(expected) if not missing else 'SURVIVED: ' + ', '.join(missing)}", flush=True)
    survived += [name] if missing else []
print(f"SURVIVED: {survived or 'none'}  STALE: {stale or 'none'}", flush=True)
sys.exit(1 if survived or stale else 0)
