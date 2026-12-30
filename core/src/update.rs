//! 線上更新：檢查、下載、確認能不能裝，再交給旁邊的程式（`guard.rs`）動手。
//!
//! 連線與簽章檢查用 Tauri 官方的 updater（在 `app/`），這裡決定什麼可以接受。
//! 更新資訊本身沒有簽章，任何人改了都不能信：版本寫在檔案的簽章裡，頻道由版本決定，網址由版本算出來。
use crate::db::lock;
use crate::guard;
use crate::library as lib;
use crate::server::{bad, error, internal, ok, App, Ctx, Reply};
use axum::body::Bytes;
use axum::extract::State;
use axum::http::StatusCode;
use axum::routing::get;
use axum::Router;
use rusqlite::{Connection, OptionalExtension};
use semver::Version;
use serde_json::{json, Value};
use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};
use tokio::time::sleep;

type Result<T> = std::result::Result<T, String>;

pub const SCHEMA: &str = "CREATE TABLE IF NOT EXISTS up_kv(k TEXT PRIMARY KEY, v TEXT);";
/// 比現在的安裝檔大好幾倍；再大就不是我們的
pub const LARGEST: u64 = 600 << 20;
const DAY: f64 = 20.0 * 3600.0;

pub fn up_get(db: &Connection, k: &str) -> Option<Value> {
    let v: String = db.query_row("SELECT v FROM up_kv WHERE k=?", [k], |r| r.get(0)).optional().ok()??;
    serde_json::from_str(&v).ok()
}

pub fn up_set(db: &Connection, k: &str, v: &Value) -> Result<()> {
    db.execute("INSERT INTO up_kv VALUES(?,?) ON CONFLICT(k) DO UPDATE SET v=excluded.v", [k, &v.to_string()]).map(drop).map_err(|e| e.to_string())
}

// ---------- 什麼可以接受 ----------

#[derive(Clone, Copy, PartialEq, Debug, Default)]
pub enum Channel {
    #[default]
    Stable,
    Beta,
}

impl Channel {
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "stable" => Some(Self::Stable),
            "beta" => Some(Self::Beta),
            _ => None,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::Stable => "stable",
            Self::Beta => "beta",
        }
    }

    /// 頻道就寫在版本裡：正式版沒有後綴，測試版是 `-beta.數字`，其他寫法都不收。測試版的人也收正式版。
    fn takes(self, v: &Version) -> bool {
        let beta = v.pre.strip_prefix("beta.").is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()));
        v.build.is_empty() && (v.pre.is_empty() || (self == Self::Beta && beta))
    }
}

/// 編進程式裡的公鑰與網址。
#[derive(Clone, Debug)]
pub struct Setup {
    pub key: String,
    stable: String,
    beta: String,
    /// 安裝檔網址的開頭，後面固定是 `v版本/Rondo_版本_x64-setup.exe`
    files: String,
    /// 下載時可以轉到的其他網域
    pub hosts: Vec<String>,
}

impl Setup {
    /// 沒有公鑰或網址就是沒有更新功能；寫錯的也當作沒有，不會將就使用。
    pub fn parse(text: &str) -> Option<Self> {
        let v: Value = serde_json::from_str(text).ok()?;
        let s = |k: &str| v[k].as_str().filter(|s| !s.is_empty()).map(str::to_string);
        let https = |k: &str| s(k).filter(|u| u.starts_with("https://"));
        let hosts = v["hosts"].as_array().into_iter().flatten().filter_map(|h| h.as_str().map(str::to_string)).collect();
        let me = Self { key: s("pubkey")?, stable: https("stable")?, beta: https("beta")?, files: https("files").filter(|u| u.ends_with('/'))?, hosts };
        guard::key_ok(&me.key).then_some(me)
    }

    pub fn feed(&self, c: Channel) -> &str {
        match c {
            Channel::Stable => &self.stable,
            Channel::Beta => &self.beta,
        }
    }

    pub fn file(&self, v: &Version) -> String {
        format!("{0}v{v}/Rondo_{v}_x64-setup.exe", self.files)
    }

    /// 這次找到的能不能裝。`None` 是沒有新版，`Err` 是有問題的更新資訊。
    pub fn judge(&self, now: &Version, channel: Channel, failed: &[String], f: &Found) -> Result<Option<Version>> {
        let v = Version::parse(&f.version).map_err(|_| "更新資訊的版本不正確")?;
        if v <= *now || failed.contains(&f.version) {
            return Ok(None);
        }
        if !channel.takes(&v) {
            return Err(format!("{v} 不屬於這個頻道"));
        }
        if f.url != self.file(&v) {
            return Err("更新檔的來源不符".into());
        }
        Ok(Some(v))
    }
}

