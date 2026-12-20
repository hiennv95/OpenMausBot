# Standalone config text calibration

The pinned Node and Rust fixtures both preserve and trim a 33-character computer name, a 21-character onboarding date, and a 31-character hint, even though those values occupy 65, 42, and 62 UTF-16 code units. The Node oracle does not impose the hypothesized UTF-16 limits in this case.

`parity.log` compares the complete owner config values for the two fields on the same pinned Node fixture and regular Rust debug binary used for the skill sharing checks. The fixture uses a fake Claude CLI and temporary home. The candidate text-length change was withdrawn because the existing projections already agree on these inputs.
