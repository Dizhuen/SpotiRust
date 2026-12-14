#!/usr/bin/env bash
set -euo pipefail

BIN_PATH="${1:?Usage: build-ipk.sh <binary> <out-dir>}"
OUT_DIR="${2:-dist}"
mkdir -p "${OUT_DIR}"
OUT_DIR="$(cd "${OUT_DIR}" && pwd)"
SCRIPT_DIR="$(cd "$(dirname "$0")" && pwd)"
APP_ID="com.spotirust.app"
VERSION="$(python3 -c "import json; print(json.load(open('${SCRIPT_DIR}/appinfo.json'))['version'])")"
IPK_NAME="${APP_ID}_${VERSION}_arm.ipk"

python3 - "${SCRIPT_DIR}" << 'PYEOF'
import math, os, sys, struct, zlib
d = sys.argv[1]
def write_png(path, w, h, fn):
    if os.path.exists(path): return
    raw = bytearray()
    for y in range(h):
        raw.append(0)
        for x in range(w): raw.extend(fn(x, y, w, h))
    def ch(t, b): return struct.pack(">I", len(b)) + t + b + struct.pack(">I", zlib.crc32(t + b) & 0xffffffff)
    ihdr = struct.pack(">IIBBBBB", w, h, 8, 6, 0, 0, 0)
    open(path, "wb").write(b"\x89PNG\r\n\x1a\n" + ch(b"IHDR", ihdr) + ch(b"IDAT", zlib.compress(bytes(raw), 6)) + ch(b"IEND", b""))
def px(x, y, w, h):
    cx, cy = w / 2.0, h / 2.0
    r = min(w, h) * 0.38
    dx, dy = (x + 0.5) - cx, (y + 0.5) - cy
    dist = math.hypot(dx, dy)
    if dist > r:
        return (18, 18, 18, 255)
    # Three curved sound wave bars inside the Spotify green circle
    nx, ny = dx / r, dy / r
    for y0, rad, half_w in [(-0.28, 1.35, 0.58), (0.04, 1.20, 0.48), (0.34, 1.05, 0.36)]:
        if abs(nx) <= half_w:
            arc_y = y0 + (rad - math.sqrt(max(0.0, rad * rad - nx * nx)))
            if abs(ny - arc_y) <= 0.085:
                return (18, 18, 18, 255)
    return (29, 185, 84, 255)
write_png(os.path.join(d, "icon.png"), 80, 80, px)
write_png(os.path.join(d, "largeIcon.png"), 130, 130, px)
write_png(os.path.join(d, "splash.png"), 320, 180, px)
PYEOF

STAGE="$(mktemp -d)"
trap 'rm -rf "$STAGE"' EXIT
APP_DIR="${STAGE}/data/usr/palm/applications/${APP_ID}"
mkdir -p "${APP_DIR}" "${STAGE}/control"

cp "${BIN_PATH}" "${APP_DIR}/spotirust"
chmod 755 "${APP_DIR}/spotirust"
cp "${SCRIPT_DIR}/appinfo.json" "${SCRIPT_DIR}/icon.png" "${SCRIPT_DIR}/largeIcon.png" "${SCRIPT_DIR}/splash.png" "${APP_DIR}/"

cat > "${STAGE}/control/control" << EOF
Package: ${APP_ID}
Version: ${VERSION}
Section: misc
Priority: optional
Architecture: arm
Installed-Size: $(du -sk "${STAGE}/data" | cut -f1)
Maintainer: Dizhuen
Description: SpotiRust - Native ultra-lightweight Rust Spotify TV client for LG webOS 3.5+
webOS-Package-Format-Version: 2
webOS-Packager-Version: 1.0.0
EOF

echo "2.0" > "${STAGE}/debian-binary"
tar -C "${STAGE}/control" -czf "${STAGE}/control.tar.gz" ./control
tar -C "${STAGE}/data" -czf "${STAGE}/data.tar.gz" ./usr
(cd "${STAGE}" && ar rcs "${OUT_DIR}/${IPK_NAME}" debian-binary control.tar.gz data.tar.gz)

SHA256="$(sha256sum "${OUT_DIR}/${IPK_NAME}" | awk '{print $1}')"
cat > "${OUT_DIR}/repo.json" << EOF
{
  "id": "${APP_ID}",
  "version": "${VERSION}",
  "type": "native",
  "title": "SpotiRust",
  "ipkHash": { "sha256": "${SHA256}" }
}
EOF
echo "Built ${OUT_DIR}/${IPK_NAME} (sha256: ${SHA256})"
