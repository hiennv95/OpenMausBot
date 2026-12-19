The combined default release includes inline message pin persistence, profile
event replay, and scoped desktop bot creation. It was built with four Cargo
jobs. All executable fixtures used pinned Node and disposable test data.

- pin-release.log passes both formats. The active pin now persists in the
  format 2 bot record through selection, pin and clear. The release red,
  caught mirror mutant and original contract guard are in ../2026-12-20-task-pin/.
- sse-release.log passes both formats with dispatch off. The profile route
  is mounted outside the dispatch gate. The previously gated release fails
  format 2 with an empty response in profile-mount-red.log and
  mutant-gated-profile.log. The separate single-publication mutant is caught
  in ../2026-12-20-live-events/.
- create-profile-release.log passes seven checks. These include two original
  profile comparisons, successful creation on both layouts, the additional
  format 2 dispatch-off creation/restart comparison, and two no-write smart
  setup refusal checks. The full smart setup assertion still has its
  separately runnable red fixture. See ../2026-12-19-create/.
- desktop-release.log passes the unchanged format 2 read-only route surface
  and workspace digests. The creation and profile mounts use their own
  authorization and do not mount other conversation writes.
- ../2026-12-20-round3/cargo-test.log records 441 passes and 11 existing ignored
  tests at the previous checkpoint. This build passes all-targets Clippy,
  formatting and repository lint.
- bytes-release.log passes seven original format 2 byte and mirror comparisons,
  including pin and switch, first boot, and the rows-off mirror case.
