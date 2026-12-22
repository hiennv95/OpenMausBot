# E1 admin routes: cache administration and announcements

Differential test: `backend/rust/tests/differential/admin-routes.test.mjs`, run as
`node verification/with-upstream.mjs node --test --test-name-pattern=<module> <file>` with `OMB_RUST_BIN` set to the
default (debug) binary. Each request goes to the pinned Node fixture (7e949472) and to Rust on a copy of the same
seeded workspace, from six callers (owner, no browser headers, same-origin without owner, wrong owner token,
cross-site with owner, foreign origin). Status, content type, cache-control, allow and body must be identical, no body
may contain the data directory, the home directory or the owner token, and the data directories must hold no new
cache or announcement files.

| Module | Red | Green | Mutant |
| --- | --- | --- | --- |
| Cache administration | `caches-red.log` (route not mounted: empty 404) | `caches-green.log` (3 pass) | `caches-mutant-write-auth.log`: writes checked like reads, anonymous POST answers 404 instead of 403 |
| Announcements | `announcements-red.log` (HEAD answered 200, Node 405) | `announcements-green.log` (1 pass) | `announcements-mutant-enabled.log`: body no longer says `disabled`, GET differs |
| Performance diagnostics | not mounted | | |

Cache administration: Node mounts the routes only on a Cloud home with `OMB_CACHE_SWEEP` on; a standalone server,
which is all the Rust backend is, answers its JSON no-route 404 after the same authorization. The fixture ignores
`OMB_CLOUD_ROLE`, so the cache sweeper itself is not compared.

Announcements: the fixture forces `OMB_DISABLE_ANNOUNCEMENTS=1`, so only Node's disabled answer is compared. Node
without that setting downloads three files from raw.githubusercontent.com on a page's ask and answers bundled cards,
release notes and prompt switches. Rust never fetches and always answers the disabled body; that difference stays open.

Performance diagnostics are not done: `/api/diagnostics/performance` is the text of Node's own recorder (event-loop
stall percentiles, whole-file saves, spawn refusals), `/bots` its process sampler, `/launch` a persisted launch record;
Rust has no producers for them, so a mounted route could only invent numbers.
