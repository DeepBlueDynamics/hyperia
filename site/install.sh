#!/bin/sh
# Hyperia installer for macOS (arm64 + x64) and Linux
# Usage: curl -fsSL https://deepbluedynamics.com/hyperia/install.sh | sh
set -e

REPO="DeepBlueDynamics/hyperia"
API="https://api.github.com/repos/$REPO/releases/latest"
RELEASES_URL="https://github.com/$REPO/releases"

OS=$(uname -s)
ARCH=$(uname -m)

case "$OS" in
  Darwin)
    case "$ARCH" in
      arm64)   PATTERN="mac-arm64.dmg" ;;
      x86_64)  PATTERN="mac-x64.dmg" ;;
      *)
        echo "Unsupported Mac architecture: $ARCH"
        exit 1
        ;;
    esac
    ;;
  Linux)
    case "$ARCH" in
      x86_64|amd64)
        # Prefer .deb on dpkg-based systems (Ubuntu/Debian/Mint/Pop!_OS),
        # fall back to AppImage everywhere else.
        if command -v dpkg >/dev/null 2>&1; then
          PATTERN="amd64.deb"
          INSTALL_KIND="deb"
        else
          PATTERN="x86_64.AppImage"
          INSTALL_KIND="appimage"
        fi
        ;;
      *)
        echo "Unsupported Linux architecture: $ARCH (only x86_64/amd64 builds exist)."
        echo "Check $RELEASES_URL for available packages."
        exit 1
        ;;
    esac
    ;;
  *)
    echo "Unsupported OS: $OS. For Windows use:"
    echo "  powershell -c \"irm https://deepbluedynamics.com/hyperia/install.ps1 | iex\""
    exit 1
    ;;
esac

verify_sha256() {
  _file="$1"
  _expected="$2"
  [ -z "$_expected" ] && return 0
  case "$_expected" in
    sha256:*) _expected="${_expected#sha256:}" ;;
    *) return 0 ;;
  esac
  _expected=$(printf '%s' "$_expected" | tr 'A-F' 'a-f')
  if ! printf '%s' "$_expected" | grep -Eq '^[0-9a-f]{64}$'; then
    echo "Invalid asset sha256 digest format: $_expected"
    return 1
  fi
  if command -v sha256sum >/dev/null 2>&1; then
    _actual=$(sha256sum "$_file" | awk '{print $1}')
  elif command -v shasum >/dev/null 2>&1; then
    _actual=$(shasum -a 256 "$_file" | awk '{print $1}')
  elif command -v openssl >/dev/null 2>&1; then
    _actual=$(openssl dgst -sha256 "$_file" | awk '{print $NF}')
  else
    echo "Warning: no sha256 tool found; skipping checksum verification."
    return 0
  fi
  _actual=$(printf '%s' "$_actual" | tr 'A-F' 'a-f')
  if [ "$_actual" != "$_expected" ]; then
    echo "SHA-256 checksum mismatch!"
    echo "  Expected: $_expected"
    echo "  Actual:   $_actual"
    return 1
  fi
  echo "==> SHA-256 verified ($_expected)"
}

echo "==> Fetching latest Hyperia release..."
RELEASE_JSON=$(curl --proto '=https' --tlsv1.2 -fsSL "$API")
DOWNLOAD_URL=$(printf '%s\n' "$RELEASE_JSON" \
  | grep '"browser_download_url"' \
  | grep "$PATTERN" \
  | head -1 \
  | sed 's/.*"browser_download_url"[[:space:]]*:[[:space:]]*"\([^"]*\)".*/\1/')

if [ -z "$DOWNLOAD_URL" ]; then
  echo "Could not find a release asset matching $PATTERN"
  echo "Check $RELEASES_URL for manual download."
  exit 1
fi

case "$DOWNLOAD_URL" in
  https://*) ;;
  *)
    echo "Refusing non-HTTPS download URL: $DOWNLOAD_URL"
    exit 1
    ;;
esac

VERSION=$(printf '%s' "$DOWNLOAD_URL" | grep -o '[0-9][0-9]*\.[0-9][0-9]*\.[0-9][0-9]*' | head -1)
if [ -z "$VERSION" ] || ! printf '%s' "$VERSION" | grep -Eq '^[A-Za-z0-9._-]+$'; then
  echo "Invalid version extracted from release URL: $VERSION"
  exit 1
fi

