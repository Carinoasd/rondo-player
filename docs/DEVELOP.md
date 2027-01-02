# 開發說明

## 執行
- 程式裝在 `C:\Rondo`，資料在 `%LOCALAPPDATA%\Rondo`（資料庫、封面、`rondo.log`），可用環境變數 `RONDO_DATA` 或 `--data` 改
- 關掉視窗後會繼續播，再開一次會叫回視窗；沒在播放時，兩分鐘後自動結束
- 參數：`--offline`（完全不連外部網站）、`--port`、`--no-window`、`--keep`（不自動結束）、`--null-audio`（不出聲，測試用）、`--quit`（請執行中的 Rondo 存檔結束）

## 測試
- Rust：`cargo test -p rondo-core`。播放測試需要 mpv 0.38 以上和 ffmpeg，沒有就略過；設 `RONDO_REQUIRE=1` 改為失敗。mpv 的位置用 `RONDO_MPV` 指定
- Python 版與兩版對照：`pip install -r requirements.txt pytest`，再執行 `python -m pytest -q tests`（`test_compat.py` 需要先編譯好 `rondo-tool`）
- 演算法評測：`cargo run --release -p rondo-core --example eval -- <search|radio|feedback|daily|same|sound>`，加 `--final` 用保留資料。保留資料只在最後檢查時跑，不要照它調整
- 五萬首虛構音樂庫：`python tests/demo.py <rondo-tool> <資料夾>`；自動更新：`python tests/bench_watch.py <rondo-tool> <暫存資料夾>`
- 長時間實測：`python tests/soak.py <rondo-tool> --minutes 180`
- 在 Linux 上也能檢查 Windows 版：裝 `mingw-w64`，再執行 `cargo clippy --workspace --target x86_64-pc-windows-gnu`
- GitHub Actions 在 PR 和手動觸發時執行；只改 `.md` 不會跑。元件弱點（`security.yml`）另外每週檢查一次

## 結構
- `core/`：Rust 核心
  - 音樂庫：`tags/` 讀標籤　`names.rs` 人名拆解　`library.rs` 資料庫　`index.rs` 索引　`sync.rs` 掃描與局部更新　`watch.rs` 監看　`discs.rs` 多片套裝　`editions.rs` 專輯版本　`versions.rs` 歌的其他版本　`cue.rs` 整軌　`sacd/` SACD
  - 找歌與推薦：`search.rs` 搜尋　`say.rs` 一句話找歌　`romaji.rs` 讀音　`radio.rs` 電台　`daily.rs` 每日推薦　`works.rs` 作品　`season.rs` 那一季的歌　`chain.rs` 接龍　`quiz.rs` 前奏猜謎
  - 外部資料 `ext/`：`net.rs` 連線與頻率　`fetch.rs`、`bulk.rs` 抓取　`judge.rs` 比對　`bangumi.rs`、`offline.rs`、`cast.rs`、`songs.rs`、`credit.rs`、`missing.rs`
  - 播放：`player.rs` 控制 mpv　`eq.rs`、`loudness.rs`、`signal.rs`　`feed.rs`、`far.rs` 播到網路播放機　`alarm.rs` 早上放歌
  - 使用者的資料：`edit.rs` 更正　`tidy.rs` 整理　`playlist.rs` 清單　`import.rs` 匯入　`sticker.rs` 貼紙　`scans.rs` 掃圖　`backup.rs`、`backup/` 備份與修復
  - `server.rs` 網頁與 API　`bin/rondo-tool.rs` 指令列工具
- `lumin/`：找網路播放機、說 OpenHome。`check/`：在 Mac 上檢查真的 LUMIN 播放機的小工具
- `app/`：Tauri 視窗、安裝檔設定、mpv 下載與授權文字
- `web/`：介面，沒有建置步驟，編譯時內嵌進執行檔
- `rondo/`：最早的 Python 版，用來和 Rust 版對照結果

## 不能破壞的規則
- **音檔只讀不寫。**
- 原始標籤存在 `files` 表，其餘的表都由它推導；改了規則只要重建索引。
- **線上資料寧可留白，不要配錯**：只填空白的，除了名字還要有佐證；使用者選過的，自動更新不會蓋掉。
- **檔案內容不可信**：檔案自報的長度先跟剩餘大小比對；mpv 用 `SAFE_OPEN` 只接受音檔格式與本機檔案，不然偽裝成 `.flac` 的播放清單會讓它連網。
- 伺服器預設只聽 127.0.0.1，並檢查 Host 與 Origin；手機要先配對。
- 送到外部網站的內容不能有檔案路徑，測試會檢查。
- 資料表只加新的，不改也不刪現有的，舊版才退得回去。

各功能的細節：[音檔格式](FORMATS.md)、[SACD](SACD-ISO.md)、[一句話找歌](SAY-AND-PLAY.md)、[還缺的歌](MISSING-SONGS.md)、[其他版本](OTHER-VERSIONS.md)、[介面語言](I18N.md)、[Mac](MAC.md)。
