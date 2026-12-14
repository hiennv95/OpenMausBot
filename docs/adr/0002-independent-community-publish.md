# Independent community-template publishing

Upstream publishing posts the template folder to the hosted Admin at `/api/cloud/community/submissions`, signed with a MausBot sign-in token or a Cloud home machine signature, and the Admin's GitHub App opens the pull request. The standalone backend has neither credential. Calling that endpoint would also send template data to official infrastructure.

The affected capability is one-click community publishing from the app. Local drafts, details, ZIP downloads, save-to-folder and the manual GitHub upload path cover other operations. The replacement or disposition for in-app publishing is still open in the [compatibility inventory](../../verification/upstream-features.json).

Replacement (proposed, not approved): port the upstream publish-repo flow in `server/share-github-repo.ts`. The user picks their own repository, and the GitHub calls travel through their own connected-apps GitHub connection over the MCP relay, so the backend never holds the token. No Admin, no shared GitHub App. The relay itself is a user-authorized external integration and stays. Porting it needs the connected-apps relay in the Rust backend, which is still open work.

In the current fixture the Rust backend exposes no publish route. Its 404 surfaces through `api()` as a thrown error, and the card's publish action catches it into a visible failed state with error text. Export, details, download, and save-folder have matching Rust routes, The visible failure records the current compatibility gap.
