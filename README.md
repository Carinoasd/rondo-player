# Rondo

給自己硬碟裡的音樂用的播放器。重點是**每個人名都點得進去**：演出、作曲、作詞、編曲、聲優、角色，點了就看得到這個人的所有作品。特別為動畫、遊戲音樂整理過。

*A local music player where every credited name is a link: performers, composers, lyricists, arrangers, voice actors and characters. Built with Rust, Tauri and mpv. UI in Traditional Chinese, Simplified Chinese, Japanese and English.*

![首頁，書架外觀](docs/images/home-shelf.jpg)
![首頁，夜場外觀](docs/images/home-night.jpg)

（畫面裡的專輯、歌名與人名是程式隨機產生的示範資料，封面也是自製的。）

## 做得到的
- **本機音樂庫**：讀 FLAC、WAV、AIFF、MP3、M4A、Ogg、Opus、APE、WavPack、DSD、TAK、TTA、WMA、Musepack、MKA，整軌加 CUE，以及 SACD 的 ISO。檔案有變動會自己更新
- **音樂檔只讀不寫**：最愛、次數、更正都存在 Rondo 自己的資料庫，每天自動備份
- **人物、作品、角色與聲優頁**，多片套裝排成一張，同一張專輯的不同版本歸在一起
- **專輯頁**：書架外觀在電腦上一首一行，歌名不會被切掉；點歌名打開歌手、作曲和動畫，每個都點得進去。可以寫筆記，資料夾裡有掃圖就能一頁一頁翻
- **這首歌的其他版本**：你有的伴奏、現場、TV size，還有別人唱的同一首。沒把握的不列，所以會漏
- **線上資料**：簡介、照片、封面、歌詞、作詞作曲，只填空白的地方；認不出來就留白。可以整個關掉
- **電台、每日推薦、智慧清單、聽歌統計**，用一句話找歌（例如「麻枝准 2000年代 片尾曲」）
- **還缺的歌**：一部動畫的片頭、片尾、插入歌，哪些有、哪些沒有
- **播放**：無縫接歌、WASAPI 獨占、等化器、音量平衡、訊號路徑。音樂資料夾斷線時停在原位，連回來接著播
- **手機**：用瀏覽器遙控，或在手機上播放、先下載再離線聽，每日推薦可以自動下載
- **好玩的**：前奏猜謎、兩首歌之間的接龍、那一季的動畫歌、讓客人掃 QR code 點歌、早上自動放歌、貼在 CD 盒上的 QR code 貼紙
- **從 Roon 匯入**播放清單；播到支援 OpenHome 的網路播放機

## 還沒有的
- **還沒有可以下載的安裝檔**，要自己編譯。Windows 是主要平台；Mac 版只在 Linux 上檢查過程式，還沒有在真的 Mac 上編譯或打開過
- 沒有接串流音樂服務（Spotify、TIDAL、Qobuz……）
- 網路播放機、SACD ISO 目前只用模擬的裝置與自製的測試檔測過；音樂資料夾斷線也是模擬的

## 自己編譯（Windows）
需要 [Rust](https://rustup.rs/)、[Node.js](https://nodejs.org/)、[7-Zip](https://www.7-zip.org/)、Python 3 與 PowerShell 7。

```powershell
./app/get-mpv.ps1                          # 下載 mpv，核對雜湊
python app/get-licenses.py                 # 收集套件的授權條文，安裝檔會附上
cargo build --locked --release -p rondo-core
cd app
npx --yes @tauri-apps/cli@2.13.1 build --config installer.json
```

安裝檔會在 `target\release\bundle\nsis`。測試的跑法與程式結構見 [docs/DEVELOP.md](docs/DEVELOP.md)。

**把編好的安裝檔交給別人之前**，請先讀 [app/licenses/THIRD-PARTY.md](app/licenses/THIRD-PARTY.md)：裡面附的 mpv 是 GPL 第 3 版，要同時提供對應的原始碼。

## 線上資料
打開「線上資料」後，Rondo 會用作品、人物、專輯與歌曲的名稱去查 MusicBrainz、Cover Art Archive、Wikidata、Wikipedia、Wikimedia Commons、AniList、LRCLIB 與 Bangumi。不會送出檔案路徑。

這些資料不屬於 Rondo，也不在 Rondo 的授權範圍內，各有自己的規定。拿 Rondo 去做收費的東西之前，請自己確認：MusicBrainz 的網路服務、AniList 與 Bangumi 對商業使用都另有限制。

## 回報問題
歡迎開 issue，中文、日文、英文都可以。程式裡的「設定 → 系統 → 問題報告」可以存一份不含歌名與路徑的紀錄，貼上來之前請自己再看一遍。

也歡迎送 pull request，要不要合併由作者決定。送來的修改同樣以 GPL-3.0 授權。

## 授權
Copyright (C) 2026 Carinoasd

Rondo 以 [GNU General Public License 第 3 版](LICENSE)（GPL-3.0-only）授權：可以使用、研究、修改與散布，散布修改過的版本時要用同樣的條款公開原始碼。沒有任何擔保。

內附的別人的東西見 [app/licenses/THIRD-PARTY.md](app/licenses/THIRD-PARTY.md)，測試資料的來源見 [docs/TEST-DATA.md](docs/TEST-DATA.md)。

Roon、LUMIN 等名稱屬於各自的公司，Rondo 和它們沒有關係。
