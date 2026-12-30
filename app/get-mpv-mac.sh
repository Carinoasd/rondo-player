#!/bin/bash
# 下載 Apple 晶片用的 mpv，核對雜湊後放到 app/vendor/mac，供打包與測試使用。執行檔不進版控。
# 打包後在 Rondo.app/Contents/MacOS/mpv/mpv，程式庫在它旁邊的 lib/（mpv 用 @executable_path/lib 找）。
# 來源是 mpv 官方發布頁的檔案；它要 macOS 15 以上，而且沒有 sofalizer（不能加入 SOFA 檔，其他濾鏡都有）。
set -euo pipefail
version=0.42.0
url="https://github.com/mpv-player/mpv/releases/download/v$version/mpv-v$version-macos-15-arm.zip"
sha=be1b8d2445e6880860869c080b8710dee189721f1fa4689840db6a2c10d7be69
ffmpeg=baa68e68b3 # 內含的 FFmpeg 是這個提交，從 libavutil 的版本字串 N-128420-gbaa68e68b3 查到

here=$(cd "$(dirname "$0")" && pwd)
out="$here/vendor/mac"
file="${1:-$here/vendor/download}/mpv-$version-macos-15-arm.zip"
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
fail() { echo "$1" >&2; exit 1; }

mkdir -p "$(dirname "$file")"
[ -f "$file" ] || curl -sSfL --retry 5 --retry-all-errors -o "$file" "$url" || { rm -f "$file"; fail '下載 mpv 失敗'; }
got=$( (shasum -a 256 "$file" 2>/dev/null || sha256sum "$file") | cut -d' ' -f1)
[ "$got" = "$sha" ] || { rm -f "$file"; fail "mpv 的雜湊不符：$got"; }

# zip 裡面是 mpv.tar.gz，再裡面是 mpv.app。只拿主程式與程式庫：MoltenVK 只有畫面用得到，
# 而 Contents/MacOS 裡只能有簽過章的程式，多一個別的檔案整個 .app 就簽不起來
unzip -q "$file" -d "$work"
tar -xzf "$work/mpv.tar.gz" -C "$work"
app="$work/mpv.app/Contents/MacOS"
rm -rf "$out/mpv" "$out/licenses/mpv"
mkdir -p "$out/mpv/lib" "$out/licenses/mpv"
cp "$app/mpv" "$out/mpv/"
cp "$app"/lib/*.dylib "$out/mpv/lib/"
chmod 755 "$out/mpv/mpv" "$out/mpv/lib/"*
file "$out/mpv/mpv" | grep -q 'Mach-O 64-bit.*arm64' || fail 'mpv 不是 Apple 晶片的版本'

if [ "$(uname)" = Darwin ]; then
  xattr -cr "$out/mpv"
  # 還連著 Homebrew 的話，在別人的 Mac 上打不開
  for f in "$out/mpv/mpv" "$out/mpv/lib/"*.dylib; do
    if otool -L "$f" | tail -n +2 | grep -E '/opt/|/usr/local/|@rpath/'; then fail "$f 連到 .app 以外的程式庫"; fi
  done
  # 由裡往外簽：程式庫 → mpv；外面的 Rondo.app 由 Tauri 最後簽
  codesign --force --sign - "$out/mpv/lib/"*.dylib
  codesign --force --sign - --identifier rondo.player.mpv "$out/mpv/mpv"
  codesign --verify --strict "$out/mpv/lib/"*.dylib "$out/mpv/mpv"
  says=$("$out/mpv/mpv" --no-config --version) || fail '打不開 mpv'
  [[ $says == *"mpv v$version"* ]] || fail "mpv 的版本不對：$says"
fi

cp "$here"/licenses/mpv/{Copyright,GPL-2.0,GPL-3.0,LGPL-2.1}.txt "$out/licenses/mpv/"
cat > "$out/licenses/mpv/README.txt" <<EOF
mpv ${version}（Apple 晶片）

Rondo 用這個獨立的程式播放音樂，沒有修改程式碼，只重新簽章。
mpv 連同內含的 FFmpeg 等函式庫，整體以 GNU General Public License 第 3 版授權，條文在同一個資料夾：
GPL-2.0.txt、GPL-3.0.txt、LGPL-2.1.txt；版權說明在 Copyright.txt。
你可以自由使用、研究、修改與散布它，也可以用自己的 mpv 取代：設定環境變數 RONDO_MPV。

執行檔：mpv 官方發布頁
  $url
原始碼：
  mpv     https://github.com/mpv-player/mpv/tree/v$version
  FFmpeg  https://git.ffmpeg.org/ffmpeg.git  （${ffmpeg}）
  其他函式庫與建置方式  https://github.com/Homebrew/homebrew-core （2026-11-05 當時的版本）
EOF
echo "mpv 已就緒：$out/mpv/mpv"
