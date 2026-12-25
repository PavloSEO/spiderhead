#!/bin/sh
# SpiderHead installer for macOS and Linux, run from an unpacked release archive.
#
#   ./install.sh                                    into ~/.local, or /usr/local for root
#   ./install.sh --prefix "$HOME/.local" [--from DIR] [--uninstall]
#
# Layout under PREFIX: lib/spiderhead/bin/* (real files), bin/* (symlinks),
# share/spiderhead/profile.toml (tells `spiderhead update` how it was installed).
set -eu

HERE=$(cd "$(dirname "$0")" && pwd)
PREFIX=""
FROM="$HERE"
UNINSTALL=0

usage() { sed -n '2,8p' "$0" | sed 's/^# \{0,1\}//'; exit "${1:-0}"; }

while [ $# -gt 0 ]; do
  case "$1" in
    --prefix) PREFIX=${2:?}; shift 2 ;;
    --from) FROM=${2:?}; shift 2 ;;
    --uninstall) UNINSTALL=1; shift ;;
    -h|--help) usage 0 ;;
    *) echo "unknown argument: $1" >&2; usage 2 ;;
  esac
done

if [ -z "$PREFIX" ]; then
  if [ "$(id -u)" = 0 ]; then PREFIX=/usr/local; else PREFIX="$HOME/.local"; fi
fi

# FROM is either the package folder (has profile.toml) or a dist folder that holds it.
if [ -f "$FROM/profile.toml" ]; then SRC="$FROM"; else SRC="$FROM/cli"; fi
[ -f "$SRC/profile.toml" ] || { echo "no package in $FROM (run: cargo xtask dist)" >&2; exit 1; }

LIB="$PREFIX/lib/spiderhead/bin"
BIN="$PREFIX/bin"
SHARE="$PREFIX/share/spiderhead"
names=$(ls "$SRC/bin")

if [ "$UNINSTALL" = 1 ]; then
  for n in $names; do rm -f "$BIN/$n" "$LIB/$n"; done
  rm -f "$SHARE/profile.toml"
  echo "removed SpiderHead from $PREFIX"
  exit 0
fi

# Verify checksums before copying anything.
if [ -f "$SRC/SHA256SUMS" ]; then
  if command -v sha256sum >/dev/null 2>&1; then SUM="sha256sum -c"; else SUM="shasum -a 256 -c"; fi
  (cd "$SRC" && $SUM SHA256SUMS >/dev/null) || { echo "checksum mismatch in $SRC" >&2; exit 1; }
fi

mkdir -p "$LIB" "$SHARE" "$BIN"
for n in $names; do
  install -m 755 "$SRC/bin/$n" "$LIB/$n"
  ln -sf "$LIB/$n" "$BIN/$n"
done
install -m 644 "$SRC/profile.toml" "$SHARE/profile.toml"
echo "installed SpiderHead into $PREFIX"
case ":$PATH:" in *":$BIN:"*) ;; *) echo "add $BIN to PATH" ;; esac
