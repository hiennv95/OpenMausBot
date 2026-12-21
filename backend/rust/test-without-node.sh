#!/usr/bin/env bash
set -euo pipefail

manifest="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)/Cargo.toml"
list="$(dirname "$manifest")/tests/needs-node.txt"

if [[ -n "${OMB_VERIFY_UPSTREAM_SOURCE:-}" ]]; then
  echo "Unset OMB_VERIFY_UPSTREAM_SOURCE; this run must not see the pinned upstream tree." >&2
  exit 2
fi

fixture=0
[[ " $* " == *" --all-features "* || " $* " == *contract-fixture* ]] && fixture=1
needs_node=()
checked=()
while read -r first second; do
  [[ -n "$first" ]] || continue
  if [[ -n "$second" ]]; then
    [[ "$first" == contract-fixture ]] || { echo "tests/needs-node.txt: unknown feature $first" >&2; exit 2; }
    needs_node+=("$second")
    (( fixture == 0 )) || checked+=("$second")
  else
    needs_node+=("$first")
    checked+=("$first")
  fi
done < "$list"
list_tests() { cargo test --manifest-path "$manifest" --locked "$@" -- --list --format terse | sed -n 's/: test$//p'; }
listed="$(list_tests "$@")"
default_listed=""
stale=0
for name in "${checked[@]}"; do
  grep -Fxq -- "$name" <<<"$listed" && continue
  [[ -n "$default_listed" ]] || default_listed="$(list_tests)"
  if ! grep -Fxq -- "$name" <<<"$default_listed"; then
    echo "tests/needs-node.txt names a test that does not exist: $name" >&2
    stale=1
  fi
done
(( stale == 0 )) || exit 2

skips=()
for name in "${needs_node[@]}"; do skips+=(--skip "$name"); done
cargo test --manifest-path "$manifest" --locked --no-fail-fast "$@" -- --exact "${skips[@]}"
