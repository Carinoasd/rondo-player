#!/bin/bash
# Rondo 小檢查 / Rondo check：雙擊就會打開。
#
# 用「終端機」開而不是做成 App：macOS 15 起，App 要另外按「允許」才連得到家裡的網路，
# 終端機裡的程式不用（Apple TN3179），少一個會按錯的視窗。
cd "$(dirname "$0")" || exit 1
if [ "$(sysctl -n hw.optional.arm64 2>/dev/null)" != 1 ]; then
    echo "這個小檢查只能在 Apple 晶片（M1 以後）的 Mac 上跑。需要別種的話，請到 GitHub 開 issue。"
    echo "This check needs a Mac with Apple silicon (M1 or later). If you need another kind, please open an issue on GitHub."
    exit 1
fi
# 能跑到這裡，表示你已經在「隱私權與安全性」按過「強制打開」。旁邊的 rondo-check 是同一個下載來的，
# 不拿掉下載記號的話 macOS 會再擋一次。只動這一個檔案
xattr -d com.apple.quarantine ./rondo-check 2>/dev/null
chmod +x ./rondo-check
exec ./rondo-check
