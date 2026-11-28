#!/usr/bin/env bash
set -euo pipefail

APP_NAME="outliner"
BINARY_NAME="outliner"
APP_DIR="AppDir"
ICON_SRC="${ICON_SRC:-assets/outliner.png}"
CPDF_BIN="${CPDF_BIN:-$(command -v cpdf)}"
DJVUSED_BIN="${DJVUSED_BIN:-$(command -v djvused)}"

if [[ -z "${CPDF_BIN}" || ! -x "${CPDF_BIN}" ]]; then
  echo "Error: cpdf binary not found. Install cpdf or set CPDF_BIN=/path/to/cpdf" >&2
  exit 1
fi

if [[ -z "${DJVUSED_BIN}" || ! -x "${DJVUSED_BIN}" ]]; then
  echo "Error: djvused binary not found. Install djvulibre or set DJVUSED_BIN=/path/to/djvused" >&2
  exit 1
fi

if ! command -v appimagetool >/dev/null 2>&1; then
  echo "Error: appimagetool not found in PATH." >&2
  exit 1
fi

cargo build --release

rm -rf "${APP_DIR}"
mkdir -p \
  "${APP_DIR}/usr/bin" \
  "${APP_DIR}/usr/lib" \
  "${APP_DIR}/usr/share/applications" \
  "${APP_DIR}/usr/share/icons/hicolor/256x256/apps"

cp "target/release/${BINARY_NAME}" "${APP_DIR}/usr/bin/${BINARY_NAME}"
chmod +x "${APP_DIR}/usr/bin/${BINARY_NAME}"

cp "${CPDF_BIN}" "${APP_DIR}/usr/bin/cpdf"
cp "${DJVUSED_BIN}" "${APP_DIR}/usr/bin/djvused"
chmod +x "${APP_DIR}/usr/bin/cpdf" "${APP_DIR}/usr/bin/djvused"

while IFS= read -r lib_path; do
  if [[ -n "${lib_path}" && -f "${lib_path}" ]]; then
    cp -L "${lib_path}" "${APP_DIR}/usr/lib/"
  fi
done < <(
  ldd "${DJVUSED_BIN}" \
    | awk '/=> \// { print $3 }' \
    | grep -Ev '/(libc\.so|libm\.so|libdl\.so|librt\.so|libpthread\.so|ld-linux|libstdc\+\+\.so|libgcc_s\.so)'
)

cat > "${APP_DIR}/${APP_NAME}.desktop" <<EOF
[Desktop Entry]
Type=Application
Name=PDF & DjVu Outliner
Exec=${BINARY_NAME}
Icon=${APP_NAME}
Categories=Utility;Office;
Terminal=false
EOF
cp "${APP_DIR}/${APP_NAME}.desktop" "${APP_DIR}/usr/share/applications/${APP_NAME}.desktop"

if [[ -f "${ICON_SRC}" ]]; then
  cp "${ICON_SRC}" "${APP_DIR}/${APP_NAME}.png"
  cp "${ICON_SRC}" "${APP_DIR}/usr/share/icons/hicolor/256x256/apps/${APP_NAME}.png"
else
  echo "Warning: Icon not found at ${ICON_SRC}; appimagetool requires an icon in AppDir." >&2
fi

cat > "${APP_DIR}/AppRun" <<EOF
#!/usr/bin/env bash
set -euo pipefail

HERE="\$(dirname "\$(readlink -f "\$0")")"
export PATH="\${HERE}/usr/bin:\${PATH}"
export LD_LIBRARY_PATH="\${HERE}/usr/lib:\${HERE}/usr/lib/x86_64-linux-gnu:\${LD_LIBRARY_PATH:-}"
export XDG_DATA_DIRS="\${HERE}/usr/share:\${XDG_DATA_DIRS:-/usr/local/share:/usr/share}"

exec "\${HERE}/usr/bin/${BINARY_NAME}" "\$@"
EOF
chmod +x "${APP_DIR}/AppRun"

ARCH=x86_64 appimagetool "${APP_DIR}" "PDF-DjVu-Outliner-x86_64.AppImage"
echo "Done: PDF-DjVu-Outliner-x86_64.AppImage"