ASSET_DIGEST=$(printf '%s\n' "$RELEASE_JSON" | awk -v url="$DOWNLOAD_URL" '
  /"digest"[[:space:]]*:/ {
    if (match($0, /sha256:[0-9a-fA-F][0-9a-fA-F]*/)) {
      dig = substr($0, RSTART, RLENGTH)
    }
  }
  /"browser_download_url"[[:space:]]*:/ {
    if (index($0, url) > 0) {
      print dig
      exit
    }
    dig = ""
  }
')

echo "==> Downloading Hyperia $VERSION ($ARCH)..."

if [ "$OS" = "Linux" ]; then
  EXT="${INSTALL_KIND}"
  DEB_DIR=""
  case "$INSTALL_KIND" in
    deb)
      TMP_ROOT="${TMPDIR:-/tmp}"
      DEB_DIR=$(mktemp -d "${TMP_ROOT%/}/hyperia-deb.XXXXXX")
      chmod 755 "$DEB_DIR"
      TMP_FILE="$DEB_DIR/hyperia-${VERSION}.deb"
      cleanup_deb() {
        rm -f "$TMP_FILE"
        rmdir "$DEB_DIR" 2>/dev/null || true
      }
      trap cleanup_deb EXIT
      ;;
    appimage)
      TMP_FILE="$HOME/.local/bin/Hyperia-${VERSION}.AppImage"
      mkdir -p "$(dirname "$TMP_FILE")"
      ;;
  esac
  # No --progress-bar: curl's fixed-width bar wraps/spams a line per redraw in
  # embedded terminals (e.g. updating from inside a Hyperia pane). Quiet
  # download with staged messages instead.
  echo "==> Downloading Hyperia ${VERSION} (${EXT})... this can take a minute"
  curl --proto '=https' --tlsv1.2 -fsSL "$DOWNLOAD_URL" -o "$TMP_FILE"
  echo "==> Downloaded $(du -h "$TMP_FILE" 2>/dev/null | cut -f1 || echo ok)"

  if ! verify_sha256 "$TMP_FILE" "$ASSET_DIGEST"; then
    rm -f "$TMP_FILE"
    exit 1
  fi

  case "$INSTALL_KIND" in
    deb)
      chmod 644 "$TMP_FILE"
      echo "==> Installing .deb via apt (will prompt for sudo)..."
      if sudo apt-get install -y "$TMP_FILE"; then
        cleanup_deb
        trap - EXIT
        echo ""
        echo "Hyperia $VERSION installed. Launch from your application menu, or run: hyperia"
      else
        echo ""
        echo ".deb install failed. Try downloading manually from $RELEASES_URL"
        exit 1
      fi
      ;;
    appimage)
      chmod +x "$TMP_FILE"
      echo ""
      echo "Hyperia $VERSION AppImage saved to $TMP_FILE"
      echo "Run it: $TMP_FILE"
      ;;
  esac
  exit 0
fi

# --- macOS path ---
# One private temp dir holds the dmg and its mount point. A template ending in
# X's works with stock BSD mktemp and with GNU mktemp (Homebrew coreutils);
# `mktemp -t hyperia` fails under GNU ("too few X's in template").
TMP_ROOT="${TMPDIR:-/tmp}"
WORK_DIR=$(mktemp -d "${TMP_ROOT%/}/hyperia.XXXXXX")
TMP_DMG="$WORK_DIR/Hyperia.dmg"
MOUNT_POINT="$WORK_DIR/mount"
MOUNTED=""
# Runs on any exit, so a failed install doesn't leave the image attached.
# rmdir, never rm -rf: nothing is deleted through a still-mounted image.
cleanup() {
  if [ -n "$MOUNTED" ]; then
    hdiutil detach "$MOUNT_POINT" -quiet 2>/dev/null || true
  fi
  rm -f "$TMP_DMG"
  rmdir "$MOUNT_POINT" "$WORK_DIR" 2>/dev/null || true
}
trap cleanup EXIT

# Quiet download (see Linux note above — the bar misbehaves in embedded panes).
echo "==> Downloading Hyperia ${VERSION} (dmg)... this can take a minute"
curl --proto '=https' --tlsv1.2 -fsSL "$DOWNLOAD_URL" -o "$TMP_DMG"
echo "==> Downloaded $(du -h "$TMP_DMG" 2>/dev/null | cut -f1 || echo ok)"

verify_sha256 "$TMP_DMG" "$ASSET_DIGEST"

echo "==> Mounting disk image..."
# Use -mountpoint so we control the path — avoids parsing volume names with spaces.
mkdir -p "$MOUNT_POINT"
hdiutil attach "$TMP_DMG" -nobrowse -mountpoint "$MOUNT_POINT" -quiet
MOUNTED=1

echo "==> Installing to /Applications..."
# Resolve the actual .app bundle inside the image. Its name follows productName
# (e.g. "Hyperia-Terminal.app"), so NEVER hardcode it — a hardcoded "Hyperia.app"
# is what broke installs after the app was renamed (cp: …/Hyperia.app: no such
# file or directory).
APP_PATH=$(find "$MOUNT_POINT" -maxdepth 1 -name "*.app" | head -1)
if [ -z "$APP_PATH" ]; then
  echo "No .app found in the downloaded image — aborting."
  exit 1
fi
APP_NAME=$(basename "$APP_PATH")

# Remove any previously-installed Hyperia under ANY of its past names so a rename
# never leaves a stale or duplicate app behind.
for OLD in "Hyperia.app" "Hyperia2.app" "Hyperia Terminal.app" "Hyperia-Terminal.app" "$APP_NAME"; do
  if [ -d "/Applications/$OLD" ]; then
    echo "    Removing existing /Applications/$OLD ..."
    rm -rf "/Applications/$OLD"
  fi
done

cp -R "$APP_PATH" /Applications/

echo "==> Cleaning up..."
cleanup
trap - EXIT

echo ""
echo "Hyperia $VERSION installed successfully."
echo "Open it from /Applications/$APP_NAME or run: open \"/Applications/$APP_NAME\""
