# Mac 版

只管 Apple 晶片（M1 以後），要 macOS 15 以上（附的 mpv 只支援到這裡）。**到現在為止沒有在任何 Mac 上編譯或打開過**，下面寫「通過」的都是在 Linux 上檢查。
第一版沒有自動更新、沒有 Apple 的付費簽章。

## 現在有什麼

| 功能 | 做法 | 在哪裡 |
|---|---|---|
| 選資料夾、選備份、另存 | 系統的選擇視窗 | `app/src/main.rs` 的 `Desk` |
| 開啟檔案位置 | `open -R` | 同上 |
| 上方選單列的圖示 | 按下去就是選單，第一項「打開 Rondo」；單色圖示跟著深淺色 | `tray()` |
| 程式選單 | 有「編輯」，⌘C、⌘V 才有用；⌘Q 會先存檔 | `app/src/mac.rs` |
| 從 Dock 結束、登出、關機 | 最多等 12 秒讓資料存好；系統只送訊號來的也會存 | `mac::last_call`、`mac::obey` |
| 媒體鍵、控制中心 | 系統的「正在播放」，有封面、進度、可以拉 | `mac::Media` |
| 不讓電腦睡眠 | 系統附的 `caffeinate`；Rondo 當掉它也會放開 | `core/src/power.rs` |
| 開機啟動 | `~/Library/LaunchAgents/rondo.player.plist`，系統設定的「登入項目」看得到、關得掉 | 同上 |
| 留意檔案變動 | FSEvents，沒有變動時不讀磁碟 | `core/src/watch.rs` |
| 資料 | `~/Library/Application Support/Rondo` | `mac::data` |
| 找 mpv | `RONDO_MPV` → 附在 `Rondo.app/Contents/MacOS/mpv/mpv` 的 → Homebrew → `mpv.app` | `mac::point_to_mpv` |
| 網路資料夾 | 先在 Finder 連上，再選 `/Volumes` 裡的；打 `smb://` 會說要這樣做 | `core/src/share.rs` |
| 沒有權限的資料夾 | 說明要到系統設定的哪裡打開 | 同上 |
| 區域網路、桌面、文件、外接磁碟的詢問文字 | `app/Info.plist` | |
| 打包 | `app/tauri.macos.conf.json`、`app/icons/mac/`、`app/get-mpv-mac.sh` | |

選過的做法：
- 開機啟動用 LaunchAgent，不用系統較新的 `SMAppService`：那個對沒有付費簽章的程式靠不住。還在下載來的磁碟映像檔裡打開時不給登記，會說先拖到「應用程式」，已經登記的也不會被蓋掉。
- 防睡眠用系統的程式，不直接呼叫系統函式：少一段沒有 Mac 就驗不了的程式。
- 不用 Tauri 預設的選單，它的「結束」會直接結束，來不及存檔。
- 從登入啟動的（沒有視窗）不出現在 Dock；打開視窗才有，之後一直有。啟動的那一瞬間可能會閃一下。
- 改選單一律交給主執行緒、不等它做完：結束時主執行緒停著等存檔，互相等就存不了。
- 播放、介面等其他檔案的 Mac 修正（選得到輸出裝置、Rondo 當掉時 mpv 跟著結束、Mac 的說明文字）和這份文件在同一支。

