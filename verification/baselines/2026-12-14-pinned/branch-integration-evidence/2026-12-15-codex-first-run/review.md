# First-run native Codex readiness

The release preceding this change skips native Codex when its default profile does not exist. The installed CLI reports signed out with no local profile in the immutable Node login reader and under the default Rust server. The release HTTP check exercised homes both under the system temporary directory and outside it with non-loopback connections refused by the kernel.

Codex can create its normal helper directory during a login probe outside the system temporary directory. Rust accepts that directory transition for a definite signed-out reply when the same user's home still resolves to the same directory and the new default profile has neither a credential file nor a config file. A fault fixture places a credential file while that probe runs. Removing the credential check makes the fixture report the obsolete signed-out result.

Muse CLI identified the remaining limitations of the filesystem recheck. It captures the state around the observation, while the CLI owns keyring interactions and helper setup. Rust still requires a usable HOME, rejects explicitly configured missing profile directories, and does not initialize a default profile inside the leased workspace. The change establishes picker readiness. Production bot launch and the upgrade engine-count route still require the execution runtime.
