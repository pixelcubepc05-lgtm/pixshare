#!/bin/bash
# Builds PixShare.app and PixShare-mac-<arch>.dmg on a Mac (GitHub Actions runs this).
#   bash mac_build/build.sh [version]     (run from the repo folder; version e.g. 1.0.3, default "dev")
set -euo pipefail
VERSION="${1:-dev}"
VERSION="${VERSION#v}"  # release tags look like v1.0.3
ARCH=$(uname -m)  # arm64 (Apple Silicon) or x86_64 (Intel)

if [ "$VERSION" != "dev" ]; then
  sed -i '' "s/^VERSION = \"dev\"/VERSION = \"$VERSION\"/" updater.py
  grep -q "^VERSION = \"$VERSION\"" updater.py
fi

python -c "from PIL import Image; Image.open('pixshare.ico').save('pixshare.icns')"
python -m PyInstaller --windowed --name PixShare --icon pixshare.icns --osx-bundle-identifier com.pixelcube.pixshare \
  --add-data "pixshare_ui.html:." --add-data "viewer.html:." \
  --exclude-module tkinter --exclude-module cv2 \
  --collect-all aiortc --collect-all av --collect-all aioice --collect-all webview --collect-all mss \
  --noconfirm pixshare.py

APP=dist/PixShare.app
PL="$APP/Contents/Info.plist"
plutil -replace CFBundleShortVersionString -string "${VERSION/dev/0.0.0}" "$PL"
# macOS 15 asks before an app talks to other computers on the office network; this is the reason it shows.
plutil -insert NSLocalNetworkUsageDescription -string "PixShare finds the other computers in your office and lets the people you allow view your screen." "$PL"
plutil -replace NSHighResolutionCapable -bool true "$PL"
# Editing Info.plist breaks the signature: sign again (ad-hoc: no Apple Developer account).
codesign --force --deep -s - "$APP"
codesign --verify --deep --strict "$APP" && echo "signature: valid"

rm -rf dmg && mkdir dmg && cp -R "$APP" dmg/ && ln -s /Applications dmg/Applications
# hdiutil sometimes fails with "Resource busy" on GitHub's Macs: try a few times
for try in 1 2 3 4 5; do
  hdiutil create -volname PixShare -srcfolder dmg -ov -format UDZO "dist/PixShare-mac-$ARCH.dmg" && break
  [ "$try" = 5 ] && exit 1
  echo "hdiutil failed, trying again"; sleep 10
done
rm -rf dmg
shasum -a 256 "dist/PixShare-mac-$ARCH.dmg"
