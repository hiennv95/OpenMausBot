# Require rollback after Rust writes

Each rollout designates one Node predecessor that must reopen the same workspace after the Rust backend writes to it. Verify that the predecessor retains the Rust changes and can continue writing. Keep commit `0674580` as the behavioral reference. Restoring a pre-cutover backup remains a separate recovery path because it can omit changes made after the switch.
