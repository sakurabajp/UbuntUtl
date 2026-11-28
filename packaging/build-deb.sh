#!/usr/bin/env bash
# UbuntUtl の .deb パッケージを作る。
#
#   packaging/build-deb.sh            → target/package/ubuntutl_<版>_<アーキテクチャ>.deb
#
# 依存ライブラリ(FFmpeg など)は dpkg-shlibdeps で、ビルドした Ubuntu のパッケージ名から決める。
# そのため、できた .deb はビルドしたのと同じ版の Ubuntu(例: 26.04)向け。
#
# 作成者の欄(名前とメールアドレス)は、次の順で決める:
#   1. 環境変数 DEB_MAINTAINER(例: DEB_MAINTAINER="名前 <mail@example.com>" packaging/build-deb.sh)
#   2. packaging/maintainer.txt の 1 行目(git には入れない。packaging/maintainer.txt.example を参照)
#   3. git の user.name / user.email
# ライセンスは Cargo.toml の [workspace.package] の license(例: license = "MIT")と、
# リポジトリ直下の LICENSE(または LICENSE.md / COPYING)の本文をパッケージに入れる。
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
cd "$ROOT"

workspace_field() {
    sed -n '/^\[workspace.package\]/,/^\[/{s/^'"$1"' *= *"\(.*\)"/\1/p}' Cargo.toml
}
VERSION="$(workspace_field version)"
LICENSE_NAME="$(workspace_field license)"
ARCH="$(dpkg --print-architecture)"
if [[ -n "${DEB_MAINTAINER:-}" ]]; then
    MAINTAINER="$DEB_MAINTAINER"
elif [[ -s packaging/maintainer.txt ]]; then
    MAINTAINER="$(head -n1 packaging/maintainer.txt)"
else
    MAINTAINER="$(git config user.name || echo UbuntUtl) <$(git config user.email || echo unknown@localhost)>"
fi
LICENSE_FILE=""
for f in LICENSE LICENSE.md LICENSE.txt COPYING; do
    if [[ -f "$f" ]]; then LICENSE_FILE="$f"; break; fi
done
NAME="ubuntutl_${VERSION}_${ARCH}"
OUT="$ROOT/target/package"
STAGE="$OUT/$NAME"

echo "== ビルド(release)"
cargo build --release -p ubuntutl

echo "== ファイルの配置"
rm -rf "$STAGE"
install -Dm755 target/release/ubuntutl "$STAGE/usr/bin/ubuntutl"
install -Dm644 packaging/linux/ubuntutl.desktop "$STAGE/usr/share/applications/ubuntutl.desktop"
install -Dm644 packaging/linux/ubuntutl-mime.xml "$STAGE/usr/share/mime/packages/ubuntutl.xml"
for png in packaging/icons/ubuntutl-*.png; do
    size="$(basename "$png" .png)"
    size="${size#ubuntutl-}"
    install -Dm644 "$png" "$STAGE/usr/share/icons/hicolor/${size}x${size}/apps/ubuntutl.png"
done
DOC="$STAGE/usr/share/doc/ubuntutl"
install -Dm644 README.md "$DOC/README.md"
install -Dm644 docs/DESIGN.md "$DOC/DESIGN.md"
{
    echo "Format: https://www.debian.org/doc/packaging-manuals/copyright-format/1.0/"
    echo "Upstream-Name: UbuntUtl"
    echo
    echo "Files: *"
    # 著作権者は LICENSE の「Copyright (c) 年 名前」の行から(無ければ作成者の名前)
    HOLDER=""
    if [[ -n "$LICENSE_FILE" ]]; then
        HOLDER="$(sed -n 's/^Copyright (c) *//p' "$LICENSE_FILE" | head -n1)"
    fi
    echo "Copyright: ${HOLDER:-$(date +%Y) ${MAINTAINER%% <*}}"
    echo "License: ${LICENSE_NAME:-(未定)}"
    if [[ -n "$LICENSE_FILE" ]]; then
        # 本文は 1 文字字下げし、空行は「 .」にする(Debian の copyright の書式)
        sed -e 's/^$/./' -e 's/^/ /' "$LICENSE_FILE"
    else
        echo " 配布の条件(ライセンス)はまだ決まっていません。"
    fi
} > "$DOC/copyright"
if [[ -n "$LICENSE_FILE" ]]; then
    install -Dm644 "$LICENSE_FILE" "$DOC/$(basename "$LICENSE_FILE")"
fi
# 本体に組み込んだライブラリの著作権表示とライセンス文(MIT などの条件で、配布物に含める必要がある)
python3 packaging/third_party_licenses.py "$DOC/THIRD-PARTY-LICENSES.txt"
echo
{
    echo
    echo "Files: (本体に組み込まれているライブラリ)"
    echo "Copyright: 各ライブラリの作者"
    echo "License: 各ライブラリのライセンス"
    echo " /usr/share/doc/ubuntutl/THIRD-PARTY-LICENSES.txt を参照してください。"
} >> "$DOC/copyright"
if [[ -z "$LICENSE_NAME" || -z "$LICENSE_FILE" ]]; then
    echo "注意: ライセンスが未設定です(Cargo.toml の license と LICENSE ファイル)"
fi
chmod 644 "$DOC"/*
echo "作成者: $MAINTAINER"

echo "== 依存パッケージの算出"
SHLIB_TMP="$(mktemp -d)"
trap 'rm -rf "$SHLIB_TMP"' EXIT
mkdir -p "$SHLIB_TMP/debian"
printf 'Source: ubuntutl\n\nPackage: ubuntutl\nArchitecture: any\n' > "$SHLIB_TMP/debian/control"
SHLIBS="$(cd "$SHLIB_TMP" && dpkg-shlibdeps -O "$STAGE/usr/bin/ubuntutl" 2>/dev/null | sed -n 's/^shlibs:Depends=//p')"
# wgpu は Vulkan のローダーを実行時に読み込むので、リンクには現れない
DEPENDS="${SHLIBS}, libvulkan1"

INSTALLED_SIZE="$(du -sk --exclude=DEBIAN "$STAGE" | cut -f1)"
mkdir -p "$STAGE/DEBIAN"
cat > "$STAGE/DEBIAN/control" <<EOF
Package: ubuntutl
Version: ${VERSION}
Architecture: ${ARCH}
Maintainer: ${MAINTAINER}
Installed-Size: ${INSTALLED_SIZE}
Depends: ${DEPENDS}
Recommends: fonts-noto-cjk, mesa-vulkan-drivers, xdg-desktop-portal-gnome | xdg-desktop-portal-gtk | xdg-desktop-portal-kde
Suggests: va-driver-all
Section: video
Priority: optional
Description: AviUtl 風のレイヤー型動画編集ソフト
 レイヤーを積み重ねて動画・画像・テキスト・音声を編集する動画編集ソフト。
 AviUtl の .exo / .exa の読み書き、AviUtl ExEdit2 の .aup2 の読み込みに対応。
 GPU(wgpu / Vulkan)で合成し、FFmpeg で読み込み・書き出しを行う。
EOF
(cd "$STAGE" && find usr -type f -print0 | sort -z | xargs -0 md5sum > DEBIAN/md5sums)

echo "== パッケージの作成"
dpkg-deb --root-owner-group -Zxz --build "$STAGE" "$OUT/$NAME.deb" >/dev/null
rm -rf "$STAGE"
echo "作成しました: $OUT/$NAME.deb"
echo "インストール: sudo apt install $OUT/$NAME.deb"
