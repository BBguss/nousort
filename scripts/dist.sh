#!/bin/sh
# Build the release zip dist/nousort-<version>-windows-x64.zip from out/,
# plus dist/nousort-<version>-windows-x64.zip.sha256.
# out/ must hold nousort.exe, nousortctl.exe and THIRD-PARTY-NOTICES.txt
# (see "Building from source" in README.md).
set -eu
cd "$(dirname "$0")/.."
VERSION=$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -1)
NAME="nousort-$VERSION-windows-x64"

for f in out/nousort.exe out/nousortctl.exe out/THIRD-PARTY-NOTICES.txt; do
  [ -f "$f" ] || { echo "missing $f: see \"Building from source\" in README.md" >&2; exit 1; }
done

rm -rf "dist/$NAME" "dist/$NAME.zip" "dist/$NAME.zip.sha256"
mkdir -p "dist/$NAME"
cp out/nousort.exe out/nousortctl.exe out/THIRD-PARTY-NOTICES.txt \
   CHANGELOG.md LICENSE-MIT LICENSE-APACHE "dist/$NAME/"
# The logo sits next to the READMEs in the zip; point their image at it.
cp crates/nousort/assets/icon/logo.png "dist/$NAME/logo.png"
for r in README.md README.id.md; do
  sed 's#crates/nousort/assets/icon/logo.png#logo.png#g' "$r" > "dist/$NAME/$r"
done

# The Microsoft Store "python3" alias exists but does not run; pick one that does.
PY=
for p in python3 python; do
  if "$p" -c "import sys" >/dev/null 2>&1; then PY=$p; break; fi
done
[ -n "$PY" ] || { echo "python is needed to write the zip" >&2; exit 1; }

(cd dist && "$PY" -c "
import shutil, sys; shutil.make_archive(sys.argv[1], 'zip', '.', sys.argv[1])" "$NAME")
rm -rf "dist/$NAME"
(cd dist && sha256sum "$NAME.zip" > "$NAME.zip.sha256")
ls -l "dist/$NAME.zip"
cat "dist/$NAME.zip.sha256"