/// 伺服器說的新版。還沒有驗證過，只能拿來決定要不要下載。
#[derive(Clone, Debug)]
pub struct Found {
    pub version: String,
    pub url: String,
    pub signature: String,
    pub notes: String,
}

pub type Wait<'a, T> = Pin<Box<dyn Future<Output = Result<T>> + Send + 'a>>;

/// 對外連線的部分，由視窗外殼用官方 updater 實作。
pub trait Source: Send + Sync {
    /// 只取回更新資訊，不附帶任何使用者的資料。
    fn check<'a>(&'a self, feed: &'a str) -> Wait<'a, Option<Found>>;
    /// 下載並驗證上次 `check` 找到的檔案；`step` 回傳 `false` 就中止。
    fn fetch<'a>(&'a self, step: &'a (dyn Fn(u64, Option<u64>) -> bool + Send + Sync)) -> Wait<'a, Vec<u8>>;
}

// ---------- 狀態 ----------

struct Ready {
    setup: Setup,
    now: Version,
    source: Box<dyn Source>,
    exe: PathBuf,
    args: Vec<String>,
}

#[derive(Default)]
struct Now {
    phase: &'static str,
    found: Option<(Version, Found)>,
    done: u64,
    total: u64,
    error: Option<String>,
    /// 上次更新的結果
    last: Option<Value>,
}

#[derive(Default)]
pub struct Up {
    ready: OnceLock<Ready>,
    now: Mutex<Now>,
    busy: AtomicBool,
    seen: AtomicBool,
}

/// 同時只做一件事；不論怎麼離開都會放開。
struct Turn<'a>(&'a AtomicBool);

impl Drop for Turn<'_> {
    fn drop(&mut self) {
        self.0.store(false, Ordering::SeqCst);
    }
}

impl Up {
    /// 本機的介面連上來了：網頁載入成功。
    pub fn seen(&self) {
        self.seen.store(true, Ordering::SeqCst);
    }

    fn turn(&self) -> Option<Turn<'_>> {
        (!self.busy.swap(true, Ordering::SeqCst)).then_some(Turn(&self.busy))
    }
}

impl App {
    pub(crate) fn home(&self) -> &Path {
        self.db_path.parent().unwrap_or(Path::new("."))
    }

    /// 接上更新功能。沒有呼叫的（沒設定公鑰、離線、一般瀏覽器）就沒有這項功能。
    pub fn updates(&self, setup: Setup, now: Version, source: Box<dyn Source>, exe: PathBuf, args: Vec<String>) {
        let _ = self.up.ready.set(Ready { setup, now, source, exe, args });
    }

    /// 剛更新完的第一次開啟，由外殼呼叫：開好並且穩定幾秒之後，才告訴旁邊的程式可以放手。
    pub async fn prove(self: Arc<Self>, version: String, window: bool) {
        while window && !self.up.seen.load(Ordering::SeqCst) {
            sleep(Duration::from_millis(200)).await;
        }
        sleep(Duration::from_secs(5)).await;
        guard::alive(self.home(), &version);
    }

    /// 清掉上次更新留下的；已經又在下載或等使用者按的，就是這次要用的。
    #[doc(hidden)]
    pub fn up_tidy(&self) {
        let now = lock(&self.up.now);
        if !now.pending() {
            guard::tidy(self.home());
        }
    }

    pub(crate) async fn up_run(self: Arc<Self>) {
        lock(&self.up.now).last = guard::result(self.home());
        self.up_tell();
        sleep(Duration::from_secs(30)).await;
        self.up_tidy();
        if self.up.ready.get().is_none() {
            return;
        }
        loop {
            let last = self.up_kv("checked").and_then(|v| v.as_f64()).unwrap_or(0.0);
            // 時鐘被調過、上次的時間在未來時也要查
            if self.up_auto() && !(0.0..DAY).contains(&(lib::now() - last)) && !lock(&self.up.now).pending() {
                if let Err(e) = self.up_check().await {
                    crate::log(&format!("檢查更新失敗：{e}"));
                }
            }
            sleep(Duration::from_secs(600)).await;
        }
    }

