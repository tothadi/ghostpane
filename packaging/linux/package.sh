#!/usr/bin/env bash
# Builds GhostPane's Linux release packages into target/package/:
#   ghostpane-<version>-linux-<arch>.tar.gz   the directory ghostpane-<version>/: the binary next to the CEF files
#   ghostpane_<version>_<debarch>.deb         with --deb (needs dpkg-deb): /opt/ghostpane, /usr/bin/ghostpane,
#                                             the .desktop file and the icon; chrome-sandbox is SUID root, so
#                                             Chromium's sandbox works where user namespaces are restricted
#                                             (Ubuntu 23.10+)
# Usage (from anywhere in the repo): packaging/linux/package.sh [--deb] [--skip-build]
set -euo pipefail
cd "$(dirname "$0")/../.."

deb=false
build=true
for arg in "$@"; do
  case "$arg" in
    --deb) deb=true ;;
    --skip-build) build=false ;;
    *) echo "unknown option $arg" >&2; exit 2 ;;
  esac
done

version=$(sed -n '/^\[workspace.package\]/,/^\[/s/^version = "\(.*\)"/\1/p' Cargo.toml)
arch=$(uname -m)
case "$arch" in
  x86_64) debarch=amd64 ;;
  aarch64) debarch=arm64 ;;
  *) echo "unsupported architecture $arch" >&2; exit 1 ;;
esac

if $build; then
  cargo build --release -p ghostpane-cli
fi
cef=$(dirname "$(find vendor/cef -name libcef.so | head -1)")
[ -f "$cef/libcef.so" ] || { echo "no CEF distribution under vendor/cef (build once first)" >&2; exit 1; }

out=target/package
name="ghostpane-$version"
stage="$out/$name"
rm -rf "$stage"
mkdir -p "$stage/locales"

# The runtime part of the CEF distribution; libcef.so ships without its debug info (1.5 GB -> 0.3 GB).
for f in "$cef"/*; do
  case "$(basename "$f")" in
    *.so|*.so.*|*.pak|*.dat|*.bin|*.json|chrome-sandbox|CREDITS.html)
      [ "$(basename "$f")" = archive.json ] || cp "$f" "$stage/" ;;
  esac
done
cp "$cef"/locales/* "$stage/locales/"
strip --strip-unneeded "$stage/libcef.so"
cp target/release/ghostpane "$stage/"
strip "$stage/ghostpane"
cp packaging/linux/ghostpane.desktop "$stage/"
cp assets/brand/app-icon.svg "$stage/ghostpane.svg"
cp LICENSE "$stage/LICENSE"
mv "$stage/CREDITS.html" "$stage/CREDITS-CEF.html"

tarball="$out/$name-linux-$arch.tar.gz"
tar -C "$out" -czf "$tarball" "$name"
echo "tarball: $tarball ($(du -h "$tarball" | cut -f1))"

if $deb; then
  root="$out/deb"
  rm -rf "$root"
  mkdir -p "$root/DEBIAN" "$root/opt" "$root/usr/bin" "$root/usr/share/applications" \
    "$root/usr/share/icons/hicolor/scalable/apps" "$root/usr/share/doc/ghostpane"
  cp -r "$stage" "$root/opt/ghostpane"
  rm "$root/opt/ghostpane/ghostpane.desktop" "$root/opt/ghostpane/ghostpane.svg"
  mv "$root/opt/ghostpane/LICENSE" "$root/opt/ghostpane/CREDITS-CEF.html" "$root/usr/share/doc/ghostpane/"
  ln -s ../../opt/ghostpane/ghostpane "$root/usr/bin/ghostpane"
  cp packaging/linux/ghostpane.desktop "$root/usr/share/applications/"
  cp assets/brand/app-icon.svg "$root/usr/share/icons/hicolor/scalable/apps/ghostpane.svg"
  # Chromium's SUID sandbox helper, as in Chrome's own package (dpkg-deb --root-owner-group makes it root's).
  chmod 4755 "$root/opt/ghostpane/chrome-sandbox"
  size=$(du -sk "$root" | cut -f1)
  cat > "$root/DEBIAN/control" <<CONTROL
Package: ghostpane
Version: $version
Architecture: $debarch
Maintainer: Adam Toth <tothadi@users.noreply.github.com>
Installed-Size: $size
Depends: libc6, libgcc-s1, libglib2.0-0t64 | libglib2.0-0, libnspr4, libnss3, libatk1.0-0t64 | libatk1.0-0,
 libatk-bridge2.0-0t64 | libatk-bridge2.0-0, libatspi2.0-0t64 | libatspi2.0-0, libdbus-1-3,
 libcups2t64 | libcups2, libx11-6, libxcomposite1, libxdamage1, libxext6, libxfixes3, libxrandr2, libxcb1,
 libxkbcommon0, libgbm1, libexpat1, libcairo2, libpango-1.0-0, libudev1, libasound2t64 | libasound2
Recommends: fonts-liberation, xdg-utils
Section: web
Priority: optional
Homepage: https://github.com/tothadi/ghostpane
Description: web browser built for AI agents
 GhostPane is a standalone browser on the Chromium engine (CEF) whose primary
 user is an agent: it runs headless, serves its tools over MCP (stdio or HTTP),
 and opens a window or a remote viewer where a person can watch and take over.
CONTROL
  debfile="$out/ghostpane_${version}_${debarch}.deb"
  dpkg-deb --root-owner-group -Zxz --build "$root" "$debfile" > /dev/null
  echo "deb: $debfile ($(du -h "$debfile" | cut -f1))"
fi
