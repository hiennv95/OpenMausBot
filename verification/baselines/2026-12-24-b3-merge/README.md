# Hand-off edges, rooms of a move, Data, themes, usage and memory merged, 24 December 2026

macOS arm64 only. Two trees were tested: `e27807fd2` (hand-off, rooms, Data part 3, themes and usage, and the upload fix), then
`81ba6ff89`, which adds the memory work of E4 and changes tests only.

| Check | Tree | Result |
| --- | --- | --- |
| Clippy: default, all, no features and `data`, warnings as errors | `e27807fd2` | clean |
| Rust tests without Node | `e27807fd2` | 776 passed, 0 failed |
| Rust tests with Node | `e27807fd2` | 885 passed, 0 failed |
| Against pinned Node, 1207 tests | `e27807fd2` | 1197 passed, 5 failed, 2 todo, 3 skipped |
| Clippy: default, all and no features | `81ba6ff89` | clean |
| Rust tests without Node | `81ba6ff89` | 786 pass, 0 fail |
| Rust tests with Node | `81ba6ff89` | stopped before the end to merge newer work: 885 pass, 0 fail so far |
| Rust tests without and with Node | `9b9ca2b0` (with the move routes, E10, E1 and E8) | 801 pass, 0 fail; 910 pass, 0 fail |
| 11 affected differential files | `9b9ca2b0` | 138 of 139 pass; the allowlist of default write routes lacked the two new diagnostics routes, since added |
| Rust tests without and with Node, `desktop-readiness` | `a636b8f5` (with E4 skills) | 812 pass, 0 fail; 921 pass, 0 fail; 11 of 11 pass |
| Against pinned Node: desktop-readiness, agents-tools, move-freeze, appearance-usage, steer-gaps | `81ba6ff89` | 75 of 75 |
| `move-files-write` | `81ba6ff89` | 26 of 26, four times |

The five failures on `e27807fd2`:

- `paired` and the test that contains it: Rust does not advertise `botLink`, `botMove` and `move` yet.
- `the default backend accepts only its allowlisted write routes`: the theme and usage routes were not in the test's list. Added.
- `a part refused before its bytes are read still hears why` and the test that contains it: the test listed a temporary folder
  that a CLI's model listing had just removed. The test now skips a folder that is gone, as it already did for a file.

Fixed here:

- Rust answered an upload it refused without reading the rest and closed the connection, so a client still sending could see a
  broken pipe instead of the answer. It now reads on first (`protocol::read_on`, bodies of 64 KiB to 40 MiB, at most 30 seconds).
  Red: one of two formats failed with `EPIPE` within 40 tries. The test's own second try after a closed connection is gone.
- On restore, a path in an attachment tag inside `<pre>`, `<script>`, `<style>`, `<textarea>`, a comment and the like was moved
  where Node leaves it. 11 cases give what pinned Node gives.
- A test certificate's key: LibreSSL 3.3.6 wrote 4 of 1500 P-256 keys one byte short, which `ring` does not read. The test makes
  another.

Not run: the differential tests outside these groups, Linux, Windows, real phones and real engines.