    fn up_kv(&self, k: &str) -> Option<Value> {
        self.db.read(|db| Ok(up_get(db, k))).ok().flatten()
    }

    fn up_auto(&self) -> bool {
        self.up_kv("auto") != Some(json!(false))
    }

    fn up_channel(&self) -> Channel {
        self.up_kv("channel").and_then(|v| Channel::parse(v.as_str()?)).unwrap_or_default()
    }

    fn up_json(&self) -> Value {
        let (r, n) = (self.up.ready.get(), lock(&self.up.now));
        json!({"type": "update", "on": r.is_some(), "now": r.map(|r| r.now.to_string()), "auto": self.up_auto(), "channel": self.up_channel().name(),
               "phase": if n.phase.is_empty() { "idle" } else { n.phase }, "version": n.found.as_ref().map(|f| f.0.to_string()),
               "notes": n.found.as_ref().map(|f| &f.1.notes), "done": n.done, "total": n.total, "error": n.error, "last": n.last})
    }

    /// 問題報告用，只有固定的字句與版本。
    pub(crate) fn up_report(&self) -> Vec<String> {
        let mut out = vec![format!("更新功能：{}", if self.up.ready.get().is_some() { "有" } else { "沒有" }),
            format!("自動檢查：{}", if self.up_auto() { "開" } else { "關" }), format!("頻道：{}", self.up_channel().name())];
        out.extend(guard::failed(self.home()).iter().filter_map(|v| Version::parse(v).ok()).map(|v| format!("無法啟動而退回：{v}")));
        out
    }

    fn up_tell(&self) {
        self.broadcast(&self.up_json());
    }

    fn up_set(&self, f: impl FnOnce(&mut Now)) {
        f(&mut lock(&self.up.now));
        self.up_tell();
    }

    async fn up_check(&self) -> Result<()> {
        let (r, channel) = (self.up.ready.get().ok_or("沒有更新功能")?, self.up_channel());
        let _turn = self.up.turn().ok_or("更新正在進行")?;
        self.up_set(|n| (n.phase, n.error, n.found) = ("checking", None, None));
        let got = match r.source.check(r.setup.feed(channel)).await {
            Ok(None) => Ok(None),
            Ok(Some(f)) => r.setup.judge(&r.now, channel, &guard::failed(self.home()), &f).map(|v| v.map(|v| (v, f))),
            Err(e) => Err(e),
        };
        let at = lib::now();
        self.db.post(move |db| up_set(db, "checked", &json!(at)));
        // 查的時候換了頻道，結果就不算
        let same = channel == self.up_channel();
        let (found, error) = match got {
            Ok(f) => (f.filter(|_| same), None),
            Err(e) => (None, Some(e)),
        };
        self.up_set(|n| (n.phase, n.error, n.found) = (if found.is_some() { "found" } else { "idle" }, error.clone(), found));
        error.map_or(Ok(()), Err)
    }

    /// 下載、驗證、放好。沒人在聽、也沒有別的工作就直接更新，不然等使用者按。
    async fn up_get(self: &Arc<Self>) -> Result<()> {
        let r = self.up.ready.get().ok_or("沒有更新功能")?;
        let turn = self.up.turn().ok_or("更新正在進行")?;
        let (v, f) = lock(&self.up.now).found.clone().ok_or("沒有新版")?;
        self.up_set(|n| (n.phase, n.error, n.done, n.total) = ("downloading", None, 0, 0));
        let told = Mutex::new(Instant::now());
        let step = |done: u64, total: Option<u64>| {
            let mut told = lock(&told);
            if told.elapsed() > Duration::from_millis(300) {
                *told = Instant::now();
                self.up_set(|n| (n.done, n.total) = (done, total.unwrap_or(0)));
            }
            done.max(total.unwrap_or(0)) <= LARGEST
        };
        let work = async {
            let data = r.source.fetch(&step).await?;
            // 官方 updater 已經驗過；寫進硬碟的這一份由自己再驗一次，安裝前還會有第三次
            guard::verify(&r.setup.key, &f.signature, &data, &v)?;
            let dir = r.exe.parent().map(Path::to_path_buf).unwrap_or_default();
            let to = self.home().join("update");
            tokio::task::spawn_blocking(move || {
                if !guard::writable(&dir) {
                    return Err("安裝的資料夾需要系統管理員權限，請下載安裝檔更新".to_string());
                }
                std::fs::create_dir_all(&to).and_then(|_| std::fs::write(to.join("setup.exe"), data)).map_err(|e| format!("存不下更新檔：{e}"))
            }).await.map_err(|e| e.to_string())?
        }.await;
        drop(turn);
        if let Err(e) = work {
            self.up_set(|n| (n.phase, n.error) = ("found", Some(e.clone())));
            return Err(e);
        }
        self.up_set(|n| n.phase = "ready");
        if self.player.playing() || self.zones.playing() || self.ext.busy.any() { Ok(()) } else { self.up_go().await }
    }

