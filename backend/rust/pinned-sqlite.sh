#!/usr/bin/env bash
set -euo pipefail

version="3.54.1"
source_id="2026-10-16 14:45:20 555e07ef33f69a0957d24d8e555b702464a131d6f1607f4c3c1e4551e8e6ca76"
archive="sqlite-src-3540100.zip"
url="https://sqlite.org/2026/${archive}"
sha256="387e7f6cad4797b17848c07d453dc6606917bb356a6cfe5a3abafd38c240c71b"
cflags=(
  -O2 -fPIC
  -DSQLITE_THREADSAFE=1
  -DSQLITE_ENABLE_COLUMN_METADATA
  -DSQLITE_ENABLE_DBSTAT_VTAB
  -DSQLITE_ENABLE_FTS3
  -DSQLITE_ENABLE_FTS3_PARENTHESIS
  -DSQLITE_ENABLE_FTS4
  -DSQLITE_ENABLE_FTS5
  -DSQLITE_ENABLE_MATH_FUNCTIONS
  -DSQLITE_ENABLE_RTREE
  -DSQLITE_ENABLE_UNLOCK_NOTIFY
  -DSQLITE_SECURE_DELETE
  -DSQLITE_SOUNDEX
  -DSQLITE_MAX_VARIABLE_NUMBER=250000
)

here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
root="${PINNED_SQLITE_DIR:-$here/target/pinned-sqlite}"
prefix="$root/$version-$(printf '%s\n' "$sha256" "${CC:-cc}" "${cflags[@]}" | sha256sum | cut -c1-16)"

fail() { echo "pinned-sqlite: $*" >&2; exit 1; }

build() {
  [[ -f "$prefix/lib/libsqlite3.a" && -f "$prefix/include/sqlite3.h" ]] && return
  local work
  work="$(mktemp -d "$root/work.XXXXXX")"
  local zip="$work/$archive"
  if [[ -n "${PINNED_SQLITE_ARCHIVE:-}" ]]; then
    cp -- "$PINNED_SQLITE_ARCHIVE" "$zip"
  else
    curl --fail --silent --show-error --location --proto '=https' --tlsv1.2 --output "$zip" "$url"
  fi
  echo "$sha256  $zip" | sha256sum --check --status || fail "$archive does not match SHA-256 $sha256"
  unzip -q "$zip" -d "$work"
  local src="$work/sqlite-src-3540100"
  [[ "$(cat "$src/VERSION")" == "$version" ]] || fail "$archive is not SQLite $version"
  (cd "$src" && ./configure --disable-tcl --disable-shared > "$work/configure.log" 2>&1 && make sqlite3.c > "$work/amalgamation.log" 2>&1) \
    || fail "could not generate the amalgamation; logs in $work"
  grep -Fq "#define SQLITE_SOURCE_ID      \"$source_id\"" "$src/sqlite3.h" || fail "sqlite3.h has an unexpected SQLITE_SOURCE_ID"
  mkdir -p "$work/out/lib" "$work/out/include"
  "${CC:-cc}" "${cflags[@]}" -c "$src/sqlite3.c" -o "$work/sqlite3.o"
  ar rcs "$work/out/lib/libsqlite3.a" "$work/sqlite3.o"
  cp "$src/sqlite3.h" "$src/sqlite3ext.h" "$work/out/include/"
  rm -rf "$prefix"
  mv "$work/out" "$prefix"
  rm -rf "$work"
}

verify() {
  local binary="$1"
  [[ -x "$binary" ]] || fail "$binary is not an executable"
  local dynamic
  dynamic="$(readelf -d "$binary")" || fail "$binary is not an ELF executable"
  if grep -Eq 'NEEDED.*libsqlite3' <<<"$dynamic"; then
    fail "$binary loads a shared SQLite: $(grep -E 'NEEDED.*libsqlite3' <<<"$dynamic")"
  fi
  local reported
  reported="$(timeout 30 "$binary" sqlite-version)" || fail "$binary sqlite-version did not answer"
  [[ "$reported" == "$version"$'\n'"$source_id" ]] || fail "$binary reports SQLite '${reported//$'\n'/ | }', expected $version | $source_id"
  echo "$binary: no shared SQLite; runs SQLite $version ($source_id)"
}

case "${1:-}" in
  run)
    shift
    [[ $# -gt 0 ]] || fail "run needs a command"
    mkdir -p "$root"
    build
    export SQLITE3_STATIC=1 SQLITE3_NO_PKG_CONFIG=1 SQLITE3_LIB_DIR="$prefix/lib" SQLITE3_INCLUDE_DIR="$prefix/include"
    exec "$@"
    ;;
  verify)
    [[ $# -eq 2 ]] || fail "verify needs one binary"
    verify "$2"
    ;;
  *)
    fail "usage: pinned-sqlite.sh run <command> [arguments...] | verify <binary>"
    ;;
esac
