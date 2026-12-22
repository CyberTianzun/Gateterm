#!/usr/bin/env bash
# 把 gateterm-desktop-web 与 gateterm-desktop-native 组装成带签名的 macOS .app,
# 并分别打包为附带 /Applications 拖拽快捷方式的 .dmg 磁盘映像,以及给自动更新用的 .zip。
# - Gateterm Desktop Web.app:设置 LSUIElement=1(纯托盘常驻宿主,不在 Dock 留图标)
# - Gateterm.app:完整 GPU 终端工作台窗口程序(保留 Dock 图标与菜单栏)
#
# 签名 / 公证由环境变量控制,本地不设置时退回 ad-hoc 签名(只能本机运行):
#   MACOS_SIGN_IDENTITY   codesign 身份,如 "Developer ID Application: ECLOSION LLC (NJDF9K3F69)";
#                         默认 "-"(ad-hoc)
#   MACOS_SIGN_KEYCHAIN   可选,指定从哪个 keychain 取身份(CI 用临时 keychain)
#   MACOS_NOTARIZE=1      提交 Apple 公证并 staple;需要下面三个变量(App Store Connect API key)
#   APPLE_API_KEY_PATH    AuthKey_XXXX.p8 路径
#   APPLE_API_KEY_ID      Key ID
#   APPLE_API_ISSUER      Issuer ID
# 产物(target/bundle/):
#   gateterm-desktop-web.dmg / gateterm-desktop-native.dmg   给用户下载安装
#   gateterm-desktop-web.zip / gateterm-desktop-native.zip   `ditto` 打包的已公证 .app,给自动更新用
set -euo pipefail

# 默认值跟随本机架构:写死 aarch64 会让 Intel Mac 上的报错建议指向错误的 target
case "$(uname -m)" in
  arm64) HOST_TARGET="aarch64-apple-darwin" ;;
  *)     HOST_TARGET="x86_64-apple-darwin" ;;
esac
TARGET="${1:-$HOST_TARGET}"
ROOT="$(cd "$(dirname "$0")/.." && pwd)"
ICON="$ROOT/clients/desktop-web/assets/icon.icns"
ENTITLEMENTS="$ROOT/scripts/macos-entitlements.plist"
BUNDLE_DIR="$ROOT/target/bundle"

SIGN_IDENTITY="${MACOS_SIGN_IDENTITY:--}"
NOTARIZE="${MACOS_NOTARIZE:-0}"
KEYCHAIN_ARGS=()
[ -n "${MACOS_SIGN_KEYCHAIN:-}" ] && KEYCHAIN_ARGS=(--keychain "$MACOS_SIGN_KEYCHAIN")

if [ "$NOTARIZE" = "1" ]; then
  [ "$SIGN_IDENTITY" != "-" ] || { echo "MACOS_NOTARIZE=1 需要 Developer ID 签名身份(MACOS_SIGN_IDENTITY)" >&2; exit 1; }
  for v in APPLE_API_KEY_PATH APPLE_API_KEY_ID APPLE_API_ISSUER; do
    [ -n "${!v:-}" ] || { echo "MACOS_NOTARIZE=1 但缺少 $v" >&2; exit 1; }
  done
  [ -f "$APPLE_API_KEY_PATH" ] || { echo "找不到 $APPLE_API_KEY_PATH" >&2; exit 1; }
fi

STAGE_ROOT="$(mktemp -d "${TMPDIR:-/tmp}/gateterm-dmg.XXXXXX")"
trap 'rm -rf "$STAGE_ROOT"' EXIT

sign_app() {
  local app_path="$1"
  if [ "$SIGN_IDENTITY" = "-" ]; then
    codesign --force --sign - "$app_path"
  else
    # 公证要求:Hardened Runtime + 安全时间戳。bundle 里只有主可执行文件一个 Mach-O,
    # 直接签 bundle 即可(不用已废弃的 --deep)。
    codesign --force --options runtime --timestamp \
      --entitlements "$ENTITLEMENTS" ${KEYCHAIN_ARGS[@]+"${KEYCHAIN_ARGS[@]}"} \
      --sign "$SIGN_IDENTITY" "$app_path"
  fi
  codesign --verify --deep --strict --verbose=2 "$app_path"
}

sign_dmg() {
  local dmg_path="$1"
  [ "$SIGN_IDENTITY" = "-" ] && return 0
  codesign --force --timestamp ${KEYCHAIN_ARGS[@]+"${KEYCHAIN_ARGS[@]}"} --sign "$SIGN_IDENTITY" "$dmg_path"
  codesign --verify --verbose=2 "$dmg_path"
}