## 在 Linux 上怎麼檢查
SQLite 等 C 程式用 [Zig](https://ziglang.org) 編：它自己帶著公開授權的 macOS 標頭，不需要也沒有用到 Apple 的 SDK。只能檢查到型別，不能連結，所以做不出可以執行的檔案。
```bash
python3 -m venv z && z/bin/pip install ziglang && rustup target add aarch64-apple-darwin
```
做兩個小程式 `cc`、`ar`，內容是呼叫 `zig cc -target aarch64-macos.11.0`（要拿掉 cc-rs 給的 `--target=…`、`-arch …`、`-isysroot …`、`-mmacosx-version-min=…`）和 `zig ar`，再：
```bash
export CC_aarch64_apple_darwin=/…/cc AR_aarch64_apple_darwin=/…/ar SDKROOT=/tmp
cargo clippy --locked -p rondo-core -p rondo --all-targets --target aarch64-apple-darwin -- -D warnings
```

## 第一次在 GitHub 編譯

1. 把 `docs/mac-build.yml.txt` 複製成 `.github/workflows/mac-build.yml`。手動的按鈕要等它在預設分支上才會出現。
2. 第一次先不勾測試，只看編不編得過、打不打得開（最便宜）。最可能先壞的地方，照順序：
   - 連結：少了哪個 framework 會在這裡才知道。
   - `get-mpv-mac.sh`：簽章那一段只在 Mac 上跑，還沒跑過。
   - Tauri 打包：`bundle.macOS.files` 放 mpv、整個 `.app` 的驗簽。
   - 打開 dmg 試開那一步。
3. 過了再勾測試跑一次。
4. 下載 `Rondo-Mac`，照下面的清單在真的 Mac 上看。

### 第一次打開
1. 打開 dmg，把 Rondo 拖到「應用程式」，退出 dmg。
2. 打開 Rondo，看到無法驗證的警告按「完成」，**不要按「丟到垃圾桶」**。
3. 「系統設定」→「隱私權與安全性」→ 捲到「安全性」，在 Rondo 那一行按「強制打開」（大約一小時內有效，不見了就重做第 2 步），再輸入 Mac 的密碼。
4. 問區域網路或資料夾時按「允許」。

說「已損毀」而且沒有「強制打開」的，是簽章壞了，要重做安裝檔。

## 只有真的 Mac 測得到
照重要順序：
1. 打得開、有視窗、有聲音。選 USB DAC：共用、獨占各播 44.1 和 96 kHz，用「音訊 MIDI 設定」看取樣率有沒有跟著換。
2. **媒體鍵與控制中心只有一個 Rondo。** mpv 自己也會寫系統的「正在播放」，沒有參數可以關；不知道會不會搶走。播歌時看一次，音量平衡在背景分析時再看一次。會搶的話要自己編 mpv（見下面）。
3. ⌘Q、從 Dock 結束、播放中登出：重開後佇列與位置都在，也沒有留下 mpv（`pgrep mpv`）。
4. 選資料夾、選備份、匯出、開啟檔案位置：視窗有出現在最前面。
5. 音樂放在「文件」、外接磁碟、網路磁碟：第一次會問；按「不允許」時的說明看得懂，打開後能用。
6. 監看：加歌、改名、刪掉、把整個資料夾改名、拔掉外接磁碟再接回、網路磁碟斷線再接回。拔掉時歌不能被當成刪除。磁碟閒著時不讀（活動監視器）。
7. 開機啟動：打開後登出再登入，Dock 沒有圖示、選單列有；在「登入項目」關掉後 Rondo 的設定頁仍顯示開著（只看得到檔案在不在）。
8. 不讓電腦睡眠：打開後看 `pmset -g assertions`，關掉或結束 Rondo 後消失。
9. 視窗關掉播十分鐘，手機照樣連得上，睡眠定時準時。
10. 播到 LUMIN：先按「不允許」區域網路看說明，再打開。
11. 選單列圖示在深色、淺色都看得清楚；⌘C、⌘V 在輸入框有用；換語言後選單跟著換。

12. `kill -9` Rondo，mpv 要跟著結束。名稱很長的 USB DAC 用獨占打得開，暫停 10 秒會放開，再按播放會拿回來。
13. 整顆外接碟當音樂資料夾：沒有多出 `._` 開頭的歌，也不說讀不到。
14. 注音或日文選字時按 Return 不會直接執行搜尋的第一項；拖歌不會選到字；多選時 ⌘A 全選；匯出清單後 Finder 會指出檔案。
15. 說明裡寫的系統設定名稱（防火牆、允許傳入連線、區域網路、檔案與檔案夾）和真的畫面一樣，四種語言都看。

## 還不行的
- **不能加入 SOFA 檔**：附的 mpv 沒有 `sofalizer`，會說「這個版本的 mpv 不能讀 SOFA 檔」。已經從備份帶過來的照樣能用。
- **Windows 的備份還不能搬到 Mac**：路徑寫法不同（`D:\…`），還原後音樂庫是空的，最愛與清單也接不回來。Windows 上的資料不受影響。
- 全域快速鍵只有 Windows 有。媒體鍵會不會被 mpv 搶走，要真機才知道。
- 沒有付費簽章時每次編出來的簽章都不同，換新版後資料夾與區域網路的權限可能要重新允許。
- 不要把 `/Volumes` 本身設成音樂資料夾：拔掉其中一顆磁碟，那顆上面的歌可能被當成刪除（少量時不會先問；一年內接回來會還原）。選磁碟裡的資料夾就沒有這個問題。
- 網路資料夾上，別台電腦改的檔案系統不會通知，要等開啟時或每天的檢查。

## 附的 mpv
mpv 官方 0.42.0 的 `macos-15-arm`，雜湊寫在 `app/get-mpv-mac.sh`。查過四個現成的來源都沒有 `sofalizer`。
**給別人之前，應該自己編一份只有聲音的**：能支援 macOS 11、有 `sofalizer`、小很多、不會自己登記「正在播放」，也拿得出完整對應的原始碼。現在這份的缺口：一百多個附帶程式庫的授權條文沒有逐一收集；裡面有 `libdvdcss`，有些國家對散布它有爭議。`objc2` 等套件發行時沒附條文，`app/get-licenses.py` 裡的版權行是照套件的作者欄寫的，公開前要和它們的原始碼庫核對。

