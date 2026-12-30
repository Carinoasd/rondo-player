# 安裝檔內附的別人的東西

2026-12-23 查核。「要做什麼」寫的是把安裝檔交給別人（包括只給一個人）時的義務。這不是法律意見；不確定的都標了出來。
Rust 套件的授權另外處理，不在這裡。介面沒有用任何 JavaScript 套件或字型檔。

| 元件 | 版本 | 授權 | 要做什麼 |
|---|---|---|---|
| mpv.exe（內含 FFmpeg、OpenSSL 等） | 0.41.0，shinchiro 的 Windows 版 | 整體當作 GPL 第 3 版 | 附授權全文與版權說明；**同時提供對應原始碼** |
| NSIS 安裝與移除程式 | 3.x，由 Tauri 下載 | zlib／libpng；bzip2；LZMA 部分是 CPL 1.0，附連結例外 | 附授權（`nsis/COPYING.txt`） |
| nsis_tauri_utils | 0.6.1 | MIT 或 Apache-2.0 | 附授權（`nsis/nsis_tauri_utils-MIT.txt`） |
| 簡體轉繁體的對照表（編進執行檔） | OpenCC 1.4.2，五個檔案都沒有改過 | Apache-2.0 | 附授權（`opencc/LICENSE.txt`） |
| 安裝檔範本 `installer.nsi` | Tauri CLI 2.13.1 | MIT 或 Apache-2.0 | 標明出處（檔案開頭已寫） |
| WebView2 | 不內附 | 微軟 | 沒有的電腦由安裝檔向微軟下載 |

## mpv 為什麼當作 GPL 第 3 版
- mpv 預設是 GPL 第 2 版或更新版（<https://github.com/mpv-player/mpv/blob/v0.41.0/Copyright>）。
- 這個版本的 FFmpeg 用 `--enable-gpl --enable-version3`，並連結 OpenSSL 3（Apache-2.0）。Apache-2.0 和 GPL 第 3 版相容，和第 2 版不相容（<https://www.gnu.org/licenses/license-list.html#apache2>），所以整體只能用第 3 版。
- 沒有查到 `--enable-nonfree`；有的話就完全不能散布。

## 對應原始碼要怎麼提供
- 用網路散布執行檔時，要讓人從同樣好找的地方拿到對應的原始碼，可以放在別的伺服器，但自己要確保一直拿得到（GPL 第 3 版 6(d)，<https://www.gnu.org/licenses/gpl-3.0.html#section6>）。
- 沒有改過也一樣要提供（<https://www.gnu.org/licenses/gpl-faq.html#UnchangedJustBinary>），只叫人自己去上游找不算數（<https://www.gnu.org/licenses/gpl-faq.html#AnonFTPAndSendSources>）。
- 「對應」包括建置用的腳本，以及連結進去的函式庫的那個版本。
- 所以**第一次發布之前**，要在同一個 release 放上原始碼壓縮檔，見下面的缺口。

已經知道的來源：

| 部分 | 位置 |
|---|---|
| mpv | commit `41f6a645068483470267271e1d09966ca3b9f413`（v0.41.0） |
| FFmpeg | commit `abb15241388c18d1d2587dd8eb06f5eb50e2ff6a` |
| 建置腳本 | shinchiro/mpv-winbuild-cmake，推定是 `e2ec92ff3d62d5a478eb4ce8e89c5bd8cbef3247` |

**缺口**：建置腳本對多數函式庫是抓當天最新的程式碼，執行檔裡查不到確切是哪一個 commit。沿用現成的執行檔，就拿不出能證明完全對應的原始碼。

做法，依建議順序：
1. 用同一套腳本自己編一份 mpv，把當時下載的原始碼一起打包。公開發布應該用這個。
2. 沿用現成的執行檔，依建置日期盡力重建原始碼包，並寫明哪些版本是推定的。風險比較高。
3. 用 MSYS2 的 mpv 套件，它每個版本都有對應的原始碼包。
4. 編成 LGPL 版。功能會少，mpv 說明那個選項本身不保證授權就會變成 LGPL。

## Rondo 自己的授權
Rondo 用具名管線和獨立的 mpv.exe 溝通，沒有連結它的程式碼。GPL 的說明把用管線、socket 溝通的兩個程式通常視為各自獨立（<https://www.gnu.org/licenses/gpl-faq.html#MereAggregation>），所以 Rondo 不必因此改用 GPL。

## 不確定的
- 是否各自獨立，GPL 的說明寫明最後由法官判斷。
- FFmpeg 的建置選項是從建置腳本推定的，沒有從執行檔本身證實。
- zimg、mujs 等函式庫的版本。
- 影音編碼的專利依國家而定，GPL 不處理這件事。只聽 FLAC、DSD 的話影響不大。
- mpv 內含播放 DVD 的函式庫時，有些國家對解密另有規定；Rondo 不用這個功能。
- `rondo-tool.exe` 若需要 `VCRUNTIME140.dll`，沒有裝過的電腦會開不起來。安裝檔沒有附這個檔案，所以目前沒有散布義務。