# 提交公证并等待结果;失败时打印 Apple 的详细日志
notarize() {
  local path="$1"
  [ "$NOTARIZE" = "1" ] || return 0
  local auth=(--key "$APPLE_API_KEY_PATH" --key-id "$APPLE_API_KEY_ID" --issuer "$APPLE_API_ISSUER")
  local out status id
  echo "提交公证: $path"
  out="$(xcrun notarytool submit "$path" "${auth[@]}" --wait --timeout 45m --output-format json)" || true
  echo "$out"
  status="$(plutil -extract status raw -o - - <<<"$out" 2>/dev/null || true)"
  id="$(plutil -extract id raw -o - - <<<"$out" 2>/dev/null || true)"
  if [ "$status" != "Accepted" ]; then
    echo "公证失败(status=${status:-unknown}): $path" >&2
    [ -n "$id" ] && xcrun notarytool log "$id" "${auth[@]}" >&2 || true
    return 1
  fi
}

staple() {
  local path="$1"
  [ "$NOTARIZE" = "1" ] || return 0
  local attempt
  # 公证刚通过时 CloudKit 偶尔还查不到票据,稍等重试
  for attempt in 1 2 3 4 5; do
    if xcrun stapler staple "$path"; then
      xcrun stapler validate "$path"
      return 0
    fi
    echo "stapler 第 ${attempt} 次失败,等待后重试..." >&2
    sleep 10
  done
  return 1
}

# 签名 -> 公证 -> staple .app,再输出自动更新用的 zip
finalize_app() {
  local app_path="$1"
  local zip_path="$2"
  sign_app "$app_path"
  if [ "$NOTARIZE" = "1" ]; then
    local submit_zip="$STAGE_ROOT/$(basename "$app_path" .app)-notarize.zip"
    ditto -c -k --keepParent "$app_path" "$submit_zip"
    notarize "$submit_zip"
    rm -f "$submit_zip"
    staple "$app_path"
    spctl --assess --type execute --verbose=2 "$app_path"
  fi
  rm -f "$zip_path"
  # ditto 保留 .app 的权限位、扩展属性与代码签名密封;顶层目录就是 .app 本身
  ditto -c -k --keepParent "$app_path" "$zip_path"
}

finalize_dmg() {
  local dmg_path="$1"
  sign_dmg "$dmg_path"
  notarize "$dmg_path"
  staple "$dmg_path"
}

build_dmg() {
  local app_path="$1"
  local vol_name="$2"
  local dmg_path="$3"
  local stage_name="$4"
  local app_basename
  app_basename="$(basename "$app_path")"
  local stage_dir="$STAGE_ROOT/$stage_name"

  rm -rf "$stage_dir"
  mkdir -p "$stage_dir"
  # ditto 保留 .app 的权限位、扩展属性与代码签名密封
  ditto "$app_path" "$stage_dir/$app_basename"
  ln -s /Applications "$stage_dir/Applications"

  rm -f "$dmg_path"
  # GitHub Actions macOS runner 上 Spotlight 偶发占用临时镜像报 Resource busy,最多重试 5 次
  local attempt
  for attempt in 1 2 3 4 5; do
    if hdiutil create -volname "$vol_name" -srcfolder "$stage_dir" -ov -format UDZO "$dmg_path"; then
      rm -rf "$stage_dir"
      return 0
    fi
    rm -f "$dmg_path"
    echo "hdiutil create 第 ${attempt} 次失败,等待后重试..." >&2
    sleep 2
  done
  echo "无法创建 DMG: $dmg_path" >&2
  return 1
}

mkdir -p "$BUNDLE_DIR"
# 清理历史遗留的旧命名目录,避免本地重复构建时混淆
rm -rf "$BUNDLE_DIR/gateterm-desktop-web.app" "$BUNDLE_DIR/gateterm-desktop-native.app"

# 两个 app 都在 PTY 里跑用户的 shell / agent,子进程申请这些权限时 macOS 用宿主 app 的用途说明
USAGE_KEYS='    <key>NSMicrophoneUsageDescription</key>
    <string>A program running in a Gateterm terminal wants to use the microphone.</string>
    <key>NSCameraUsageDescription</key>
    <string>A program running in a Gateterm terminal wants to use the camera.</string>
    <key>NSAppleEventsUsageDescription</key>
    <string>A program running in a Gateterm terminal wants to control another app.</string>'


# 1. Gateterm Desktop Web.app -> gateterm-desktop-web.dmg
WEB_APP="$BUNDLE_DIR/Gateterm Desktop Web.app"
WEB_DMG="$BUNDLE_DIR/gateterm-desktop-web.dmg"
WEB_ZIP="$BUNDLE_DIR/gateterm-desktop-web.zip"
WEB_BIN="$ROOT/target/$TARGET/release/gateterm-desktop-web"
WEB_VERSION="$(sed -n 's/^version *= *"\(.*\)"/\1/p' "$ROOT/Cargo.toml" "$ROOT/clients/desktop-web/Cargo.toml" | head -1)"
[ -n "$WEB_VERSION" ] || { echo "无法从 Cargo.toml 读出 version" >&2; exit 1; }
[ -f "$WEB_BIN" ] || { echo "找不到 $WEB_BIN,先跑 cargo build --release --target $TARGET -p gateterm-desktop-web" >&2; exit 1; }

