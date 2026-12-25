#!/bin/bash
# Usage: mutate.sh <mutant worktree at the audited commit> <out dir> <dir holding the new upstream.test.mjs and upstream-features.json>
set -u
W="$1"; OUT="$2"; NEW="$3"; mkdir -p "$OUT"
cd "$W"
reset() { git checkout -q -- . ; git clean -fdq -- backend/rust/src verification; }
use() { if [ "$1" = new ]; then cp "$NEW"/upstream.test.mjs "$NEW"/upstream-features.json verification/; fi; }
json() { node -e "const fs=require('fs');const p='verification/upstream-features.json';const f=JSON.parse(fs.readFileSync(p,'utf8'));($1)(f);fs.writeFileSync(p,JSON.stringify(f,null,2)+'\n')"; }
run() { # name side
  local log="$OUT/$1-$2.log"
  { echo "# mutant: $1 ($3)"; echo "# test: verification/upstream.test.mjs from the $2 version"; echo "# git diff --stat:"; git diff --stat | sed 's/^/#   /'; [ -n "$(git ls-files -d)" ] && git ls-files -d | sed 's/^/#   deleted: /'; echo; node --test verification/upstream.test.mjs 2>&1 | grep -E "^(✔|✖|﹣|ℹ (tests|pass|fail))|AssertionError|no longer|missing|is missing" | head -30; } > "$log"
  printf "%-28s %-4s %s\n" "$1" "$2" "$(grep -E '^ℹ fail' "$log")"
}
declare -a NAMES DESCS CMDS
add() { NAMES+=("$1"); DESCS+=("$2"); CMDS+=("$3"); }
add inventory-drop-module "remove server/routes/routines.ts from the routines row" "json 'f=>{const r=f.find(x=>x.id===\"routines\");r.sources=r.sources.filter(s=>s!==\"server/routes/routines.ts\")}'"
add inventory-rename-route-file "rename server/routes/routines.ts to server/routes/routine.ts in the inventory" "json 'f=>{const r=f.find(x=>x.id===\"routines\");r.sources=r.sources.map(s=>s===\"server/routes/routines.ts\"?\"server/routes/routine.ts\":s)}'"
add inventory-drop-cli "remove the sentinel command from the cli-and-packaging row" "json 'f=>{const r=f.find(x=>x.id===\"cli-and-packaging\");r.contracts.serverCommands=r.contracts.serverCommands.filter(s=>s!==\"sentinel\")}'"
add rust-drop-module-decl "delete 'pub mod sentinel;' from backend/rust/src/lib.rs" "sed -i '' '/^pub mod sentinel;/d' backend/rust/src/lib.rs"
add rust-delete-module-file "delete backend/rust/src/workspace/routines.rs" "rm backend/rust/src/workspace/routines.rs"
add rust-rename-route "rename the route /api/routines to /api/routine in backend/rust/src/workspace/routines.rs" "sed -i '' 's#\"/api/routines\"#\"/api/routine\"#' backend/rust/src/workspace/routines.rs"
add rust-drop-cli "rename the omb-backend sentinel command to sentinal in backend/rust/src/main.rs" "sed -i '' 's#OsStr::new(\"sentinel\")#OsStr::new(\"sentinal\")#' backend/rust/src/main.rs"
add rust-rename-cache-route "rename /api/caches/clear to /api/caches/wipe in backend/rust/src/caches.rs" "sed -i '' 's#\"/api/caches/clear\"#\"/api/caches/wipe\"#' backend/rust/src/caches.rs"
add inventory-drop-host "remove us.i.posthog.com from the automatic-service-requests row" "json 'f=>{const r=f.find(x=>x.id===\"automatic-service-requests\");r.contracts.networkHosts=r.contracts.networkHosts.filter(s=>s!==\"us.i.posthog.com\")}'"
for side in old new; do
  reset; use $side; { echo "# baseline, no mutant"; node --test verification/upstream.test.mjs 2>&1 | grep -E "^(✔|✖|﹣|ℹ (tests|pass|fail))"; } > "$OUT/none-$side.log"; printf "%-28s %-4s %s\n" none $side "$(grep -E '^ℹ fail' "$OUT/none-$side.log")"
  for i in "${!NAMES[@]}"; do
    reset; use $side
    if [ "$side" = old ] && [ "${NAMES[$i]}" = inventory-drop-host ]; then continue; fi
    eval "${CMDS[$i]}"
    run "${NAMES[$i]}" "$side" "${DESCS[$i]}"
  done
done
reset
