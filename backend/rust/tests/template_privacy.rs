#[path = "../src/test_upstream.rs"]
mod test_upstream;

use omb_backend::template_privacy::TemplatePrivacy;
use serde_json::{Value, json};
use std::io::Write;
use std::process::{Command, Stdio};

const ORACLE: &str = r#"
import { readFileSync } from 'node:fs';
import { personalNames, scrubText, scrubTree } from './shared/publish-scrub.ts';
import { redactSecretsInText } from './shared/redact.ts';
const names = personalNames(['Jane Doe', 'janedoe']);
const results = JSON.parse(readFileSync(0, 'utf8')).map(fields => {
  const secret = scrubTree(fields).counts.secrets > 0;
  const masked = fields.map(field => redactSecretsInText(field));
  const redacted = masked.filter((field, at) => field !== fields[at]).length;
  const text = masked.map(field => /^[a-z0-9][a-z0-9_-]{0,63}$/.test(field)
    ? scrubText(field).text : scrubText(field, { names }).text);
  const { counts } = scrubTree(masked, { names });
  return { text, counts, redacted, secret: secret || counts.secrets > 0 };
});
process.stdout.write(JSON.stringify(results));
"#;

#[test]
fn template_text_matches_the_upstream_credential_and_privacy_passes() {
    let examples = [
        "/Users/janedoe/WorkSpace/notes.md",
        r"C:\Users\Jane Doe wrote this",
        r"\\host\Users\Jane Doe\notes",
        "jane.doe@acme.io",
        "jane%40acme.io",
        "you@example.com",
        "+44 20 7946 0958",
        "jane-helper, Jane Doe, @janedoe, /srv/janedoe/x",
        "xghp_abcdefghijklmnopqrstuvwxyz",
        "ghp_abcdefghijklmnopqrstuvwxyz",
        "Bearer abc.def-ghi_jkl123456789",
        r#"{"Authorization":"Basic YTpi"}"#,
        "Authorization: Basic YOUR_CREDENTIALS",
        "MY_SERVICE_API_KEY=abcd1234efgh",
        "--token 'short' --password --other-flag",
        "postgres://admin:hunter2pass@db.example.test/app",
        "eyJaaaaaaaa.bbbbbbbb.cccccccc--",
        "omd_AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA",
        "omd_AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA",
        "omg_AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA",
        "token is omd_AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA ok",
        "Jane Doe%5cWorkSpace",
        "12345 67890",
        "!!! ---",
    ];
    let cases: Vec<_> = ["", "Lead: ", "Before (", "https://acme.org"]
        .iter()
        .flat_map(|before| {
            ["", " after", ").", "/somewhere"]
                .iter()
                .map(move |after| examples.map(|example| format!("{before}{example}{after}")))
        })
        .collect();
    let mut oracle = Command::new("node")
        .args([
            "--experimental-strip-types",
            "--input-type=module",
            "-e",
            ORACLE,
        ])
        .current_dir(test_upstream::root())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .expect("run the upstream redactors with Node 24 or newer");
    oracle
        .stdin
        .take()
        .unwrap()
        .write_all(&serde_json::to_vec(&cases).unwrap())
        .unwrap();
    let output = oracle.wait_with_output().unwrap();
    assert!(output.status.success(), "upstream scrub oracle failed");
    let expected: Vec<Value> = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(expected.len(), cases.len());
    for (case, expected) in cases.iter().zip(expected) {
        let mut privacy = TemplatePrivacy::new(["Jane Doe", "janedoe"], "", &[]);
        let text: Vec<_> = case.iter().map(|field| privacy.field(field)).collect();
        assert_eq!(
            json!({
                "text": text, "counts": privacy.counts(),
                "redacted": privacy.redacted_fields(), "secret": privacy.contains_credential(),
            }),
            expected,
            "synthetic inputs: {case:?}"
        );
        let mut again = TemplatePrivacy::new(["Jane Doe", "janedoe"], "", &[]);
        assert_eq!(
            text.iter()
                .map(|field| again.field(field))
                .collect::<Vec<_>>(),
            text,
            "a public field changed when processed again"
        );
    }
}