rm -rf "$WEB_APP" "$WEB_DMG" "$WEB_ZIP"
mkdir -p "$WEB_APP/Contents/MacOS" "$WEB_APP/Contents/Resources"
cp "$WEB_BIN" "$WEB_APP/Contents/MacOS/gateterm-desktop-web"
chmod 755 "$WEB_APP/Contents/MacOS/gateterm-desktop-web"
cp "$ICON" "$WEB_APP/Contents/Resources/icon.icns"

cat > "$WEB_APP/Contents/Info.plist" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
    <key>CFBundleName</key>
    <string>Gateterm Desktop Web</string>
    <key>CFBundleDisplayName</key>
    <string>Gateterm Desktop Web</string>
    <key>CFBundleIdentifier</key>
    <string>com.gateterm.desktop.web</string>
    <key>CFBundleExecutable</key>
    <string>gateterm-desktop-web</string>
    <key>CFBundleIconFile</key>
    <string>icon.icns</string>
    <key>CFBundlePackageType</key>
    <string>APPL</string>
    <key>CFBundleShortVersionString</key>
    <string>$WEB_VERSION</string>
    <key>CFBundleVersion</key>
    <string>$WEB_VERSION</string>
    <key>NSHumanReadableCopyright</key>
    <string>2026 © ECLOSION LLC, WA</string>
    <key>LSMinimumSystemVersion</key>
    <string>11.0</string>
    <key>LSUIElement</key>
    <true/>
$USAGE_KEYS
</dict>
</plist>
PLIST

finalize_app "$WEB_APP" "$WEB_ZIP"
build_dmg "$WEB_APP" "Gateterm Desktop Web" "$WEB_DMG" "web"
finalize_dmg "$WEB_DMG"
echo "$WEB_APP"
echo "$WEB_DMG"
echo "$WEB_ZIP"

# 2. Gateterm.app -> gateterm-desktop-native.dmg
NATIVE_APP="$BUNDLE_DIR/Gateterm.app"
NATIVE_DMG="$BUNDLE_DIR/gateterm-desktop-native.dmg"
NATIVE_ZIP="$BUNDLE_DIR/gateterm-desktop-native.zip"
NATIVE_BIN="$ROOT/clients/desktop-native/target/$TARGET/release/gateterm-desktop-native"
NATIVE_VERSION="$(sed -n 's/^version *= *"\(.*\)"/\1/p' "$ROOT/clients/desktop-native/Cargo.toml" | head -1)"
[ -n "$NATIVE_VERSION" ] || { echo "无法从 clients/desktop-native/Cargo.toml 读出 version" >&2; exit 1; }
[ -f "$NATIVE_BIN" ] || { echo "找不到 $NATIVE_BIN,先跑 cargo build --release --target $TARGET --manifest-path clients/desktop-native/Cargo.toml -p gateterm-desktop-native" >&2; exit 1; }

rm -rf "$NATIVE_APP" "$NATIVE_DMG" "$NATIVE_ZIP"
mkdir -p "$NATIVE_APP/Contents/MacOS" "$NATIVE_APP/Contents/Resources"
cp "$NATIVE_BIN" "$NATIVE_APP/Contents/MacOS/gateterm-desktop-native"
chmod 755 "$NATIVE_APP/Contents/MacOS/gateterm-desktop-native"
cp "$ICON" "$NATIVE_APP/Contents/Resources/icon.icns"

cat > "$NATIVE_APP/Contents/Info.plist" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
    <key>CFBundleName</key>
    <string>Gateterm</string>
    <key>CFBundleDisplayName</key>
    <string>Gateterm</string>
    <key>CFBundleIdentifier</key>
    <string>com.gateterm.desktop.native</string>
    <key>CFBundleExecutable</key>
    <string>gateterm-desktop-native</string>
    <key>CFBundleIconFile</key>
    <string>icon.icns</string>
    <key>CFBundlePackageType</key>
    <string>APPL</string>
    <key>CFBundleShortVersionString</key>
    <string>$NATIVE_VERSION</string>
    <key>CFBundleVersion</key>
    <string>$NATIVE_VERSION</string>
    <key>NSHumanReadableCopyright</key>
    <string>2026 © ECLOSION LLC, WA</string>
    <key>LSMinimumSystemVersion</key>
    <string>11.0</string>
    <key>NSHighResolutionCapable</key>
    <true/>
$USAGE_KEYS
</dict>
</plist>
PLIST

finalize_app "$NATIVE_APP" "$NATIVE_ZIP"
build_dmg "$NATIVE_APP" "Gateterm" "$NATIVE_DMG" "native"
finalize_dmg "$NATIVE_DMG"
echo "$NATIVE_APP"
echo "$NATIVE_DMG"
echo "$NATIVE_ZIP"
