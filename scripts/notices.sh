#!/bin/sh
# Print THIRD-PARTY-NOTICES.txt: the crates linked into the Windows exes
# (normal deps only), with the license files shipped in each crate's source
# from the local cargo registry. Run from the repo, after a build.
# Usage: scripts/notices.sh <target triple>
set -e
cd "$(dirname "$0")/.."
TMP=$(mktemp -d)
trap 'rm -rf "$TMP"' EXIT
# In Git Bash CARGO_HOME can be a path with backslashes.
REGISTRY="$(printf %s "${CARGO_HOME:-$HOME/.cargo}" | tr '\\' '/')/registry/src"

echo "nousort includes the following third-party crates."
echo "Each is listed with its declared license, followed by the license"
echo "files shipped in its source package."
echo
# Our own crates are the ones with a path instead of a registry.
cargo tree --locked --target "$1" -e normal --prefix none -f '{p}|{l}' -p nousort > "$TMP/tree.txt"
sed -e 's/ (\*)$//' -e 's/ (proc-macro)//' "$TMP/tree.txt" | grep -v '^nousort' | sort -u > "$TMP/crates.txt"
cut -d'|' -f1,2 "$TMP/crates.txt" | sed 's/|/  /'
: > "$TMP/nolicense.txt"
while IFS='|' read -r pkg lic; do
  name=${pkg% v*}; ver=${pkg##* v}
  dir=$(ls -d "$REGISTRY"/*/"$name-$ver" 2>/dev/null | head -1)
  [ -n "$dir" ] || { echo "$name $ver ($lic)" >> "$TMP/nolicense.txt"; continue; }
  # License files in any case (License.txt, LICENSE-MIT.md, licence, ...).
  find "$dir" -maxdepth 1 -type f \( -iname 'LICENSE*' -o -iname 'LICENCE*' -o -iname 'COPYING*' -o -iname 'NOTICE*' \) | sort > "$TMP/files.txt"
  [ -s "$TMP/files.txt" ] || { echo "$name $ver ($lic)" >> "$TMP/nolicense.txt"; continue; }
  while read -r f; do
    echo
    echo "================================================================"
    echo "$name $ver: $(basename "$f")"
    echo "================================================================"
    cat "$f"
  done < "$TMP/files.txt"
done < "$TMP/crates.txt"
if [ -s "$TMP/nolicense.txt" ]; then
  # Crates that ship no license file: their declared license's standard
  # text, once for all of them.
  echo
  echo "================================================================"
  echo "Crates without a license file in their source package"
  echo "(each is under the license it declares; standard texts follow):"
  echo "================================================================"
  cat "$TMP/nolicense.txt"
  echo
  echo "---------------------------------------------------------------- MIT"
  grep -v -i "^copyright" LICENSE-MIT
  echo
  echo "---------------------------------------------------------------- Apache-2.0"
  cat LICENSE-APACHE
fi
all=$(wc -l < "$TMP/crates.txt"); none=$(wc -l < "$TMP/nolicense.txt")
echo "$all crates, $none without a license file" >&2
[ "$none" -lt "$all" ] || { echo "no crate sources in $REGISTRY" >&2; exit 1; }
