# Engine startup status cache

The Rust reader compares the saved instance ID, driver and CLI with a target supplied by the running registry. It returns display snapshots from the matching rows in file order. Later accepted duplicates replace the snapshot in its original position. The status cache carries no authority to run a provider or sign in.

The pinned workspace fixture uses the Node writer for the current file format and the Node reader for every expected result. It checks changed and removed targets, stale and invalid duplicate rows, 14 reason codes, account and diagnostic field filtering, malformed JSON and absence. The Rust reader uses the existing bounded model-cache file access code. The confinement test supplies valid data through linked paths and an oversized file and verifies that those paths yield no snapshots.

The first Muse CLI review reached its step cap. A focused second review found two issues in the initial implementation. Sorting by ID changed the saved ordering, and returning raw I/O errors changed the behavior of this optional cache. The final reader preserves first valid insertion order and degrades unreadable, unsafe and oversized paths to an empty result. It retains the 4 MiB bound on provider data and refuses links, including links accepted by the Node filesystem reader. The focused fixture compares both output order and all pinned reason codes and validates the defensive differences.

The first oversized-file fixture exceeded Rust’s formatting-width limit before writing its input. The corrected fixture appends spaces as bytes, verifies the valid control file and checks the oversized version. The superseded failure is retained.

The full instances route still needs a production registry, live status refresh, model discovery and caller-specific response filtering. These cache tests do not qualify those paths.
