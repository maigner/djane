#!/bin/sh
# Build djane.app: the app as something to double-click, keep in the Dock
# and start without a terminal.
#
#     scripts/bundle-macos.sh            # builds target/bundle/djane.app
#     scripts/bundle-macos.sh --install  # and copies it to /Applications
#
# The bundle holds the release build of the app and nothing else; it uses
# only what macOS brings along. It is signed for this Mac only ("ad hoc"),
# which is enough to run it here.
set -eu

cd "$(dirname "$0")/.."
version=$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -1)
# Where cargo puts what it builds: "target" here unless it has been told
# otherwise (CARGO_TARGET_DIR, or a setting of cargo's), in which case a
# target/release of an earlier day must not be bundled in its place.
target=$(cargo metadata --format-version 1 --no-deps | sed -n 's/.*"target_directory":"\([^"]*\)".*/\1/p')
[ -n "$target" ] || { echo "cannot tell where cargo builds to" >&2; exit 1; }
app=$target/bundle/djane.app
# The oldest macOS the app is built to run on; Info.plist below says the same.
export MACOSX_DEPLOYMENT_TARGET=11.0

echo "Building djane $version (release)…"
cargo build --release -p djane

rm -rf "$app"
mkdir -p "$app/Contents/MacOS" "$app/Contents/Resources"
cp "$target/release/djane" "$app/Contents/MacOS/djane"

# The icon, in the sizes macOS asks for, from the one drawing.
iconset=$target/bundle/djane.iconset
rm -rf "$iconset"
mkdir -p "$iconset"
for size in 16 32 128 256 512; do
    double=$((size * 2))
    sips -z "$size" "$size" assets/djane-1024.png --out "$iconset/icon_${size}x${size}.png" >/dev/null
    sips -z "$double" "$double" assets/djane-1024.png --out "$iconset/icon_${size}x${size}@2x.png" >/dev/null
done
iconutil -c icns "$iconset" -o "$app/Contents/Resources/djane.icns"
rm -rf "$iconset"

cat > "$app/Contents/Info.plist" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
    <key>CFBundleName</key>
    <string>djane</string>
    <key>CFBundleDisplayName</key>
    <string>djane</string>
    <key>CFBundleIdentifier</key>
    <string>local.djane.app</string>
    <key>CFBundleExecutable</key>
    <string>djane</string>
    <key>CFBundleIconFile</key>
    <string>djane</string>
    <key>CFBundlePackageType</key>
    <string>APPL</string>
    <key>CFBundleShortVersionString</key>
    <string>$version</string>
    <key>CFBundleVersion</key>
    <string>$version</string>
    <key>CFBundleInfoDictionaryVersion</key>
    <string>6.0</string>
    <key>LSMinimumSystemVersion</key>
    <string>$MACOSX_DEPLOYMENT_TARGET</string>
    <key>LSApplicationCategoryType</key>
    <string>public.app-category.music</string>
    <key>NSHighResolutionCapable</key>
    <true/>
    <key>NSSupportsAutomaticGraphicsSwitching</key>
    <true/>
</dict>
</plist>
PLIST

# What codesign has to say is shown: a bundle that is not signed is turned
# away by another Mac, and by this one after a copy over the network.
codesign --force --sign - "$app" || echo "Note: could not sign the bundle; it will still run on this Mac."
echo "Built $app"

if [ "${1:-}" = "--install" ]; then
    # The new one is in place whole before the old one goes: a copy that
    # fails does not leave /Applications without the app.
    rm -rf /Applications/djane.app.new
    cp -R "$app" /Applications/djane.app.new
    rm -rf /Applications/djane.app
    mv /Applications/djane.app.new /Applications/djane.app
    echo "Installed /Applications/djane.app"
fi