    /// 叫起旁邊的程式，然後照平常的方式關閉。
    async fn up_go(self: &Arc<Self>) -> Result<()> {
        let r = self.up.ready.get().ok_or("沒有更新功能")?;
        let _turn = self.up.turn().ok_or("更新正在進行")?;
        let (v, f) = {
            let n = lock(&self.up.now);
            n.found.clone().filter(|_| n.phase == "ready").ok_or("還沒下載好")?
        };
        if self.scanning() {
            return Err("掃描進行中，完成後再更新".into());
        }
        if self.ext.busy.any() {
            return Err("備份或還原進行中，完成後再更新".into());
        }
        let home = std::path::absolute(self.home()).map_err(|e| e.to_string())?;
        let at = lib::now() as i64;
        let job = guard::Job::new(&home.join("update"), json!({
            "phase": "wait", "from": r.now.to_string(), "to": v.to_string(), "signature": f.signature, "at": at, "args": r.args, "data": home,
            "dir": r.exe.parent(), "exe": r.exe.file_name().and_then(|n| n.to_str()), "backup": home.join("backups").join("update").join(format!("{}-{at}", r.now)),
        }));
        let resume = self.player.resume();
        self.db.write(move |db| up_set(db, "resume", &resume)).await?;
        let exe = r.exe.clone();
        let begun = tokio::task::spawn_blocking(move || guard::begin(&job, &exe)).await.map_err(|e| e.to_string())?;
        if let Err(e) = begun {
            self.up_set(|n| n.error = Some(e.clone()));
            return Err(e);
        }
        self.up_set(|n| n.phase = "installing");
        self.quit();
        Ok(())
    }
}

impl Now {
    /// 已經找到或正在處理，不必再查。
    fn pending(&self) -> bool {
        !matches!(self.phase, "" | "idle")
    }
}

// ---------- 網址：只有本機的介面有 ----------

pub fn routes() -> Router<Ctx> {
    Router::new().route("/api/update", get(view).post(edit))
}

async fn view(State(app): State<Ctx>) -> Reply {
    ok(app.up_json())
}

async fn edit(State(app): State<Ctx>, body: Bytes) -> Reply {
    let b: Value = serde_json::from_slice(&body).map_err(bad)?;
    let conflict = |e: String| error(StatusCode::CONFLICT, e);
    match b["do"].as_str() {
        Some("check") => app.up_check().await.map_err(|e| error(StatusCode::BAD_GATEWAY, e))?,
        // 要下載一陣子，進度由即時狀態送出
        Some("get") => {
            if lock(&app.up.now).phase != "found" {
                return Err(conflict("沒有新版".into()));
            }
            let me = app.clone();
            tokio::spawn(async move {
                if let Err(e) = me.up_get().await {
                    crate::log(&format!("更新失敗：{e}"));
                }
            });
        }
        Some("go") => app.up_go().await.map_err(conflict)?,
        Some("seen") => app.up_set(|n| n.last = None),
        Some(_) => return Err(bad("do")),
        None => {
            let auto = b.get("auto").map(|v| v.as_bool().ok_or_else(|| bad("auto"))).transpose()?;
            let channel = b.get("channel").map(|v| v.as_str().and_then(Channel::parse).ok_or_else(|| bad("channel"))).transpose()?;
            if channel.is_some() && app.up.busy.load(Ordering::SeqCst) {
                return Err(conflict("更新正在進行".into()));
            }
            app.db.write(move |db| {
                auto.map_or(Ok(()), |on| up_set(db, "auto", &json!(on)))?;
                channel.map_or(Ok(()), |c| up_set(db, "channel", &json!(c.name())))
            }).await.map_err(internal)?;
            // 換了頻道，之前找到的就不算
            app.up_set(|n| if channel.is_some() { (n.phase, n.found, n.error) = ("idle", None, None) });
        }
    }
    ok(json!({"ok": true}))
}
