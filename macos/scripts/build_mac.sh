#!/bin/bash
# 构建并打包 RecentFolderDock.app（ad-hoc 签名 + zip）。
# 用法：bash scripts/build_mac.sh [--skip-build]
set -euo pipefail
ROOT="$(cd "$(dirname "$0")/.." && pwd)"
cd "$ROOT"

APP_NAME="RecentFolderDock"
DIST="$ROOT/dist"
STAGE="$DIST/最近文件夹快跳"
APP="$STAGE/$APP_NAME.app"
VERSION="$(grep -m1 '^version' Cargo.toml | sed -E 's/.*"([^"]+)".*/\1/')"

if [[ "${1:-}" != "--skip-build" ]]; then
    cargo build --release
fi
BIN="$ROOT/target/release/recentfolderdock"
[[ -x "$BIN" ]] || { echo "找不到 release 二进制：$BIN"; exit 1; }

rm -rf "$STAGE"
mkdir -p "$APP/Contents/MacOS" "$APP/Contents/Resources"
cp "$BIN" "$APP/Contents/MacOS/recentfolderdock"
chmod +x "$APP/Contents/MacOS/recentfolderdock"
cp "$ROOT/packaging/recent-folder-dock-icon.icns" "$APP/Contents/Resources/recent-folder-dock-icon.icns"
sed "s/__VERSION__/$VERSION/g" "$ROOT/packaging/Info.plist" > "$APP/Contents/Info.plist"
printf 'APPL????' > "$APP/Contents/PkgInfo"
cp "$ROOT/packaging/首次打开必看.txt" "$STAGE/首次打开必看.txt"

# ad-hoc 签名（含资源 seal），并用 --strict 校验
codesign --force --deep --sign - "$APP" >/dev/null
codesign --verify --deep --strict "$APP"

# zip（ditto 保留权限与 UTF-8 文件名）
ZIP="$DIST/最近文件夹快跳-v${VERSION}-macOS.zip"
rm -f "$ZIP"
ditto -c -k --sequesterRsrc --keepParent "$STAGE" "$ZIP"

echo "构建完成：v$VERSION"
echo "  APP: $APP"
echo "  ZIP: $ZIP"
ls -lh "$ZIP" | awk '{print "  大小: "$5}'
