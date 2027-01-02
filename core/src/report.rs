//! 問題報告：使用者按了才產生，先看完整內容，再決定要不要存成檔案。不會上傳。
//!
//! 個資用允許清單擋：記錄裡只有下面列出的固定字句留得下來，其餘一律是「（略）」，
//! 所以別處新增的訊息不必先登記，沒列到的只是看不出內容。最後再把整份過濾一次當第二道。
use crate::checkup::{self, Facts};
use crate::db::lock;
use crate::library as lib;
use crate::server::{bad, error, internal, not_found, ok, App, Ctx, Reply};
use axum::body::Bytes;
use axum::extract::{Query, State};
use axum::http::StatusCode;
use axum::routing::get;
use axum::Router;
use regex::Regex;
use rusqlite::Connection;
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashMap, VecDeque};
use std::io::{ErrorKind, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::{LazyLock, Mutex, OnceLock};
use std::time::Duration;

pub fn routes() -> Router<Ctx> {
    Router::new().route("/api/report", get(show).post(save))
}

const CUT: &str = "（略）";
/// 記錄檔最多看最後這麼多
const LINES: usize = 200;
const TAIL: u64 = 256 << 10;

/// 更新功能要放進報告的內容，一行一項；每行仍會經過 `scrub`。
fn update_lines(app: &App) -> Vec<String> {
    app.up_report()
}

// ---------- 執行中的紀錄 ----------

/// 最近幾次的時間（毫秒），以及總次數與最久的一次。
#[derive(Default)]
struct Times {
    count: u64,
    max: f32,
    last: VecDeque<f32>,
}

/// 只放在記憶體，關掉就沒有了。
#[derive(Default)]
pub struct Record {
    startup: OnceLock<Duration>,
    scan: Mutex<Option<(Duration, Value)>>,
    routes: Mutex<BTreeMap<String, Times>>,
    /// 在網路播放機上算過播放次數的時間
    heard: Mutex<Vec<f64>>,
    /// 播放機的廠牌與型號、韌體，問到過就記著
    model: Mutex<Option<(String, Option<String>)>>,
    /// 給使用者看過的內容與檔名；存檔時存的就是這一份
    shown: Mutex<VecDeque<(u64, String, &'static str)>>,
}

impl Record {
    pub fn started(&self, took: Duration) {
        let _ = self.startup.set(took);
    }

    pub fn scanned(&self, took: Duration, state: Value) {
        *lock(&self.scan) = Some((took, state));
    }

    /// 在網路播放機上播了一首。
    pub fn heard(&self) {
        checkup::heard(&mut lock(&self.heard));
    }

    /// `route` 是路由的樣板（`/api/albums/{id}`），不是實際的網址。
    pub fn timed(&self, route: &str, took: Duration) {
        let ms = took.as_secs_f32() * 1000.0;
        let mut all = lock(&self.routes);
        if !all.contains_key(route) {
            all.insert(route.to_string(), Times::default());
        }
        let Some(t) = all.get_mut(route) else { return };
        (t.count, t.max) = (t.count + 1, t.max.max(ms));
        if t.last.len() == 64 {
            t.last.pop_front();
        }
        t.last.push_back(ms);
    }

    fn times(&self) -> Vec<String> {
        lock(&self.routes).iter().map(|(route, t)| {
            let mut last: Vec<f32> = t.last.iter().copied().collect();
            last.sort_by(f32::total_cmp);
            format!("{:>7} {:>9.1} {:>9.1}  {route}", t.count, last[last.len() / 2], t.max)
        }).collect()
    }
}

// ---------- 記錄檔 ----------

/// 程式自己寫的固定字句。訊息常是一層包一層，所以會從開頭一段一段比對。
const KNOWN: &[&str] = &[
    "手機遙控無法開啟：", "手機遙控中斷：", "給播放機的連接埠開不起來：", "已備份舊的音樂庫：", "音樂庫的檔案不見了，留著這份備份：", "無法保留這份備份：", "沒有記下備份的情形：", "拿掉讀不懂的資料列：", "備份音樂庫失敗，下次再試：", "重建索引失敗，下次再試：", "無法開啟音樂庫：", "電台補歌失敗：", "電台選歌失敗：",
    "掃描失敗：", "掃描中斷：", "預載下一首失敗：", "查不到要播的歌：", "等化器無法套用：", "SOFA 檔無法使用：", "外部資料的清單讀不到：", "連不上外部網站：", "連不上：", "回應不能用：", "外部資料庫無法開啟：", "寫入資料庫失敗：",
    "無法啟動：", "無法啟動 mpv：", "無法開啟視窗：", "無法建立資料夾", "無法產生亂數：", "無法儲存問題報告：", "不認得的參數：", "找不到資料夾：", "沒有權限使用：", "磁碟已滿：", "磁碟是唯讀的：", "這裡有同名的檔案，不是資料夾：", "無法使用",
    "輸出裝置無法使用", "檔案讀不到", "不支援這種檔案", "檔案裡沒有聲音", "備份失敗，沒有更改：",
    "檢查更新失敗：", "更新失敗：", "更新沒做完，也接不下去：", "更新：", "更新資訊的版本不正確", "更新檔的來源不符", "簽章不正確：", "簽章不符", "簽章沒有寫版本", "公鑰不正確：", "存不下更新檔：", "找不到安裝檔：", "找不到現在的程式",
    "備份資料失敗：", "備份程式失敗：", "備份讀不回來：", "安裝檔無法執行：", "安裝太久沒有完成", "新版無法啟動：", "新版無法啟動", "新版一直沒有開好", "更新中斷", "換回舊版失敗：", "已經有一個在更新", "沒有更新要做", "Rondo 沒有關閉",
    "這份資料是較新版的 Rondo 建立的，請更新 Rondo 後再開啟", "資料庫已關閉", "離線", "對方忙線", "沒有資料", "已停止", "已結束", "回應太大", "不在白名單的網址", "無法連上 mpv", "mpv 未執行", "mpv 已結束", "播放核心沒有回應", "找不到這首歌",
    "mpv 版本太舊，需要 0.38 以上", "找不到 mpv，請重新安裝，或設定環境變數 RONDO_MPV", "沒有這個輸出裝置", "沒有可用的連接埠", "找不到使用者的資料夾",
    // 播放、整軌、每日推薦
    "播放停住了，重開輸出裝置", "播放一直停住，重開播放核心", "安排下一首失敗：", "睡眠定時：", "早上放歌：", "沒有歌可以放", "暫停時放不開輸出裝置：", "無法開啟：", "全域快速鍵無法使用：", "無法開啟迷你播放器：", "等化器：",
    "沒有修復，資料維持原樣：", "資料庫已損壞，下次開啟時會自動修復", "首頁失敗：", "整理作品失敗：", "建立搜尋索引失敗：", "每日推薦失敗：", "讀音沒有讀完，下次再補：", "讀取 CUE 失敗：", "補上以前讀不到的標籤：",
    // 備份與還原
    "已備份：", "自動備份沒有完成，稍後再試：", "備份寫入失敗：", "備份寫入後讀回來不一樣，磁碟可能有問題", "備份檢查失敗，請再試一次", "無法備份外部資料：", "無法刪除舊的備份：", "無法刪除待還原的檔案", "升級前沒有備份到外部資料：",
    "第二個位置寫入失敗：", "第二個位置寫入後讀回來不一樣，磁碟可能有問題", "找不到第二個備份位置", "找不到備份檔", "找不到備份資料夾", "備份檔裡有 Rondo 不認得的程式碼，沒有還原", "備份檔解開後太大，沒有還原",
    "用還原的資料重新啟動", "已還原備份，還原前的資料在", "還原備份失敗，資料維持原樣：", "還原失敗，資料沒有變動：", "還原前的備份失敗，沒有還原：", "還原前的備份沒有外部資料：", "升級前的備份沒有外部資料：", "外部資料還沒還原：", "待還原的資料已損壞，沒有還原",
    "無法移開損壞的資料庫：", "無法讀取備份檔：", "無法讀取目前的資料庫，沒有還原：", "無法讀取音樂庫：", "音樂庫的資料庫已損壞，沒有備份", "音樂庫的資料庫缺少必要的資料表，沒有備份",
    "背景工作出錯：", "背景工作一直出錯，先停下：", "程式出錯：", "Rondo 出錯了，這件事沒有做完", "沒有存到，請再試一次", "存檔：", "掃描：", "更新音樂庫：", "備份：", "補讀音：", "線上資料：", "外部元件", "位置不明", "磁碟寫入失敗：", "磁碟空間不足，沒有還原；清出空間後再還原一次", "資料庫忙線中，請稍後再試",
    // 自動更新與整理
    "整理音樂庫失敗：", "整理外部資料失敗：", "比對資料夾失敗：", "自動更新失敗：", "搬移外部資料的配對失敗，下次再試：", "整理清單失敗：", "整理佇列失敗：", "放回封面失敗：", "無法儲存書背顏色：", "有封面做不出來，下次掃描再試：",
    "音樂資料夾沒有回應，不等它了", "這個音樂資料夾的磁碟不支援自動更新", "音樂資料夾的設定讀不到，這次不掃描；請重新加入資料夾", "找不到這個資料夾",
    // 播放、音量與手機
    "音量分析：", "音量分析無法啟動 mpv：", "音量分析的結果存不進去：", "音量平衡：", "波形：", "波形的檔案無法使用：", "波形無法啟動 mpv：", "電台換成放得出來的版本失敗：", "濾鏡失效：", "濾鏡無法套用：", "沒有輸出", "無法解碼", "解碼中斷", "解碼格式不對", "解碼沒有回應",
    "轉檔失敗：", "無法送出：", "暫存空間不足", "檔案不完整", "讀不到聲音", "資料夾不是檔案", "轉出來的檔案太大", "找不到這個檔案", "手機遙控的設定沒有存成：",
    // TAK 從中間開始、前面疊著標籤的
    "從中間開始播失敗，改從頭讀", "改從頭讀也失敗：", "從中間轉檔失敗，改從頭讀：", "從中間解碼失敗，改從頭讀：", "無法寫入暫存檔：", "前面有標籤，跳過再載入一次", "跳過標籤也打不開：",
    // 後來加的格式解不開的理由
    "有版權保護，不能播放", "有加密，不能播放", "不支援裡面這種聲音", "這個 TAK 是舊版（1.x）的，用新版 TAK 重新壓縮後才能播", "這個 TAK 的壓縮方法太少見，解不開", "這個 Musepack 太舊，解不開", "這個 Musepack 的版本解不開",
    "這個 TTA 是第二版（TTA2），解不開", "這個 TTA 有密碼保護，不能播放", "這個 TTA 是浮點的，解不開", "這個 TTA 是 32 位元的，解不開", "這個 TTA 的壓縮方法太少見，解不開",
    // 離線的角色資料
    "下載離線的角色資料失敗：", "離線的角色資料壞了，不再使用：", "整理離線的歌曲資料失敗：", "離線的歌曲資料壞了，不再使用：", "對片頭曲與片尾曲失敗：", "比對還缺的歌失敗：", "看不懂對方的檔案說明", "對方轉到別的地方，沒有下載", "下載的檔案和說明的不同", "下載的檔案裡沒有動畫", "壓縮檔裡沒有", "匯出的格式不同", "對方回覆", "對方一直沒有回應",
    // 播到網路播放機
    "播放機斷線了，正在接回", "播放機接回來了", "沒辦法給播放機音檔：", "給播放機的密鑰沒有存成：", "叫播放機待機之後它沒有回答", "播放機連不到這台電腦拿檔案，可能被防火牆擋住", "播放機播不了這首歌", "播放機不收這種格式", "連續好幾首播放機都播不了，先停下來", "播放機叫不醒", "連不到播放機", "找不到這台播放機", "這個位址沒有找到播放機", "播放機的音量不能固定", "連不到這個資料夾", "硬碟沒有回應",
    "媒體鍵：", "系統媒體控制：", "系統媒體控制無法使用：", "系統匣無法使用：", "結束太久，強制關閉", "無法向系統登記監看音樂資料夾，稍後再試", "選單無法使用：",
];
/// 開頭固定、中間有變化的，只收列得出來的值。
const KNOWN_FORMS: &str = r"播放停在 \d{1,6}(?:\.\d)? 秒：|更新到 [\d.]{5,20}(?:-beta\.\d{1,5})? 失敗，退回 [\d.]{5,20}(?:-beta\.\d{1,5})?：|(?:安裝失敗|新版啟動後就結束了)：-?\d{1,10}\b|外部資料 (?:albums?|art|person|people|wikis?|work|lyrics|anime|char|bgm:(?:work|person|art))：|連接埠 \d{1,5} 無法使用：|外部網站 (?:musicbrainz\.org|coverartarchive\.org|www\.wikidata\.org|upload\.wikimedia\.org|lrclib\.net|graphql\.anilist\.co|query\.wikidata\.org|(?:api|lain)\.bgm\.tv) 連續回覆 [1-5]\d\d\b|清單與標籤裡有 \d{1,7} 首歌換了位置，已經接上";
/// 其餘部分只留這些：錯誤代碼，以及系統、SQLite、mpv、連線的固定說法。
const SAFE: &str = r"(?i)\bos error \d{1,6}\b|\bHTTP [1-5]\d\d\b|\bat line \d{1,7} column \d{1,7}\b|\b(?:core|app)/src/[a-z0-9_/]{1,40}\.rs:\d{1,5}\b|\bmpv (?:loadfile|(?:get|set|observe)_property|playlist-(?:clear|remove|move|next|prev|play-index)|seek|stop|quit|af|ao-reload): |\b(?:property (?:not found|unavailable)|(?:error|unsupported format for) accessing property|invalid parameter|error running command|loading failed|audio output initialization failed|unrecognized file format|no audio or video data played|database(?: table)? is locked|database or disk is full|database disk image is malformed|database schema has changed|disk I/O error|unable to open database file|attempt to write a readonly database|file is not a database|no such (?:table|column)|(?:UNIQUE |NOT NULL )?constraint failed|query returned no rows|out of memory|permission denied|access is denied|no such file or directory|file exists|no space left on device|too many open files|broken pipe|address already in use|connection (?:refused|reset|aborted|closed)|network is unreachable|host not found|timed out|timeout|invalid peer certificate|unexpected end of file|EOF while parsing|expected value|invalid type|panicked)\b";

static HEAD: LazyLock<Regex> = LazyLock::new(|| {
    // 長的在前，才不會只比對到一半
    let mut all: Vec<String> = KNOWN.iter().map(|s| regex::escape(s)).collect();
    all.sort_by_key(|s| std::cmp::Reverse(s.len()));
    Regex::new(&format!("^(?:{}|{KNOWN_FORMS})", all.join("|"))).expect("內建的規則")
});
static TOKEN: LazyLock<Regex> = LazyLock::new(|| Regex::new(SAFE).expect("內建的規則"));

/// 一則訊息裡可以給別人看的部分。
pub fn distill(msg: &str) -> String {
    let (mut out, mut rest) = (String::new(), msg.trim());
    while let Some(m) = HEAD.find(rest) {
        out += m.as_str();
        rest = &rest[m.end()..];
    }
    if out.is_empty() {
        out += "其他訊息：";
    }
    // 只有標點的空隙不必標示
    let gap = |s: &str| if s.is_empty() { "" } else if s.chars().any(char::is_alphanumeric) { CUT } else { " " };
    let mut at = 0;
    for m in TOKEN.find_iter(rest).take(8) {
        out += gap(&rest[at..m.start()]);
        out += m.as_str();
        at = m.end();
    }
    out += gap(&rest[at..]);
    out.trim_end().to_string()
}

pub(crate) fn local(db: &Connection, at: f64, form: &str) -> String {
    db.query_row("SELECT strftime(?,?,'unixepoch','localtime')", rusqlite::params![form, at], |r| r.get(0)).unwrap_or_default()
}

/// 記錄檔最後的部分。沒有時間的行是上一則訊息的內容，不另外列。
fn log_lines(db: &Connection, file: &Path) -> Vec<String> {
    let read = || -> std::io::Result<Vec<u8>> {
        let mut f = std::fs::File::open(file)?;
        let len = f.metadata()?.len();
        f.seek(SeekFrom::Start(len.saturating_sub(TAIL)))?;
        let mut b = Vec::new();
        f.take(TAIL).read_to_end(&mut b)?;
        Ok(b)
    };
    let text = read().unwrap_or_default();
    let mut all: Vec<String> = String::from_utf8_lossy(&text).lines().rev().filter_map(|l| {
        let (at, msg) = l.split_once(' ')?;
        // 不合理的時間不是我們寫的，可能是電話之類的數字
        let at: u32 = at.parse().ok().filter(|t| (1_700_000_000..4_000_000_000).contains(t))?;
        Some(format!("{} {}", local(db, at.into(), "%Y-%m-%d %H:%M:%S"), distill(msg)))
    }).take(LINES).collect();
    all.reverse();
    all
}

// ---------- 第二道過濾 ----------

/// 這台電腦上不能出現在報告裡的名稱與資料夾。
#[derive(Default)]
pub struct Secrets {
    pub names: Vec<String>,
    pub folders: Vec<String>,
}

impl Secrets {
    fn here(folders: Vec<String>) -> Self {
        let var = |k: &&str| std::env::var(k).ok().filter(|v| !v.trim().is_empty());
        let homes: Vec<String> = ["USERPROFILE", "HOME"].iter().filter_map(var).collect();
        let mut names: Vec<String> = ["USERNAME", "USER", "LOGNAME", "COMPUTERNAME", "HOSTNAME", "USERDOMAIN"].iter().filter_map(var).collect();
        names.extend(homes.iter().filter_map(|h| Some(Path::new(h).file_name()?.to_str()?.to_string())));
        names.extend(std::fs::read_to_string("/etc/hostname").ok().map(|s| s.trim().to_string()));
        Self { names, folders: folders.into_iter().chain(homes).collect() }
    }
}

/// 整份報告再過濾一次。前面已經用允許清單挑過，這裡只防漏網的。
pub fn scrub(text: &str, secrets: &Secrets) -> String {
    static SHAPES: LazyLock<Regex> = LazyLock::new(|| Regex::new(concat!(
        r"(?i)\b[a-z]:/[^\n]*|[^\s（）]*\\[^\n]*|\b[a-z][a-z0-9+.-]*://[^\n]*|\bfile:[^\n]*|(?m:(?:^|[\s：（])//[^\n]*)", // 磁碟機、網路芳鄰、網址
        r"|/(?:home|users|root|mnt|media|tmp|var|opt|srv|run|volumes)/[^\n]*|[^\s]*%[0-9a-f]{2}[^\s]*", // 其他系統的路徑、百分號編碼
        r"|(?:\d{1,3}\.){3}\d{1,3}|\S+@\S+\.\S+|\b(?:[0-9a-f]{2}[:-]){5}[0-9a-f]{2}\b|\b[0-9a-f]{16,}\b", // IPv4（版本號的第三段都有四位數以上，不會中）、信箱、網卡位址、雜湊
    )).expect("內建的規則"));
    static WORDS: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[A-Za-z0-9+/_=-]{20,}|\b[2-9A-Z]{4}[- ]?[2-9A-Z]{4}\b").expect("內建的規則"));
    static V6: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[0-9A-Fa-f]*:[0-9A-Fa-f:]*[0-9A-Fa-f:]").expect("內建的規則"));
    let mut out = text.to_string();
    for f in secrets.folders.iter().filter(|f| f.chars().count() > 3) {
        for f in [f.clone(), f.replace('\\', "/"), f.replace('/', "\\"), f.replace('\\', "\\\\")] {
            out = cut(&out, &(regex::escape(&f) + "[^\n]*"), |_, _| true);
        }
    }
    out = SHAPES.replace_all(&out, CUT).into_owned();
    // 時間也有冒號，真的是位址才換
    out = V6.replace_all(&out, |c: &regex::Captures| {
        if [&c[0], c[0].trim_end_matches(':')].iter().any(|s| s.parse::<std::net::Ipv6Addr>().is_ok()) { CUT.to_string() } else { c[0].to_string() }
    }).into_owned();
    // 權杖與配對碼一定混有字母和數字，路由名稱沒有數字
    out = WORDS.replace_all(&out, |c: &regex::Captures| {
        let has = |f: fn(&u8) -> bool| c[0].bytes().any(|b| f(&b));
        if has(u8::is_ascii_digit) && has(u8::is_ascii_alphabetic) { CUT.to_string() } else { c[0].to_string() }
    }).into_owned();
    for n in &secrets.names {
        let (n, len) = (n.trim(), n.trim().chars().count());
        if len == 0 || (len < 4 && n.bytes().all(|b| b.is_ascii_digit())) {
            continue; // 「1」這種名稱會把所有數字都蓋掉
        }
        // 短的名稱要整個字相同才算，「a」不會把每個 a 都換掉
        out = cut(&out, &regex::escape(n), |a, b| match n.is_ascii() {
            true if len < 5 => ![a, b].into_iter().flatten().any(|c| c.is_ascii_alphanumeric()),
            false if len < 2 => ![a, b].into_iter().flatten().any(char::is_alphanumeric),
            _ => true,
        });
    }
    out
}

/// 把符合 `what`（不分大小寫）的換掉；`fits` 看的是前後各一個字。
fn cut(text: &str, what: &str, fits: impl Fn(Option<char>, Option<char>) -> bool) -> String {
    let Ok(re) = Regex::new(&format!("(?i){what}")) else { return text.to_string() };
    re.replace_all(text, |c: &regex::Captures| {
        let m = c.get(0).expect("整段一定有");
        let yes = fits(text[..m.start()].chars().next_back(), text[m.end()..].chars().next());
        if yes { CUT.to_string() } else { m.as_str().to_string() }
    }).into_owned()
}

// ---------- 內容 ----------

fn yes(on: bool) -> &'static str {
    if on { "開" } else { "關" }
}

fn mb(n: Option<u64>) -> String {
    n.map_or("不明".into(), |n| format!("{:.1} MB", n as f64 / 1048576.0))
}

/// 音樂庫只有數量，沒有任何名稱。
fn write_up(app: &App, db: &Connection, mpv: Option<String>, facts: &Facts) -> Result<String, String> {
    let n = |sql: &str| db.query_row(sql, [], |r| r.get::<_, i64>(0)).map_or("讀不到".into(), |n| n.to_string());
    let data = app.db_path.parent().unwrap_or(Path::new("")).to_path_buf();
    let size = |f: &str| mb(std::fs::metadata(data.join(f)).ok().map(|m| m.len()));
    let (folders, s) = (app.folders().unwrap_or_default(), app.player.state());
    let known = |v: &Value, all: &[&'static str]| all.iter().copied().find(|x| v.as_str().and_then(|v| v.split('/').next()) == Some(x)).unwrap_or("其他");
    let mut out = format!("Rondo 問題報告\n{}\n", local(db, lib::now(), "%Y-%m-%d %H:%M"));
    let mut part = |title: &str, lines: Vec<String>| if !lines.is_empty() { out += &format!("\n[{title}]\n{}\n", lines.join("\n")) };
    part("程式", vec![
        format!("Rondo：{}（{}）", env!("CARGO_PKG_VERSION"), std::env::consts::ARCH),
        format!("mpv：{}", mpv.unwrap_or("不明".into())),
        format!("WebView2：{}", sys::webview().filter(|v| numeric(v)).unwrap_or("不明".into())),
        format!("啟動：{}", app.report.startup.get().map_or("不明".into(), |t| format!("{:.2} 秒", t.as_secs_f64()))),
        format!("使用的記憶體：{}", mb(sys::used())),
    ]);
    part("系統", vec![
        sys::name(),
        format!("處理器：{} 個", std::thread::available_parallelism().map_or(0, |n| n.get())),
        format!("記憶體：{}", mb(sys::memory())),
    ]);
    part("音樂庫", vec![
        format!("資料夾：{}（離線 {}）", folders.len(), app.away().len()),
        format!("檔案：{}", n("SELECT COUNT(*) FROM files")),
        format!("曲目：{}", n("SELECT COUNT(*) FROM tracks")),
        format!("專輯：{}", n(&format!("SELECT COUNT(*) FROM albums a WHERE a.n>0 AND NOT {}", crate::library::INSIDE))),
        format!("人物：{}", n("SELECT COUNT(*) FROM people WHERE n>0")),
        format!("資料庫：{}，版本 {}", size("library.db"), n("PRAGMA user_version")),
        format!("外部資料：{}", size("external.db")),
        lock(&app.report.scan).as_ref().map_or("掃描：這次開啟後沒有".into(), |(t, v)| {
            let (r, n) = (&v["result"], |v: &Value| v.as_i64().unwrap_or(0));
            let end = v["error"].as_str().map_or_else(|| format!("共 {}，讀取 {}，移除 {}，錯誤 {}", n(&r["total"]), n(&r["added"]), n(&r["removed"]), n(&r["errors"])), distill);
            format!("掃描：{:.1} 秒，{end}", t.as_secs_f64())
        }),
    ]);
    let mut set = vec![
        format!("輸出裝置：{}", known(&s["device"], &["auto", "wasapi", "coreaudio", "lumin"])),
        format!("獨占模式：{}", yes(s["exclusive"] == true)),
        format!("音量平衡：{}", yes(app.loudness.mode() != crate::loudness::Mode::Off)),
        format!("等化器：{}", yes(lock(&app.eq).active(&app.player.device()).is_some())),
        format!("線上資料：{}", yes(app.ext.on())),
        format!("手機遙控：{}", yes(app.remote.on())),
    ];
    if let Some(rate) = s["out"]["out"]["samplerate"].as_i64() {
        set.push(format!("輸出：{} {rate} Hz", known(&s["out"]["ao"], &["wasapi", "coreaudio", "coreaudio_exclusive", "null"])));
    }
    set.extend(s["error"].as_str().map(|e| format!("播放錯誤：{}", distill(e))));
    part("設定", set);
    part("播到播放機", checkup::lines(db, facts, lib::now()));
    part("播放穩定度", crate::health::lines(db));
    part("更新", update_lines(app));
    part("背景工作出錯", crate::steady::lines());
    part("回應時間：次數、中位數、最久（毫秒）", app.report.times());
    part("手機播放事件", crate::zone::log_lines(db));
    part("記錄", log_lines(db, &data.join("rondo.log")));
    let folders = folders.into_iter().chain([data.to_string_lossy().into_owned()]).collect();
    Ok(scrub(&out, &Secrets::here(folders)))
}

/// 版本號只有數字和點。
fn numeric(s: &str) -> bool {
    !s.is_empty() && s.len() < 32 && s.bytes().all(|b| b.is_ascii_digit() || b == b'.')
}

#[cfg(windows)]
mod sys {
    use windows_sys::Win32::System::{ProcessStatus::*, Registry::*, SystemInformation::*, Threading::GetCurrentProcess};

    const NT: &str = r"SOFTWARE\Microsoft\Windows NT\CurrentVersion";

    fn read(root: HKEY, key: &str, name: &str, kind: u32) -> Option<Vec<u8>> {
        let wide = |s: &str| s.encode_utf16().chain([0]).collect::<Vec<u16>>();
        let (mut b, mut n) = (vec![0u8; 512], 512u32);
        // SAFETY: 兩個字串都以 0 結尾；緩衝區的大小照實傳入，寫不下時會回報錯誤
        let r = unsafe { RegGetValueW(root, wide(key).as_ptr(), wide(name).as_ptr(), kind, std::ptr::null_mut(), b.as_mut_ptr().cast(), &mut n) };
        (r == 0).then(|| { b.truncate(n as usize); b })
    }

    fn text(root: HKEY, key: &str, name: &str) -> Option<String> {
        let b = read(root, key, name, RRF_RT_REG_SZ)?;
        let s = String::from_utf16_lossy(&b.as_chunks().0.iter().map(|c| u16::from_le_bytes(*c)).collect::<Vec<_>>());
        Some(s.trim_end_matches('\0').to_string()).filter(|s| !s.is_empty() && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'.'))
    }

    /// 不讀 `ProductName`：Windows 11 上那裡仍寫著 Windows 10。
    pub fn name() -> String {
        let t = |k| text(HKEY_LOCAL_MACHINE, NT, k);
        let build: u32 = t("CurrentBuildNumber").and_then(|b| b.parse().ok()).unwrap_or(0);
        let patch = read(HKEY_LOCAL_MACHINE, NT, "UBR", RRF_RT_REG_DWORD).and_then(|b| Some(u32::from_le_bytes(b.try_into().ok()?))).unwrap_or(0);
        format!("Windows {} {} {}（{build}.{patch}）", if build >= 22000 { 11 } else { 10 }, t("EditionID").unwrap_or_default(), t("DisplayVersion").unwrap_or_default())
    }

    /// 裝給所有人或只裝給目前使用者，記在不同地方。
    pub fn webview() -> Option<String> {
        const ID: &str = r"Microsoft\EdgeUpdate\Clients\{F3017226-FE2A-4295-8BDF-00C3A9A7E4C5}";
        [(HKEY_LOCAL_MACHINE, r"SOFTWARE\WOW6432Node\"), (HKEY_LOCAL_MACHINE, r"SOFTWARE\"), (HKEY_CURRENT_USER, r"Software\")].into_iter()
            .find_map(|(root, at)| text(root, &format!("{at}{ID}"), "pv").filter(|v| v != "0.0.0.0"))
    }

    pub fn memory() -> Option<u64> {
        // SAFETY: 全為 0 是這個結構的合法內容，大小欄位照規定填好
        unsafe {
            let mut m: MEMORYSTATUSEX = std::mem::zeroed();
            m.dwLength = size_of::<MEMORYSTATUSEX>() as u32;
            (GlobalMemoryStatusEx(&mut m) != 0).then_some(m.ullTotalPhys)
        }
    }

    pub fn used() -> Option<u64> {
        // SAFETY: 同上；目前程序的代號不必關閉
        unsafe {
            let mut m: PROCESS_MEMORY_COUNTERS = std::mem::zeroed();
            m.cb = size_of::<PROCESS_MEMORY_COUNTERS>() as u32;
            (K32GetProcessMemoryInfo(GetCurrentProcess(), &mut m, m.cb) != 0).then_some(m.WorkingSetSize as u64)
        }
    }
}

#[cfg(target_os = "macos")]
mod sys {
    fn ask(program: &str, args: &[&str]) -> Option<String> {
        let o = std::process::Command::new(program).args(args).output().ok().filter(|o| o.status.success())?;
        Some(String::from_utf8_lossy(&o.stdout).trim().to_string())
    }

    pub fn name() -> String {
        let v = ask("/usr/bin/sw_vers", &["-productVersion"]).filter(|v| super::numeric(v)).unwrap_or_default();
        format!("macOS {v} {}", std::env::consts::ARCH)
    }

    /// WebKit 跟著系統更新，沒有自己的版本。
    pub fn webview() -> Option<String> {
        None
    }

    pub fn memory() -> Option<u64> {
        ask("/usr/sbin/sysctl", &["-n", "hw.memsize"])?.parse().ok()
    }

    pub fn used() -> Option<u64> {
        ask("/bin/ps", &["-o", "rss=", "-p", &std::process::id().to_string()])?.parse::<u64>().ok().map(|n| n * 1024)
    }
}

#[cfg(not(any(windows, target_os = "macos")))]
mod sys {
    fn kb(file: &str, key: &str) -> Option<u64> {
        let s = std::fs::read_to_string(file).ok()?;
        s.lines().find_map(|l| l.strip_prefix(key))?.split_whitespace().next()?.parse::<u64>().ok().map(|n| n * 1024)
    }

    pub fn name() -> String {
        let v = std::fs::read_to_string("/proc/sys/kernel/osrelease").unwrap_or_default();
        format!("{} {}", std::env::consts::OS, v.split(|c: char| !c.is_ascii_digit() && c != '.').next().unwrap_or_default())
    }

    pub fn webview() -> Option<String> {
        None
    }

    pub fn memory() -> Option<u64> {
        kb("/proc/meminfo", "MemTotal:")
    }

    pub fn used() -> Option<u64> {
        kb("/proc/self/status", "VmRSS:")
    }
}

// ---------- 路由 ----------

/// 播到網路播放機的紀錄。型號與韌體現在問，它沒有回答就用上次問到的。
async fn facts(app: &App) -> Facts {
    ask_model(app).await;
    let r = &app.report;
    Facts { log: app.player.far.log(), played: lock(&r.heard).clone(), model: lock(&r.model).clone() }
}

/// 記下播放機的型號與韌體；連上時也問一次，換回電腦之後才看報告的也有。
pub(crate) async fn ask_model(app: &App) {
    if let Some(p) = app.player.far_device() {
        let said = tokio::time::timeout(Duration::from_secs(2), p.call("Product", "Model", &[])).await.ok().and_then(|r| r.ok());
        let info = said.as_ref().and_then(|a| a.text("Info").ok()).unwrap_or_default();
        let version = checkup::firmware(&[info, &p.device.model_number]);
        let mut m = lock(&app.report.model);
        let old = m.take().and_then(|m| m.1).filter(|_| said.is_none());
        *m = Some((checkup::model(&p.device.maker, &p.device.model), version.or(old)));
    }
}

/// `of=play` 是播放體檢：只有播放的事，照介面的語言。
async fn show(State(app): State<Ctx>, Query(q): Query<HashMap<String, String>>) -> Reply {
    let (me, facts) = (app.clone(), facts(&app).await);
    let (text, name) = if q.get("of").is_some_and(|o| o == "play") {
        let words = crate::lang::Words::load(&crate::lang::read(app.home()));
        let text = app.query(move |db| Ok(scrub(&checkup::write(db, &words, &facts, lib::now()), &Secrets::here(me.folders().unwrap_or_default())))).await.map_err(internal)?;
        (text, "Rondo-播放體檢-%Y%m%d-%H%M.txt")
    } else {
        let mpv = app.player.version().await;
        (app.query(move |db| write_up(&me, db, mpv.filter(|v| numeric(v)), &facts)).await.map_err(internal)?, "Rondo-問題報告-%Y%m%d-%H%M.txt")
    };
    // 編號隨機：重開之後，舊畫面不會存到另一份；上限讓網頁的數字放得下
    let id = fastrand::u64(1..1 << 53);
    let mut shown = lock(&app.report.shown);
    if shown.len() == 4 {
        shown.pop_front();
    }
    shown.push_back((id, text.clone(), name));
    ok(json!({"id": id, "text": text}))
}

async fn save(State(app): State<Ctx>, body: Bytes) -> Reply {
    let b: Value = serde_json::from_slice(&body).map_err(bad)?;
    let id = b["id"].as_u64().ok_or_else(|| bad("id"))?;
    let (text, name) = lock(&app.report.shown).iter().find(|x| x.0 == id).map(|x| (x.1.clone(), x.2)).ok_or_else(not_found)?;
    let name = app.query(move |db| Ok(local(db, lib::now(), name))).await.map_err(internal)?;
    let done = tokio::task::spawn_blocking(move || -> std::io::Result<bool> {
        let Some(shell) = app.shell.get() else {
            let dir = app.db_path.with_file_name("reports");
            std::fs::create_dir_all(&dir)?;
            return add(&dir.join(name), &text).map(|_| true);
        };
        let Some(to) = shell.save_as(&name) else { return Ok(false) };
        // 只覆蓋文字檔；選到別的檔案（例如歌曲）時另外加上副檔名
        let to = if to.extension().is_some_and(|e| e.eq_ignore_ascii_case("txt")) {
            std::fs::write(&to, &text)?;
            to
        } else {
            add(&to, &text)?
        };
        shell.reveal(&to);
        Ok(true)
    });
    match done.await.map_err(|e| internal(e.to_string()))? {
        Ok(saved) => ok(json!({"saved": saved})),
        Err(e) => {
            crate::log(&format!("無法儲存問題報告：{e}"));
            Err(error(StatusCode::INTERNAL_SERVER_ERROR, "無法儲存"))
        }
    }
}

/// 沒有問過使用者的位置：不覆蓋已有的檔案，名稱後面加上數字。
fn add(to: &Path, text: &str) -> std::io::Result<PathBuf> {
    let stem = to.to_string_lossy();
    let stem = stem.strip_suffix(".txt").unwrap_or(&stem);
    for i in 1.. {
        let to = PathBuf::from(if i == 1 { format!("{stem}.txt") } else { format!("{stem}-{i}.txt") });
        match std::fs::OpenOptions::new().write(true).create_new(true).open(&to) {
            Ok(mut f) => return f.write_all(text.as_bytes()).map(|()| to),
            Err(e) if e.kind() == ErrorKind::AlreadyExists && i < 100 => {}
            Err(e) => return Err(e),
        }
    }
    unreachable!()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn known_messages_keep_their_meaning() {
        for (msg, want) in [
            ("掃描失敗：掃描中斷：存取被拒。 (os error 5)", "掃描失敗：掃描中斷：（略）os error 5"),
            ("寫入資料庫失敗：database is locked", "寫入資料庫失敗：database is locked"),
            ("無法啟動 mpv：No such file or directory (os error 2)", "無法啟動 mpv：No such file or directory os error 2"),
            ("預載下一首失敗：mpv loadfile: error running command", "預載下一首失敗：mpv loadfile: error running command"),
            ("外部網站 musicbrainz.org 連續回覆 503", "外部網站 musicbrainz.org 連續回覆 503"),
            ("外部資料 person：回應不能用：HTTP 404", "外部資料 person：回應不能用：HTTP 404"),
            ("外部資料 祕密：回應不能用", "其他訊息：（略）"),
            ("已備份舊的音樂庫：C:\\Users\\王小明\\x.db", "已備份舊的音樂庫：（略）"),
            ("更新到 0.9.2-beta.3 失敗，退回 0.9.0：新版啟動後就結束了：1", "更新到 0.9.2-beta.3 失敗，退回 0.9.0：新版啟動後就結束了：1"),
            ("更新到 某人 失敗，退回 0.9.0：x", "其他訊息：（略）"),
            ("檢查更新失敗：error sending request for url (https://a.example/x): timed out", "檢查更新失敗：（略）timed out"),
            ("mpv 已結束", "mpv 已結束"),
            ("新功能：把某首歌傳給某人", "其他訊息：（略）"),
            ("播放 timeouts of love 失敗", "其他訊息：（略）"),
            ("os error 5", "其他訊息：os error 5"),
        ] {
            assert_eq!(distill(msg), want);
        }
        assert!(KNOWN.iter().all(|k| distill(k) == **k));
    }

    /// 新加的紀錄沒有列進來，報告裡就只剩「其他訊息」，看不出發生什麼事。
    #[test]
    fn every_log_line_is_known() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
        let mut files: Vec<_> = ["core/src", "core/src/ext", "app/src"].iter().flat_map(|d| std::fs::read_dir(root.join(d)).unwrap()).map(|f| f.unwrap().path())
            .filter(|p| p.extension().is_some_and(|e| e == "rs")).collect();
        files.sort();
        let line = Regex::new(r#"\b(?:log|fatal|trouble)\(\s*&?(?:format!\(\s*)?"([^"]+)""#).unwrap();
        let hole = Regex::new(r"\{[^}]*\}").unwrap();
        let text: Vec<String> = files.iter().map(|p| std::fs::read_to_string(p).unwrap()).collect();
        let all: Vec<String> = text.iter().flat_map(|t| line.captures_iter(t)).map(|c| match &c[1] {
            m if m.starts_with("更新到 ") => "更新到 0.9.2 失敗，退回 0.9.1：".into(),
            m if m.starts_with("外部資料 {") => "外部資料 album：".into(),
            m if m.starts_with("外部網站 ") => "外部網站 lrclib.net 連續回覆 503".into(),
            m => hole.replace_all(m, "7").into_owned(),
        }).collect();
        let lost: Vec<_> = all.iter().filter(|m| distill(m).starts_with("其他訊息")).collect();
        assert!(all.len() > 50 && lost.is_empty(), "{} 則裡，沒有列進來的：{lost:#?}", all.len());
    }

    #[test]
    fn second_pass() {
        let s = Secrets { names: vec!["a".into(), "王小明".into(), "KEVIN-PC".into(), "3".into(), "win".into()], folders: vec!["D:\\我的音樂".into(), "/music".into()] };
        for hidden in ["C:\\Users\\bob\\a.txt", "c:/Users/bob", "\\\\nas\\share\\x", "//nas/share", "D:\\我的音樂\\歌 名.flac", "D:/我的音樂/x", "/music/某 人/歌.flac", "/home/bob/x y", "file:///x/y", "C%3A%5CUsers%5Cbob", "%E6%9B%B2",
                       "https://example.com/?q=歌名 甲", "192.168.1.5", "bad10.0.0.1:7475", "fe80::1", "[2001:db8::8a2e:370:7334]:80", "2001:0db8:85a3:0000:0000:8a2e:0370:7334", "::1", "00:1a:2b:3c:4d:5e",
                       "0123456789abcdef0123456789abcdef", "dGhpcyBpcyBhIHRva2VuIDEyMw==", "ABCD2345", "ABCD 2345", "bob@example.com", "我是王小明喔", "kevin-pc", "a", "版本win號"] {
            let out = scrub(&format!("開始 {hidden}\n下一行"), &s);
            assert!(out.contains(CUT) && out.starts_with("開始") && out.ends_with("\n下一行"), "{hidden} -> {out}");
            for part in ["bob", "nas", "歌", "某", "王小明", "kevin", "music", "192", "0.0.1", "db8", "fe80", "2345", "win", "%", "example"] {
                assert!(!out.contains(part), "{hidden} -> {out}");
            }
        }
        // 有用的內容不受影響，就算使用者的名字很短
        let keep = "Rondo：0.4.5（x86_64）\nmpv：0.41.0\nWebView2：143.0.3650.75\nWindows 11 Professional 24H2（26100.4652）\n2026-12-23 20:15:03 掃描失敗：os error 5\n      3     1.0       3.5  /api/albums/{id}\n      1     0.2       0.2  /api/remote/invite\n輸出：wasapi 192000 Hz";
        assert_eq!(scrub(keep, &s), keep);
    }

    #[test]
    fn this_computer() {
        println!("{}｜{:?}｜{:?}｜{:?}", sys::name(), sys::memory(), sys::used(), sys::webview());
        assert!(sys::memory().unwrap() > 1 << 28 && sys::used().unwrap() > 1 << 20);
        assert!(sys::name().bytes().any(|b| matches!(b, b'1'..=b'9')));
        assert!(sys::webview().is_none_or(|v| numeric(&v)));
    }
}
