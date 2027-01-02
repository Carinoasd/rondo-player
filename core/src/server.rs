//! 本機伺服器：只聽 127.0.0.1，提供網頁介面、查詢與播放控制。
use crate::again::Again;
use crate::browse;
use crate::daily;
use crate::db::{lock, Db};
use crate::ext::net::{is_source_page, Web};
use crate::eq::{self, Eq, Set};
use crate::desk::Tray;
use crate::ext::Ext;
use crate::library as lib;
use crate::mute;
use crate::loudness::{self, Around, Desk, Level, Loudness, Mode, Pace};
use crate::playlist_api as lists;
use crate::outputs::Outputs;
use crate::player::{far, Host, Player, Sleep};
use crate::queue;
use crate::radio::{self, Seed};
use crate::power::Power;
use crate::search;
use crate::sofa;
use crate::remote::{self, Paired, Remote};
use crate::stream::Streams;
use crate::text::is_space;
use crate::zone::{self, Zones};
use crate::tint::Tints;
use crate::upkeep::{self, Upkeep};
use crate::works;
use axum::body::Bytes;
use axum::extract::ws::{Message, Utf8Bytes, WebSocket, WebSocketUpgrade};
use axum::extract::{DefaultBodyLimit, MatchedPath, Path as Seg, Query, Request, State};
use axum::http::{header, HeaderMap, HeaderValue, Method, StatusCode};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Extension, Router};
use rusqlite::{Connection, OptionalExtension};
use serde_json::{json, Map, Value};
use std::collections::{HashMap, HashSet};
use std::hash::{Hash, Hasher};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock, Weak};
use std::time::{Duration, Instant};
use tokio::net::TcpListener;
use tokio::sync::{broadcast, watch, Semaphore};
use tokio::time::sleep;

type Result<T> = std::result::Result<T, String>;

// ---------- 應用程式 ----------

#[derive(Clone)]
pub struct Config {
    pub data: PathBuf,
    pub mpv: PathBuf,
    pub null_audio: bool,
    /// 視窗關掉又沒在播放也沒在掃描，過這段時間自動結束
    pub idle_exit: Option<Duration>,
    /// 對外連線的方式；`Nowhere` 表示完全不連線
    pub web: Arc<dyn Web>,
    /// 手機遙控的連接埠，被占用時往後找；0 由系統指定
    pub remote_port: u16,
}

#[derive(Default)]
pub(crate) struct Radio {
    pub(crate) seed: Option<Seed>,
    pub(crate) title: String,
    /// 每首歌被選上的理由
    pub(crate) why: HashMap<i64, Value>,
    /// 佇列播完後自動接電台
    auto: bool,
    /// 換了電台或改播別的就加一，之前算到一半的結果作廢
    pub(crate) turn: u64,
    /// 使用者從這個電台拿掉的歌，不再放回來
    pub(crate) gone: Vec<i64>,
}

pub struct App {
    pub player: Arc<Player>,
    pub ext: Arc<Ext>,
    pub remote: Remote,
    pub away: crate::away::Job,
    pub loudness: Arc<Loudness>,
    outputs: Mutex<Outputs>,
    sofas: Mutex<Vec<sofa::Sofa>>,
    sofa_one: tokio::sync::Mutex<()>,
    /// 比較中：暫時不經過等化器，只調成一樣大聲。不存檔
    compare: AtomicBool,
    /// 各輸出裝置記住自己的音量
    each: AtomicBool,
    /// 補上的作曲與出自哪部動畫也送給網路播放機
    more: AtomicBool,
    pub tray: Tray,
    /// 使用者最後一次操作的時間，背景工作用來讓路
    used: Mutex<Instant>,
    /// 播放狀態有變
    pulse: watch::Sender<()>,
    pub streams: Streams,
    /// 給網路播放機拿音檔，選了播放機才開
    pub feed: crate::feed::Feed,
    pub zones: Zones,
    pub power: Power,
    pub(crate) alarm: crate::alarm::Alarm,
    pub(crate) scans_turn: Semaphore,
    me: Weak<App>,
    pub(crate) db: Arc<Db>,
    pub(crate) db_path: PathBuf,
    pub(crate) cache: PathBuf,
    pub(crate) port: u16,
    idle_exit: Option<Duration>,
    /// 內容，以及能不能送給手機
    events: broadcast::Sender<(Utf8Bytes, bool)>,
    sockets: AtomicUsize,
    /// 同時進行的查詢。一次湧入很多要求時排隊，不會各開一條連線與執行緒，把記憶體吃到上 GB
    readers: Semaphore,
    scan: Mutex<Map<String, Value>>,
    scanning: AtomicBool,
    pending: AtomicBool,
    pending_queue: AtomicBool,
    /// 上次把狀態送給畫面是什麼時候
    sent: Mutex<Instant>,
    /// 上次查過歌詞的曲目，換歌時才再查
    heard: AtomicI64,
    /// 檔案已經不在、還在播完的那首；換歌或停下來時才從佇列拿掉
    stale: AtomicI64,
    quit: watch::Sender<bool>,
    /// 專輯的曲風與音質，掃描後重算
    facets: Mutex<Option<Arc<HashMap<i64, Value>>>>,
    works: Mutex<Option<Arc<Vec<works::Work>>>>,
    index: Mutex<Option<Arc<radio::Index>>>,
    /// 最後建好的那一份。認同一首歌、找另一個版本時夠用，不必等重建
    last: Mutex<Option<Arc<radio::Index>>>,
    tints: Arc<Tints>,
    again: Again,
    /// 一次只有一個在補讀讀音
    reading: Arc<Mutex<()>>,
    pub(crate) radio: Mutex<Radio>,
    pub(crate) past: queue::Past,
    daily: Mutex<Option<(f64, (daily::Batch, daily::Batch))>>,
    search: Mutex<Option<Arc<search::Index>>>,
    tuning: AtomicBool,
    /// 音樂庫變過幾次；每次掃描完會加二，只拿來比有沒有變
    pub(crate) scans: AtomicUsize,
    pub(crate) eq: Mutex<Eq>,
    pub(crate) imports: lists::Imports,
    pub(crate) keep: Upkeep,
    /// 視窗的全螢幕開關；沒有視窗時（一般瀏覽器）由網頁自己處理
    pub full_screen: OnceLock<Box<dyn Fn(bool) + Send + Sync>>,
    pub shell: OnceLock<Box<dyn crate::shell::Shell>>,
    pub(crate) up: crate::update::Up,
    pub(crate) report: crate::report::Record,
    /// 開啟時沒有做成的事，使用者按了「知道了」才消失
    pub(crate) told: Mutex<Vec<String>>,
    health: crate::health::Health,
}

pub(crate) struct Work(Arc<App>, Option<crate::jobs::Job>);

impl Drop for Work {
    fn drop(&mut self) {
        self.1 = None;
        // 讓路的線上資料補齊接著做
        if !self.0.ext.busy.any() {
            self.0.ext.nudge();
        }
    }
}

struct Link(Weak<App>);

impl Host for Link {
    fn lookup(&self, id: i64) -> Result<(String, String)> {
        let app = self.0.upgrade().ok_or("已結束")?;
        app.db.read(|db| {
            db.query_row("SELECT path,ext FROM tracks WHERE id=?", [id], |r| Ok((crate::cue::real(&r.get::<_, String>(0)?).to_string(), r.get(1)?))).optional().map_err(|e| e.to_string())
        })?.ok_or_else(|| "找不到這首歌".into())
    }

    fn cut(&self, id: i64) -> Result<Option<(f64, Option<f64>)>> {
        self.0.upgrade().ok_or("已結束")?.db.read(|db| {
            let path: Option<String> = db.query_row("SELECT path FROM tracks WHERE id=?", [id], |r| r.get(0)).optional().map_err(|e| e.to_string())?;
            let path = path.ok_or("找不到這首歌")?;
            let cut = crate::cue::of(db, &path)?;
            // 音樂庫正在更新，查不到起訖時不能播成整個檔案
            if cut.is_none() && crate::cue::is_part(&path) { Err("找不到這首歌".into()) } else { Ok(cut) }
        })
    }

    fn root(&self, path: &str) -> Option<std::path::PathBuf> {
        let path = std::path::Path::new(path);
        self.0.upgrade()?.folders().ok()?.into_iter().map(std::path::PathBuf::from).filter(|r| path.starts_with(r)).max_by_key(|r| r.as_os_str().len())
    }

    fn length(&self, id: i64) -> Option<f64> {
        self.0.upgrade()?.db.read(|db| {
            db.query_row("SELECT dur FROM tracks WHERE id=? AND ext IN ('aac','mpc','mka') AND dur>0", [id], |r| r.get(0)).optional().map_err(|e| e.to_string())
        }).ok()?
    }

    fn barred(&self, path: &str) -> Option<&'static str> {
        let why = self.0.upgrade()?.db.read(|db| {
            db.query_row("SELECT json_extract(tags,'$.err') FROM files WHERE path=? AND CASE WHEN json_valid(tags) THEN json_extract(tags,'$.ok')=0 END", [path], |r| r.get::<_, Option<String>>(0)).optional().map_err(|e| e.to_string())
        }).ok()??;
        // 其他的是看不懂的：播放核心可能認得，但我們沒辦法知道裡面有沒有版權鎖
        Some(crate::tags::REASONS.into_iter().find(|r| Some(*r) == why.as_deref()).unwrap_or(crate::player::UNKNOWN))
    }

    fn changed(&self, queue: bool) {
        if let Some(app) = self.0.upgrade() {
            app.changed(queue);
        }
    }

    fn played(&self, id: i64) {
        if let Some(app) = self.0.upgrade() {
            let at = lib::now();
            let me = app.clone();
            app.db.post(move |db| {
                lib::played(db, id, at)?;
                if crate::playlist::heard(db, id)? {
                    me.broadcast(&json!({"type": "pl"}));
                }
                me.broadcast(&json!({"type": "played"}));
                Ok(())
            });
            app.count(id);
            // 之後被強制結束的話，重開後不會再算一次
            app.keep_place();
            if app.player.home() != app.player.device() {
                app.report.heard();
            }
        }
    }

    fn level(&self, at: Around, last: Option<&Level>) -> Option<Level> {
        let app = self.0.upgrade()?;
        let mode = app.loudness.mode();
        app.db.read(|db| loudness::level(db, mode, at, last)).unwrap_or_else(|e| {
            crate::log(&format!("音量平衡：{e}"));
            None
        })
    }

    fn filter(&self, device: &str, id: Option<i64>, level: Option<&mut Level>) -> Option<String> {
        let app = self.0.upgrade()?;
        let eq = lock(&app.eq).active(device).cloned();
        let level = level.map(|l| {
            l.over = eq.as_ref().map_or(0.0, |s| (s.preamp() + s.peak()).max(0.0));
            l.stage()
        });
        let bypass = app.compare.load(Ordering::SeqCst);
        let eq = eq.as_ref().map(|s| if bypass { format!("volume=volume={:.3}dB:precision=double", s.matched()) } else { s.stage() });
        let out = lock(&app.outputs).get(device);
        let sofa = out.sofa.and_then(|n| app.speakers(n, id));
        let cross = if sofa.is_some() { None } else { eq::cross(out.cross) };
        let (rate, sofa) = sofa.unzip();
        // 要升頻的歌先決定升到多少：交叉饋送收什麼都可以，ffmpeg 選不出來就整串都不套用
        let rate = rate.or_else(|| cross.as_ref().and_then(|_| eq::lift(app.song_rate(id?)?.0?)));
        let stages: Vec<String> = level.into_iter().chain(eq).chain(cross).chain(sofa).collect();
        eq::link(&stages, rate)
    }

    fn broke(&self) {
        if let Some(app) = self.0.upgrade() {
            app.health.broke();
        }
    }

    fn album(&self, id: i64) -> Option<i64> {
        let app = self.0.upgrade()?;
        app.db.read(|db| db.query_row(&format!("SELECT {} FROM tracks t WHERE t.id=?", lib::HOME), [id], |r| r.get(0)).optional().map_err(|e| e.to_string())).ok().flatten().flatten()
    }

    fn heard(&self, id: i64) -> Option<f64> {
        let app = self.0.upgrade()?;
        let at: Option<f64> = app.db.read(|db| db.query_row("SELECT max(p.at) FROM plays p JOIN tracks t ON t.path=p.path WHERE t.id=?", [id], |r| r.get(0)).map_err(|e| e.to_string())).ok()?;
        at.map(|t| lib::now() - t)
    }

    fn source(&self) -> Option<Arc<dyn far::Source>> {
        Some(Arc::new(Shelf { app: self.0.clone(), asking: Arc::default() }))
    }
}

/// 送給播放機、標籤裡沒有的：LUMIN 的 App 也看得到。
#[derive(Default)]
struct More {
    composers: Vec<String>,
    /// 接在專輯名稱後面，整張專輯的每一首都一樣
    album: String,
}

/// 播放機的音檔由 `feed.rs` 給，歌名與封面從音樂庫來。
struct Shelf {
    app: Weak<App>,
    /// 正在問的資料夾。斷線的網路資料夾問一次可能卡二十幾秒，同時只問一次
    asking: Arc<Mutex<Option<String>>>,
}

impl Shelf {
    /// 讀不到 `id`：是整個音樂資料夾連不到，還是只有這一首。
    async fn cut_off(&self, app: &Arc<App>, id: i64) -> bool {
        let path = app.query(move |db| db.query_row("SELECT path FROM tracks WHERE id=?", [id], |r| r.get::<_, String>(0)).optional().map_err(|e| e.to_string())).await.ok().flatten();
        let Some(path) = path else { return false };
        let roots = app.folders().unwrap_or_default();
        let Some(root) = roots.into_iter().filter(|r| lib::within(&path, r)).max_by_key(String::len) else { return false };
        {
            let mut a = lock(&self.asking);
            if a.as_ref() == Some(&root) {
                return true;
            }
            *a = Some(root.clone());
        }
        // 用自己的執行緒：結束程式時不必等它
        let (tell, told) = tokio::sync::oneshot::channel();
        let asking = self.asking.clone();
        std::thread::spawn(move || {
            let there = std::fs::read_dir(&root).is_ok();
            *lock(&asking) = None;
            let _ = tell.send(there);
        });
        !matches!(tokio::time::timeout(Duration::from_secs(5), told).await, Ok(Ok(true)))
    }
}

impl far::Source for Shelf {
    fn open(&self, to: std::net::IpAddr, accept: Vec<String>) -> far::Later<'_, Result<()>> {
        Box::pin(async move {
            let app = self.app.upgrade().ok_or("已結束")?;
            app.feed.open(&app, to, &accept).await?;
            let me = self.app.clone();
            tokio::spawn(async move {
                // 剛連上，先讓它做正事
                sleep(Duration::from_secs(2)).await;
                if let Some(app) = me.upgrade() {
                    crate::report::ask_model(&app).await;
                }
            });
            Ok(())
        })
    }

    fn close(&self) {
        if let Some(app) = self.app.upgrade() {
            app.feed.close();
        }
    }

    fn base(&self) -> Option<String> {
        self.app.upgrade()?.feed.base()
    }

    fn song(&self, id: i64) -> far::Later<'_, std::result::Result<far::Song, far::Miss>> {
        Box::pin(async move {
            let bad = |e: String| far::Miss::Bad(e);
            let app = self.app.upgrade().ok_or("已結束".to_string()).map_err(bad)?;
            let f = match app.feed.song(&app, id).await {
                Ok(f) => f,
                Err(_) if self.cut_off(&app, id).await => return Err(far::Miss::Gone("連不到這個資料夾".into())),
                // 資料夾還在，只是慢：硬碟正在醒來
                Err(e) if e == "硬碟沒有回應" => return Err(far::Miss::Gone(e)),
                Err(e) => return Err(bad(e)),
            };
            let me = app.clone();
            let (t, whole, part, more) = app.query(move |db| {
                let t = lib::tracks_by_id(db, &[id])?.into_iter().next().unwrap_or_default();
                let whole = db.query_row("SELECT artist FROM albums WHERE id=?", [t["album_id"].as_i64()], |r| r.get::<_, Option<String>>(0)).optional().map_err(|e| e.to_string())?;
                let path: Option<String> = db.query_row("SELECT path FROM tracks WHERE id=?", [id], |r| r.get(0)).optional().map_err(|e| e.to_string())?;
                let more = if me.more.load(Ordering::SeqCst) { me.more_of(db, id, &t).unwrap_or_default() } else { More::default() };
                Ok((t, whole.flatten().unwrap_or_default(), path.is_some_and(|p| crate::cue::is_part(&p)), more))
            }).await.map_err(bad)?;
            let text = |k: &str| t[k].as_str().unwrap_or_default().to_string();
            let role = |r: &str| t["credits"].as_array().into_iter().flatten().filter(|c| c["role"] == r).filter_map(|c| c["name"].as_str().map(str::to_string)).collect::<Vec<_>>();
            let s = &f.sent;
            let known = |n: u32| Some(n).filter(|n| *n > 0);
            let (mut composers, mut sent) = (role("composer"), s.json());
            if composers.is_empty() {
                composers = more.composers;
            }
            sent["why"] = json!(crate::signal::reason(s, part));
            let track = lumin::Track {
                url: f.url, mime: f.mime.into(), title: text("title"), artists: Some(text("artist")).filter(|a| !a.is_empty()).into_iter().collect(), album_artist: whole, album: text("album") + &more.album,
                composers, art: f.cover.unwrap_or_default(), seconds: Some(f.dur), number: t["no"].as_u64().and_then(|n| n.try_into().ok()), size: f.size, rate: known(s.rate), bits: known(s.bits), channels: known(s.channels),
            };
            Ok(far::Song { track, sent })
        })
    }

    fn fresh(&self) -> far::Later<'_, ()> {
        Box::pin(async move {
            if let Some(app) = self.app.upgrade() {
                app.feed.renew(&app).await;
            }
        })
    }

    fn ahead(&self, ids: Vec<i64>) {
        if let Some(app) = self.app.upgrade() {
            tokio::spawn(async move { app.feed.ahead(&app, &ids).await });
        }
    }

    fn asked(&self) -> Option<u64> {
        Some(self.app.upgrade()?.feed.asked())
    }

    fn whose(&self, url: &str) -> Option<i64> {
        let base = far::Source::base(self)?;
        let (token, file) = url.strip_prefix(&base)?.strip_prefix('/')?.split_once('/')?;
        // 重新選過之後，它手上以前的清單拿不到檔案了，不算我們的
        file.split_once('.')?.0.parse().ok().filter(|_| self.app.upgrade().is_some_and(|a| a.feed.ours(token)))
    }

    fn awake(&self, on: bool) {
        if let Some(app) = self.app.upgrade() {
            app.power.far(on);
        }
    }
}

/// 背景分析看得到的部分。
struct Quiet {
    app: Weak<App>,
    rt: tokio::runtime::Handle,
    told: Mutex<Option<Instant>>,
}

impl Desk for Quiet {
    fn pace(&self, urgent: bool) -> Pace {
        let Some(app) = self.app.upgrade() else { return Pace::Quit };
        if app.ext.busy.any() || lock(&app.used).elapsed() < Duration::from_secs(3) {
            Pace::Stop
        } else if !app.player.playing() {
            // 手機聽的歌也是從同一顆硬碟讀的
            if app.zones.playing() { Pace::Stop } else { Pace::Go(60e6) }
        } else if urgent {
            Pace::Go(8e6)
        } else {
            Pace::Stop
        }
    }

    /// 使用者正盯著進度條，所以操作中也算；只有播放自己還沒讀到聲音時讓開。
    fn now(&self) -> Pace {
        let Some(app) = self.app.upgrade() else { return Pace::Quit };
        if app.player.starving() { Pace::Stop } else { Pace::Go(60e6) }
    }

    /// 不急的事：沒有人在聽、一分鐘沒有人用、插著電才做。
    fn spare(&self) -> Pace {
        let Some(app) = self.app.upgrade() else { return Pace::Quit };
        match self.pace(false) {
            Pace::Go(_) if lock(&app.used).elapsed() > Duration::from_secs(60) && !crate::power::on_battery() => Pace::Go(20e6),
            Pace::Quit => Pace::Quit,
            _ => Pace::Stop,
        }
    }

    fn waved(&self, id: i64) {
        if let Some(app) = self.app.upgrade() {
            app.broadcast(&json!({"type": "wave", "id": id}));
        }
    }

    fn upcoming(&self) -> Vec<i64> {
        let Some(app) = self.app.upgrade() else { return Vec::new() };
        let (ids, at) = app.player.queue();
        // 還沒開始播時，目前這首也算
        let from = (at + i64::from(app.player.playing())).max(0) as usize;
        ids.into_iter().skip(from).take(3).collect()
    }

    fn changed(&self, done: bool) {
        let Some(app) = self.app.upgrade() else { return };
        let tell = {
            let mut t = lock(&self.told);
            let c = app.loudness.status();
            let tell = !done || c["done"] == c["total"] || t.is_none_or(|t| t.elapsed() >= Duration::from_millis(500));
            if tell {
                *t = Some(Instant::now());
            }
            tell
        };
        self.rt.spawn(async move {
            if let Err(e) = app.player.relevel().await {
                crate::log(&format!("音量平衡：{e}"));
            }
            if tell {
                app.tell_loudness();
            }
        });
    }
}

/// 執行到結束為止。還原備份時從頭再開一次，網址不變。`ports` 依序試，0 是任選一個；`ready` 每次開好時呼叫。
pub fn serve(c: Config, ports: &[u16], ready: impl Fn(&Arc<App>, u16)) -> Result<()> {
    let mut ports = ports.to_vec();
    loop {
        // 每次用新的 runtime：丟掉舊的，還留著的連線與背景工作才會全部放開資料庫
        let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().map_err(|e| e.to_string())?;
        let again = rt.block_on(async {
            let mut last = String::new();
            let mut listener = None;
            for p in &ports {
                match TcpListener::bind(("127.0.0.1", *p)).await {
                    Ok(l) => { listener = Some(l); break; }
                    Err(e) => last = format!("連接埠 {p} 無法使用：{e}"),
                }
            }
            let listener = listener.ok_or(last)?;
            let port = listener.local_addr().map_err(|e| e.to_string())?.port();
            let app = App::start(c.clone(), port).await?;
            ready(&app, port);
            app.run(listener).await?;
            Ok::<_, String>(app.restarting().then_some(port))
        })?;
        // 資料夾視窗還開著、或網路磁碟沒有回應時，不要一直等
        rt.shutdown_timeout(Duration::from_secs(10));
        let Some(port) = again else { return Ok(()) };
        ports = vec![port];
        crate::log("用還原的資料重新啟動");
    }
}

/// 線上資料抓到新的別名後，多久才放進搜尋。
const RESPELL: Duration = Duration::from_secs(600);

/// 搜尋索引，連同讀音。
fn spelt(db: &Connection, works: Arc<Vec<works::Work>>) -> Result<search::Index> {
    let r = crate::romaji::readings(db)?;
    Ok(search::Index::of(db, works)?.spelt(&search::Readings { people: r.people, albums: r.albums, tracks: r.tracks, key: crate::romaji::key }))
}

/// 說過不播的馬上拿掉，其他的當天不變；主要版本沒接上時列放得出來的那一份。
fn shown(app: &App, db: &Connection, (new, old): &(daily::Batch, daily::Batch)) -> Result<Value> {
    let mut less = mute::tracks(db, f64::MAX)?;
    app.last(db)?.along(&mut less);
    let away = app.away();
    let full = |l: &daily::Batch| -> Result<Vec<Value>> {
        let mut l: daily::Batch = l.iter().filter(|x| !less.contains(&x.0)).cloned().collect();
        if !away.is_empty() {
            app.last(db)?.at_hand(db, &away, &mut l)?;
        }
        let why: HashMap<i64, &Value> = l.iter().filter(|x| !less.contains(&x.0)).map(|x| (x.0, &x.1)).collect();
        let ids: Vec<i64> = l.iter().map(|x| x.0).filter(|i| why.contains_key(i)).collect();
        let mut out = lib::tracks_by_id(db, &ids)?;
        out.iter_mut().for_each(|t| t["why"] = t["id"].as_i64().and_then(|i| why.get(&i)).map_or(Value::Null, |w| (*w).clone()));
        Ok(out)
    };
    Ok(json!({"new": full(new)?, "old": full(old)?}))
}

impl App {
    /// 開啟資料庫並啟動 mpv。打不開是因為資料庫損壞時，修好再試一次。
    pub async fn start(c: Config, port: u16) -> Result<Arc<Self>> {
        match Self::open(c.clone(), port).await {
            Err(e) if crate::backup::mend::look(&c.data) => {
                crate::log(&format!("無法開啟：{e}"));
                Self::open(c, port).await.map_err(|again| if again == e { e } else { format!("{e}；{again}") })
            }
            r => r,
        }
    }

    /// 這次開啟時備份的情形裡，之後還要知道的。
    fn keep_notes(path: &std::path::Path, lost: Option<crate::backup::Info>, kept: std::result::Result<Option<&std::path::Path>, &String>, told: &mut Vec<String>) -> Result<()> {
        use crate::backup::{upgrades, LATE, LOST};
        let db = lib::open(path)?;
        if let Some(b) = lost {
            lib::kv_set(&db, LOST, &json!({"path": b.path.to_string_lossy(), "at": b.created}))?;
        }
        if let Some((_, at)) = crate::backup::missing(&db) {
            told.insert(0, format!("找不到原本的音樂庫，所以現在是空的。最近的備份是 {} 的，可以還原", crate::report::local(&db, at as f64, "%Y-%m-%d %H:%M")));
        }
        let mut late: Vec<i64> = lib::kv_get(&db, LATE).and_then(|v| serde_json::from_value(v).ok()).unwrap_or_default();
        match kept {
            Err(_) if !late.contains(&0) => late.push(0),
            Ok(Some(file)) if late.contains(&0) => {
                late.retain(|t| *t != 0);
                late.extend(path.parent().map(upgrades).unwrap_or_default().iter().find(|b| b.path == file).map(|b| b.created));
                told.push("上次沒做成的升級前備份，這次補做好了。裡面是更新之後的資料，不是更新之前的".into());
            }
            _ => return Ok(()),
        }
        lib::kv_set(&db, LATE, &json!(late))
    }

    async fn open(c: Config, port: u16) -> Result<Arc<Self>> {
        let began = Instant::now();
        let cache = c.data.join("covers");
        std::fs::create_dir_all(&cache).map_err(|e| crate::trouble::folder(&c.data, &e))?;
        let db_path = c.data.join("library.db");
        // 沒有做成的事，視窗開好之後要說
        let mut told: Vec<String> = Vec::new();
        if let Err(e) = crate::backup::mend::run(&c.data) {
            told.push(format!("音樂庫的資料庫有損壞，沒有修好，資料維持原樣：{e}"));
            crate::log(&format!("沒有修復，資料維持原樣：{e}"));
        }
        // 要還原的備份在這裡換上：還沒有任何連線，記憶體裡也沒有舊的狀態
        match crate::backup::apply(&c.data) {
            Ok(Some(r)) => {
                if !r.external {
                    told.push("備份已還原，但線上資料的手動配對還沒有還原，下次開啟時會再試".into());
                }
                crate::log(&format!("已還原備份，還原前的資料在 {}", r.before.map(|p| p.display().to_string()).unwrap_or_default()));
            }
            Ok(None) => {}
            Err(e) => {
                told.push(format!("沒有還原，資料沒有變動：{e}"));
                crate::log(&format!("還原備份失敗，資料維持原樣：{e}"));
            }
        }
        let lost = crate::backup::lost(&c.data);
        let kept = lib::upgrade(&db_path);
        match &kept {
            Ok(Some(to)) => crate::log(&format!("已備份舊的音樂庫：{}", to.display())),
            Ok(None) => {}
            Err(e) => {
                told.push(format!("升級前的備份沒有做成，下次開啟時會再試：{e}"));
                crate::log(&format!("備份音樂庫失敗，下次再試：{e}"));
            }
        }
        let ext_open = |db: &Arc<Db>| Ext::open(&db_path, &cache, db.clone(), c.web.clone(), 1.0, true);
        // 先開外部資料：檔案壞掉時在這裡就換新的，音樂庫的連線才附加得上
        drop(crate::ext::store::Store::open(&db_path)?);
        let db = Arc::new(Db::open(db_path.clone()).map_err(|e| format!("無法開啟音樂庫：{e}"))?);
        if let Err(e) = Self::keep_notes(&db_path, lost, kept.as_ref().map(Option::as_deref), &mut told) {
            crate::log(&format!("沒有記下備份的情形：{e}"));
        }
        // 使用者按「知道了」之前，不論關掉幾次都要說
        if let Some(at) = db.read(|db| Ok(lib::kv_get(db, crate::backup::TOLD).and_then(|v| v.as_f64()).map(|at| crate::report::local(db, at, "%Y-%m-%d %H:%M"))))? {
            told.insert(0, format!("已還原 {at} 的備份。要換回還原前的資料，在設定的備份清單找「還原前」"));
        }
        let ext = ext_open(&db)?;
        let loudness = Loudness::open(db.clone(), c.mpv.clone())?;
        let tray = Tray::load(db.read(|db| Ok(lib::kv_get(db, "desk")))?);
        let (saved, eq, outputs, phones, tuned) = db.read(|db| {
            let r = lib::kv_get(db, "radio").unwrap_or_default();
            let seed = Seed::load(&r["seed"]);
            let title = seed.map(|s| s.title(db)).transpose()?.flatten();
            let why = r["why"].as_object().into_iter().flatten().filter_map(|(k, v)| Some((k.parse().ok()?, v.clone()))).collect();
            let r = Radio { seed: seed.filter(|_| title.is_some()), title: title.unwrap_or_default(), why, auto: r["auto"] == true, turn: 0,
                gone: r["gone"].as_array().into_iter().flatten().filter_map(Value::as_i64).collect() };
            Ok((lib::kv_get(db, "player"), Eq::load(&lib::kv_get(db, "eq").unwrap_or_default()), Outputs::load(&lib::kv_get(db, "outputs").unwrap_or_default()), lib::kv_get(db, "remote"), r))
        })?;
        let each = db.read(|db| Ok(lib::kv_get(db, "volume_each")))? == Some(json!(true));
        let more = db.read(|db| Ok(lib::kv_get(db, "far_more")))? != Some(json!(false));
        // 算好的響應只是暫存，每次重新做
        let _ = std::fs::remove_dir_all(db_path.with_file_name("sofa"));
        let sofas = sofa::load(&db.read(|db| Ok(lib::kv_get(db, "sofa")))?.unwrap_or_default());
        let streams = Streams::new(&c.data, c.mpv.clone())?;
        crate::leap::home(&c.data);
        let feed = crate::feed::Feed::new(&c.data, c.mpv.clone());
        let zones = Zones::open(&db).await?;
        let power = Power::new(db.read(|db| Ok(lib::kv_get(db, "ph_awake")))? == Some(json!(true)));
        let alarm = db.read(|db| Ok(crate::alarm::Alarm::load(db)))?;
        let (keep, inbox) = Upkeep::new();
        let app = Arc::new_cyclic(|me: &Weak<App>| Self {
            player: Player::new(c.mpv, Arc::new(Link(me.clone())), saved.as_ref(), c.null_audio),
            ext,
            remote: Remote::new(phones, c.remote_port),
            away: Default::default(),
            loudness,
            outputs: Mutex::new(outputs),
            sofas: Mutex::new(sofas),
            sofa_one: Default::default(),
            compare: AtomicBool::new(false),
            each: AtomicBool::new(each),
            more: AtomicBool::new(more),
            tray,
            used: Mutex::new(Instant::now()),
            pulse: watch::channel(()).0,
            streams,
            feed,
            zones,
            power,
            me: me.clone(),
            db,
            again: Again::new(db_path.clone()),
            db_path,
            tints: Tints::new(&cache),
            cache,
            port,
            idle_exit: c.idle_exit,
            events: broadcast::channel(256).0,
            sockets: AtomicUsize::new(0),
            readers: Semaphore::new(crate::db::IDLE),
            scan: Mutex::new(Map::from_iter([("running".to_string(), json!(false))])),
            scanning: AtomicBool::new(false),
            pending: AtomicBool::new(false),
            pending_queue: AtomicBool::new(false),
            sent: Mutex::new(Instant::now()),
            heard: AtomicI64::new(-1),
            stale: AtomicI64::new(-1),
            quit: watch::channel(false).0,
            facets: Mutex::default(),
            works: Mutex::default(),
            index: Mutex::default(),
            last: Mutex::default(),
            daily: Mutex::default(),
            search: Mutex::default(),
            radio: Mutex::new(tuned),
            past: Default::default(),
            tuning: AtomicBool::new(false),
            scans: AtomicUsize::new(0),
            reading: Arc::default(),
            eq: Mutex::new(eq),
            imports: Default::default(),
            full_screen: OnceLock::new(),
            alarm,
            scans_turn: Semaphore::new(1),
            shell: OnceLock::new(),
            up: Default::default(),
            report: Default::default(),
            told: Mutex::new(told),
            health: Default::default(),
            keep,
        });
        if let Some(q) = app.db.read(|db| Ok(lib::kv_get(db, "queue")))? {
            let ids: Vec<i64> = q["ids"].as_array().into_iter().flatten().filter_map(Value::as_i64).collect();
            let alive = if ids.is_empty() { HashSet::new() } else { app.db.read(all_ids)? };
            // 不在的略過；目前這首不在時停在它後面那首
            let index = q["index"].as_i64().unwrap_or(-1);
            let before = ids.iter().take(index.max(0) as usize).filter(|i| alive.contains(i)).count() as i64;
            let left: Vec<i64> = ids.into_iter().filter(|i| alive.contains(i)).collect();
            app.player.restore(left, if index < 0 { -1 } else { before });
            *lock(&app.past.name) = app.db.read(|db| Ok(lib::kv_get(db, "queue_name")))?.as_ref().and_then(Value::as_str).unwrap_or_default().into();
        }
        // 首頁最先：剛打開時畫面馬上就要。後面的都會跟它搶，還會寫入，讓算好的作廢
        let me = app.clone();
        let (tell, ready) = tokio::sync::oneshot::channel::<()>();
        tokio::task::spawn_blocking(move || {
            if let Err(e) = me.db.read(|db| me.front(db)) {
                crate::log(&format!("首頁失敗：{e}"));
            }
            // 接著是搜尋，不等下面的寫入
            if !me.scanning() {
                let _ = me.db.read(|db| me.searcher(db));
            }
            // 上次掃描完還沒整理就關掉，或用指令列工具掃描過
            let it = me.clone();
            me.db.post(move |db| { it.relink(db); Ok(()) });
            me.teach();
            drop(tell);
        });
        let me = app.clone();
        tokio::task::spawn_blocking(move || {
            for f in [me.db_path.clone(), crate::ext::store::path_for(&me.db_path)] {
                crate::db::warm(&f, || me.quitting());
            }
        });
        // 上次播到哪裡。留著不清：馬上又關掉時，下次還要用
        if let Some(at) = app.db.read(|db| Ok(crate::update::up_get(db, "resume")))? {
            app.player.resume_from(&at);
        }
        app.player.far.load(&app.db.read(|db| Ok(lib::kv_get(db, "far")))?.unwrap_or_default());
        app.player.begin();
        let me = Arc::downgrade(&app);
        let (rt, soon) = (tokio::runtime::Handle::current(), Arc::new(AtomicBool::new(false)));
        app.ext.listen(Box::new(move |m| if let Some(app) = me.upgrade() {
            // 新的別名一筆一筆進來，隔一段時間才一起放進搜尋
            if m["kind"] == "person" && !soon.swap(true, Ordering::SeqCst) {
                let (me, soon) = (me.clone(), soon.clone());
                rt.spawn(async move {
                    tokio::time::sleep(RESPELL).await;
                    soon.store(false, Ordering::SeqCst);
                    let _ = tokio::task::spawn_blocking(move || if let Some(app) = me.upgrade() { app.respell() }).await;
                });
            }
            if m["kind"] == "cast" {
                app.rematch();
            }
            app.broadcast(&m);
        }));
        // 規則改過、還原過備份的，開好之後在背景重新對一次
        let late = Arc::downgrade(&app);
        tokio::spawn(async move {
            sleep(Duration::from_secs(6)).await;
            if let Some(app) = late.upgrade() {
                let _ = tokio::task::spawn_blocking(move || if app.ext.songs_due() { app.rematch() }).await;
            }
        });
        let quiet = Quiet { app: Arc::downgrade(&app), rt: tokio::runtime::Handle::current(), told: Mutex::default() };
        // 這幾樣一開始都要翻遍資料庫，和首頁、搜尋搶；等它們好了才開始，但不會一直等
        let late = Arc::downgrade(&app);
        tokio::spawn(async move {
            let _ = tokio::time::timeout(Duration::from_secs(3), ready).await;
            if let Some(app) = late.upgrade().filter(|a| !a.quitting()) {
                app.ext.go();
                app.loudness.start(Box::new(quiet));
                app.read_sorts();
            }
        });
        app.report.started(began.elapsed());
        upkeep::start(&app, inbox);
        Ok(app)
    }

    /// 提供服務，直到 `quit` 被呼叫或閒置結束。
    pub async fn run(self: &Arc<Self>, listener: TcpListener) -> Result<()> {
        let ticker = tokio::spawn(self.clone().tick());
        remote::start(self).await;
        let updates = tokio::spawn(self.clone().up_run());
        let alarm = tokio::spawn(crate::alarm::watch(Arc::downgrade(self)));
        // 上次掃到一半就關掉的接著掃；連續幾次都沒掃完就等使用者按
        if self.db.read(|db| Ok(up_tries(db)))? % 3 != 0 {
            self.run_scan(false);
        }
        let mut quit = self.quit.subscribe();
        let r = tokio::select! {
            r = async { axum::serve(listener, self.clone().router()).await } => r.map_err(|e| e.to_string()),
            _ = quit.wait_for(|q| *q) => Ok(()),
            e = self.player.broken() => Err(e),
        };
        ticker.abort();
        updates.abort();
        alarm.abort();
        remote::close(self);
        // 還給它檔案的時候先叫它停；檔案先斷的話，它會一首一首跳過去
        self.player.far_quit().await;
        self.streams.stop();
        self.feed.close();
        self.ext.stop();
        self.loudness.stop();
        self.quit.send_replace(true);
        remote::settle(self).await;
        // 還原備份要等它放開檔案；平常結束時，沒有回應的磁碟不能把程式卡住
        // 用自己的執行緒等，不用 spawn_blocking：那樣執行環境收掉時還是會等它
        let (me, most) = (self.clone(), if self.restarting() { 60 } else { 5 });
        let (done, wait) = tokio::sync::oneshot::channel();
        std::thread::spawn(move || {
            me.keep.stop();
            drop(lock(&me.reading)); // 還原時不能有人還開著資料庫
            let _ = done.send(());
        });
        let _ = tokio::time::timeout(Duration::from_secs(most), wait).await;
        // 佇列有還沒寫進去的變動才寫；沒有還原成功的舊佇列不能被空的蓋掉
        self.save(self.pending_queue.swap(false, Ordering::SeqCst));
        self.keep_place();
        self.player.stop().await;
        // 等寫入執行緒做完，最愛與佇列不會遺失
        let _ = self.db.write(|_| Ok(())).await;
        r
    }

    pub fn quit(&self) {
        self.keep.stay(false);
        self.quit.send_replace(true);
    }

    /// 用準備好的備份重新開始。使用者已經要結束時照他的，下次開啟再還原。
    pub(crate) fn restart(&self) {
        if !self.quitting() {
            self.keep.stay(true);
            self.quit.send_replace(true);
        }
    }

    pub(crate) fn leaving(&self) -> watch::Receiver<bool> {
        self.quit.subscribe()
    }

    pub(crate) fn pulse(&self) -> watch::Receiver<()> {
        self.pulse.subscribe()
    }

    pub(crate) fn cover_file(&self, hash: &str) -> PathBuf {
        self.cache.join(format!("{hash}_l.jpg"))
    }

    /// 使用者正在操作。
    pub(crate) fn touch(&self) {
        *lock(&self.used) = Instant::now();
    }

    fn tell_loudness(&self) {
        let mut v = self.loudness.status();
        v["type"] = json!("loudness");
        self.broadcast(&v);
    }

    pub fn sockets(&self) -> usize {
        self.sockets.load(Ordering::SeqCst)
    }

    pub(crate) async fn query<T: Send + 'static>(self: &Arc<Self>, f: impl FnOnce(&Connection) -> Result<T> + Send + 'static) -> Result<T> {
        let me = self.clone();
        let _turn = self.readers.acquire().await.map_err(|e| e.to_string())?;
        tokio::task::spawn_blocking(move || me.db.read(f)).await.map_err(|e| e.to_string())?
    }

    /// 整份的回答；資料沒有變過就給上次的。掃描途中一直在變，不留。
    async fn same<T: Into<Value>>(self: &Arc<Self>, key: String, f: impl FnOnce(&Self, &Connection) -> Result<T> + Send + 'static) -> Reply {
        let me = self.clone();
        let data = self.query(move |db| me.same_now(&key, db, f)).await.map_err(internal)?;
        Ok(kept(data))
    }

    fn front(&self, db: &Connection) -> Result<Bytes> {
        self.same_now("home", db, |_, db| browse::home(db))
    }

    fn same_now<T: Into<Value>>(&self, key: &str, db: &Connection, f: impl FnOnce(&Self, &Connection) -> Result<T>) -> Result<Bytes> {
        let _one = self.again.turn(key);
        let mark = if self.scanning() { None } else { Some(self.again.mark(key, self.scans.load(Ordering::SeqCst), self.ext.busy.done())?) };
        if let Some(b) = mark.and_then(|m| self.again.get(key, m)) {
            return Ok(b);
        }
        let b = Bytes::from(f(self, db)?.into().to_string());
        if let Some(m) = mark {
            self.again.put(key.into(), m, b.clone());
        }
        Ok(b)
    }

    // ---- 即時狀態 ----

    pub(crate) fn broadcast(&self, msg: &Value) {
        // 掃描的訊息可能帶有資料夾名稱，設定的變動也和手機無關
        let open = matches!(msg["type"].as_str(), Some("state" | "pos" | "ext" | "pl" | "library" | "wave" | "played" | "outputs"));
        let _ = self.events.send((msg.to_string().into(), open));
    }

    fn save(&self, full: bool) {
        let settings = self.player.settings();
        self.db.post(move |db| lib::kv_set(db, "player", &settings));
        if full {
            let ((ids, index), name) = (self.player.queue(), lock(&self.past.name).clone());
            self.db.post(move |db| lib::kv_set(db, "queue", &json!({"ids": ids, "index": index})));
            self.db.post(move |db| lib::kv_set(db, "queue_name", &json!(name)));
        }
    }

    /// 記住播到哪一秒，下次開啟停在那裡。
    fn keep_place(&self) {
        let at = self.player.resume();
        self.db.post(move |db| crate::update::up_set(db, "resume", &at));
        self.db.post(self.health.take());
    }

    pub(crate) fn changed(&self, queue: bool) {
        if queue {
            self.pending_queue.store(true, Ordering::SeqCst);
        }
        if self.pending.swap(true, Ordering::SeqCst) {
            return;
        }
        let Some(me) = self.me.upgrade() else { return };
        // 靜了一陣子之後的第一個多半是使用者剛按的，早點讓畫面跟上；一直在變時才等久一點，合成一則
        let wait = if lock(&self.sent).elapsed() > Duration::from_millis(200) { 12 } else { 40 };
        tokio::spawn(async move {
            sleep(Duration::from_millis(wait)).await;
            *lock(&me.sent) = Instant::now();
            me.pending.store(false, Ordering::SeqCst);
            let full = me.pending_queue.swap(false, Ordering::SeqCst);
            me.save(full);
            me.follow();
            me.tune();
            let msg = me.snapshot(full).await;
            me.broadcast(&msg);
            me.pulse.send_replace(());
            me.loudness.nudge();
        });
    }

    /// 換歌時，先準備這首與下一首的外部資料。
    fn follow(self: &Arc<Self>) {
        let (ids, index) = self.player.queue();
        let at = |i: i64| usize::try_from(i).ok().and_then(|i| ids.get(i).copied());
        let stale = self.stale.load(Ordering::SeqCst);
        if stale >= 0 && (at(index) != Some(stale) || self.player.state()["idle"] == true) && self.stale.swap(-1, Ordering::SeqCst) >= 0 {
            let me = self.clone();
            tokio::spawn(async move {
                if let Err(e) = me.prune().await {
                    crate::log(&format!("整理佇列失敗：{e}"));
                }
            });
        }
        let Some(id) = at(index).filter(|_| self.player.playing()) else { return };
        if self.heard.swap(id, Ordering::SeqCst) != id {
            let (me, next) = (self.clone(), at(index + 1));
            tokio::task::spawn_blocking(move || me.ext.playing(id, next));
        }
    }

    async fn snapshot(self: &Arc<Self>, queue: bool) -> Value {
        let mut s = self.player.state();
        if let Some(id) = s["track"].as_i64() {
            self.remote.showed(id);
            let t = self.query(move |db| lib::tracks_by_id(db, &[id])).await.unwrap_or_default();
            s["track"] = t.into_iter().next().unwrap_or(Value::Null);
        }
        {
            let r = lock(&self.radio);
            s["radio"] = r.seed.map_or(Value::Null, |x| json!({"seed": x.json(), "title": r.title}));
            s["auto"] = json!(r.auto);
        }
        s["undo"] = json!(self.can_undo());
        s["eq"] = lock(&self.eq).active(s["device"].as_str().unwrap_or_default()).map_or(Value::Null, |e| if self.compare.load(Ordering::SeqCst) { json!({"name": e.name, "off": true, "db": e.matched()}) } else { json!({"name": e.name, "preamp": e.preamp()}) });
        let now = lock(&self.outputs).get(s["device"].as_str().unwrap_or_default());
        (s["cross"], s["fixed"]) = (json!(now.cross), json!(now.fixed));
        s["sofa"] = lock(&self.sofas).iter().find(|x| Some(x.id) == now.sofa).map_or(Value::Null, |x| json!({"name": x.name, "db": x.db()}));
        if s["sleep"]["mode"] == "album" {
            let (ids, i) = self.player.queue();
            let tail = self.query(move |db| lib::album_rest(db, &ids[(i.max(0) as usize).min(ids.len())..])).await.unwrap_or(0.0);
            s["sleep"]["tail"] = json!(tail);
        }
        s["leveling"] = json!(self.loudness.mode().name());
        if s["far"].is_object() {
            // 濾鏡都不經過播放機
            (s["eq"], s["cross"], s["sofa"], s["fixed"]) = (Value::Null, json!(0), Value::Null, json!(false));
            (s["far"]["rest"], s["far"]["home"], s["far"]["blocked"]) = (json!(self.player.far.rest()), json!(self.player.home()), json!(s["error"] == far::FIREWALL));
            s["far"]["moved"] = self.player.far.moved(s["device"].as_str().unwrap_or_default()).filter(|_| s["far"]["link"] != "on").map_or(Value::Null, |(from, to)| json!({"from": from, "to": to}));
        }
        if let (true, Some(t)) = (s["far"].is_object(), self.player.far.barred()) {
            s["far"]["barred"] = json!(t);
        }
        s["os"] = json!(std::env::consts::OS);
        s["signal"] = crate::signal::path(&s, s["track"]["bits"].as_i64(), &s["eq"]);
        json!({"type": "state", "state": s, "queue": queue})
    }

    /// 換輸出裝置或獨占模式。換裝置時記下原本那個的設定，套用新的那個記著的。
    pub(crate) async fn output(&self, device: Option<&str>, exclusive: Option<bool>) -> Result<()> {
        let old = self.player.device();
        if far::is(&old) || device.is_some_and(far::is) {
            return self.output_far(device, exclusive, None).await;
        }
        let Some(new) = device.filter(|d| *d != old) else {
            return self.player.set_output(device.map(str::to_string), exclusive, false).await;
        };
        let (mode, was) = (self.loudness.mode(), self.player.exclusive());
        let kept = lock(&self.outputs).get(new);
        let change = kept.mode.filter(|m| *m != mode);
        if change.is_some() {
            self.loudness.set(change, None).await?;
        }
        self.compare.store(false, Ordering::SeqCst);
        // 先調小再換，換好才調大：新的裝置一出聲就不會太大
        let now = self.player.volume();
        let to = lock(&self.outputs).volume(&old, new, now, self.each.load(Ordering::SeqCst));
        if to < now {
            self.player.set_volume(to).await?;
        }
        if let Err(e) = self.player.set_output(Some(new.into()), exclusive.or(kept.exclusive), change.is_some()).await {
            if to < now {
                self.player.set_volume(now).await?;
            }
            if change.is_some() {
                self.loudness.set(Some(mode), None).await?;
            }
            return Err(e);
        }
        if to > now {
            self.player.set_volume(to).await?;
        }
        lock(&self.outputs).edit(&old, |o| {
            (o.exclusive, o.mode) = (Some(was), Some(mode));
            if !o.fixed {
                o.volume = Some(now);
            }
        });
        if change.is_some() {
            self.tell_loudness();
        }
        self.keep_outputs().await
    }

    /// 換到網路播放機，或從它換回來。兩邊的音量各自獨立：過去時不動播放機的，回來時電腦的和之前一樣。
    async fn output_far(&self, device: Option<&str>, exclusive: Option<bool>, at: Option<std::net::Ipv4Addr>) -> Result<()> {
        let p = &self.player;
        let Some(new) = device.filter(|d| !far::is(d)) else {
            match device {
                Some(d) => p.far_choose(d, at).await?,
                None => p.set_output(None, exclusive, false).await?,
            }
            self.compare.store(false, Ordering::SeqCst);
            // 已經換好了。正在掃描時寫入要排很久，不等它，不然從手機移過來也卡著
            let v = p.far.save();
            self.db.post(move |db| lib::kv_set(db, "far", &v));
            return Ok(());
        };
        // 換回的是另一個裝置：和從原本那個直接換過去一樣
        let (home, now, was, mode) = (p.home(), p.home_volume(None).await?, p.exclusive(), self.loudness.mode());
        if home == new {
            return p.set_output(Some(new.into()), exclusive, false).await;
        }
        let kept = lock(&self.outputs).get(new);
        let change = kept.mode.filter(|m| *m != mode);
        if change.is_some() {
            self.loudness.set(change, None).await?;
        }
        let to = lock(&self.outputs).volume(&home, new, now, self.each.load(Ordering::SeqCst));
        p.home_volume(Some(to)).await?;
        if let Err(e) = p.set_output(Some(new.into()), exclusive.or(kept.exclusive), change.is_some()).await {
            p.home_volume(Some(now)).await?;
            if change.is_some() {
                self.loudness.set(Some(mode), None).await?;
            }
            return Err(e);
        }
        lock(&self.outputs).edit(&home, |o| {
            (o.exclusive, o.mode) = (Some(was), Some(mode));
            if !o.fixed {
                o.volume = Some(now);
            }
        });
        if change.is_some() {
            self.tell_loudness();
        }
        self.keep_outputs().await
    }

    /// 照要求換輸出裝置。
    ///
    /// 換到一台播放機等於把整個佇列的原檔交給它，而它的編號與名字誰都能照抄。所以手機只能換到在電腦上選過或加過的，
    /// 有「下載」權限的也一樣：那是給那支手機自己的，收回就沒有了；選播放機卻會一直留著，別的手機也跟著能選。
    /// 位址換了的要在電腦上確認（`at`），電腦上按選單也要：照抄編號的那一台等的就是這一下。
    pub(crate) async fn output_to(&self, device: Option<&str>, exclusive: Option<bool>, at: Option<std::net::Ipv4Addr>, phone: bool) -> std::result::Result<(), Response> {
        let Some(d) = device.filter(|d| far::is(d)) else { return self.output(device, exclusive).await.map_err(internal) };
        let p = &self.player;
        if phone && p.device() != d && !p.far.kept(d) {
            return Err(error(StatusCode::FORBIDDEN, "先在電腦上選一次這台播放機"));
        }
        self.output_far(Some(d), exclusive, at).await.map_err(|e| match p.far.moved(d).filter(|_| e == far::MOVED) {
            Some((from, to)) => js(&json!({"error": e, "moved": {"from": from, "to": to}}), StatusCode::CONFLICT),
            None => internal(e),
        })
    }

    /// 認得的播放機與待機的設定。
    async fn keep_far(&self) -> Result<()> {
        let v = self.player.far.save();
        self.db.write(move |db| lib::kv_set(db, "far", &v)).await
    }

    /// 線上補的作曲（標籤沒有寫的才有），以及這張專輯是哪部動畫的什麼歌。
    ///
    /// 動畫放在專輯名稱後面：LUMIN 的 App 清單只看得到歌名、演出者、專輯與作曲，寫在別的欄位等於沒有。
    /// 它照專輯名稱分組，所以看的是整張，每一首接上的都一樣；有好幾部的合輯、名稱裡已經寫了的不接。
    fn more_of(&self, db: &Connection, id: i64, t: &Value) -> Result<More> {
        // 多片套裝時，歌在自己那一片
        let Some(album) = db.query_row("SELECT album_id FROM tracks WHERE id=?", [id], |r| r.get::<_, Option<i64>>(0)).optional().map_err(|e| e.to_string())?.flatten() else { return Ok(More::default()) };
        let composers = crate::ext::credit::lines(db, album)?.into_iter().filter(|l| l.track == id && l.role == "composer" && l.mine.is_empty()).flat_map(|l| l.theirs).map(|x| x.1).collect();
        let discs = json!(crate::discs::whole(db, album)?).to_string();
        let mut works: Vec<(String, Vec<i64>)> = Vec::new();
        for m in crate::ext::songs::marks(db, "t.album_id IN (SELECT value FROM json_each(?))", &[&discs])?.as_array().into_iter().flatten() {
            let (title, uses) = (m["title"].as_str().unwrap_or_default(), m["uses"].as_array().into_iter().flatten().filter_map(Value::as_i64));
            match works.iter_mut().find(|w| w.0 == title) {
                Some(w) => w.1.extend(uses),
                None => works.push((title.into(), uses.collect())),
            }
        }
        works.sort();
        let name = search::fold(t["album"].as_str().unwrap_or_default());
        if works.len() > 2 || works.iter().any(|w| name.contains(&search::fold(&w.0))) {
            works.clear();
        }
        let words = crate::lang::Words::load(&crate::lang::read(self.home()));
        let comma = words.say("、", &[]);
        let works: Vec<String> = works.into_iter().map(|(title, mut uses)| {
            uses.sort_unstable();
            uses.dedup();
            let uses: Vec<String> = uses.into_iter().filter_map(|u| ["片頭曲", "片尾曲", "插入歌"].get(usize::try_from(u).ok()?).map(|u| words.say(u, &[]))).collect();
            format!("{title} {}", uses.join(&comma)).trim_end().to_string()
        }).collect();
        Ok(More { composers, album: if works.is_empty() { String::new() } else { words.say("（{0}）", &[&works.join(&comma)]) } })
    }

    /// 沒有人在看等化器頁了，不能一直停在繞過等化器的狀態。
    async fn stop_comparing(&self) {
        if self.compare.swap(false, Ordering::SeqCst) {
            if let Err(e) = self.player.refilter().await {
                crate::log(&format!("等化器：{e}"));
            }
        }
    }

    /// 調音量；固定音量的裝置不動。
    pub(crate) async fn volume(&self, to: f64) -> Result<()> {
        let fixed = lock(&self.outputs).get(&self.player.device()).fixed;
        if fixed {
            self.changed(false);
            return Ok(());
        }
        self.player.set_volume(to).await
    }

    /// 快速鍵加減音量。播放機的從它現在的音量算起。
    pub(crate) async fn volume_by(&self, by: f64) -> Result<()> {
        if self.player.nudge_volume(by).await { Ok(()) } else { self.volume(self.player.volume() + by).await }
    }

    /// 現在的裝置固定在 100%，或回到固定之前的音量。
    async fn fix_volume(&self, on: bool) -> Result<()> {
        // 固定就是 100%：對播放機是突然開到最大聲
        if far::is(&self.player.device()) {
            return Err("播放機的音量不能固定".into());
        }
        let (device, now) = (self.player.device(), self.player.volume());
        let old = lock(&self.outputs).get(&device);
        if old.fixed == on {
            return Ok(());
        }
        let before = old.volume.unwrap_or(now).min(now);
        lock(&self.outputs).edit(&device, |o| (o.fixed, o.volume) = (on, if on { Some(now) } else { None }));
        self.player.set_volume(if on { 100.0 } else { before }).await?;
        self.keep_outputs().await
    }

    async fn each_volume(&self, on: bool) -> Result<()> {
        self.each.store(on, Ordering::SeqCst);
        self.db.write(move |db| lib::kv_set(db, "volume_each", &json!(on))).await
    }

    /// 歌的取樣率與格式。
    fn song_rate(&self, id: i64) -> Option<(Option<i64>, String)> {
        self.db.read(|db| db.query_row("SELECT rate,ext FROM tracks WHERE id=?", [id], |r| Ok((r.get(0)?, r.get(1)?))).optional().map_err(|e| e.to_string())).ok().flatten()
    }

    /// 第 `n` 個 SOFA 檔用在歌曲 `id` 上的取樣率與濾鏡。做不出來就不用，歌要照樣能播。
    fn speakers(&self, n: i64, id: Option<i64>) -> Option<(u32, String)> {
        let s = lock(&self.sofas).iter().find(|s| s.id == n).cloned()?;
        let rate = match id.and_then(|id| self.song_rate(id)) {
            Some((_, ext)) if matches!(ext.as_str(), "dsf" | "dff" | "iso") => crate::player::DSD_RATE.parse().unwrap_or(176_400),
            Some((rate, _)) => sofa::rate(rate.unwrap_or(0)),
            None => 44100,
        };
        match sofa::file(&s, &self.sofa_dir(), rate) {
            Ok(f) => Some((rate, sofa::stage(&f))),
            Err(e) => {
                crate::log(&format!("SOFA 檔無法使用：{e}"));
                None
            }
        }
    }

    fn sofa_dir(&self) -> PathBuf {
        self.db_path.with_file_name("sofa")
    }

    /// 現在的裝置改用這個 SOFA 檔，`None` 是不用。
    async fn use_sofa(&self, id: Option<i64>) -> Result<()> {
        let device = self.player.home();
        lock(&self.outputs).edit(&device, |o| (o.cross, o.sofa) = (0, id));
        self.keep_outputs().await?;
        self.player.refilter().await
    }

    async fn keep_sofas(&self) -> Result<()> {
        let v = Value::Array(lock(&self.sofas).iter().map(sofa::Sofa::json).collect());
        self.db.write(move |db| lib::kv_set(db, "sofa", &v)).await
    }

    async fn keep_outputs(&self) -> Result<()> {
        let Some(me) = self.me.upgrade() else { return Ok(()) };
        self.db.write(move |db| { let v = lock(&me.outputs).json(); lib::kv_set(db, "outputs", &v) }).await
    }

    // ---- 電台 ----

    /// 換電台；`None` 是停掉。回傳這一輪的編號。
    pub(crate) fn dial(&self, to: Option<(Seed, String)>) {
        let mut r = lock(&self.radio);
        r.turn += 1;
        r.why.clear();
        r.gone.clear();
        (r.seed, r.title) = to.map_or((None, String::new()), |(s, t)| (Some(s), t));
        self.keep_radio(&r);
    }

    /// 佇列換好了：換的途中用舊佇列選的歌作廢。
    pub(crate) fn redial(&self) {
        lock(&self.radio).turn += 1;
        self.changed(false);
    }

    pub(crate) fn keep_radio(&self, r: &Radio) {
        let why: Map<String, Value> = r.why.iter().map(|(k, v)| (k.to_string(), v.clone())).collect();
        let v = json!({"seed": r.seed.map(Seed::json), "auto": r.auto, "why": why, "gone": r.gone});
        self.db.post(move |db| lib::kv_set(db, "radio", &v));
    }

    pub(crate) fn index(&self, db: &Connection) -> Result<Arc<radio::Index>> {
        // 一次只建一份，同時要用的等它
        let mut kept = lock(&self.index);
        kept.clone().map_or_else(|| self.build(db, &mut kept), Ok)
    }

    fn build(&self, db: &Connection, kept: &mut Option<Arc<radio::Index>>) -> Result<Arc<radio::Index>> {
        let new = Arc::new(radio::Index::build(db, &*self.facets(db)?)?);
        *lock(&self.last) = Some(new.clone());
        if !self.scanning.load(Ordering::SeqCst) {
            *kept = Some(new.clone());
        }
        Ok(new)
    }

    fn last(&self, db: &Connection) -> Result<Arc<radio::Index>> {
        let last = lock(&self.last).clone();
        last.map_or_else(|| self.index(db), Ok)
    }

    /// 這首歌的全部版本。用最後建好的索引，剛加進來的歌還不在裡面才重建。
    fn versions(&self, db: &Connection, id: i64) -> Result<HashSet<i64>> {
        let last = || lock(&self.last).clone().filter(|x| x.get(id).is_some());
        if let Some(x) = last() {
            return Ok(x.versions(id));
        }
        let mut kept = lock(&self.index);
        Ok(last().map_or_else(|| self.build(db, &mut kept), Ok)?.versions(id))
    }

    /// 今天的推薦與很久沒聽的歌：一天算一次。
    pub(crate) fn today(&self, db: &Connection) -> Result<Value> {
        let day = daily::midnight(db)?;
        let mut kept = lock(&self.daily);
        if kept.as_ref().is_none_or(|k| k.0 != day) {
            let x = self.index(db)?;
            let new = daily::today(db, &x, day)?;
            if self.scanning.load(Ordering::SeqCst) {
                return shown(self, db, &new); // 掃描途中的結果不留
            }
            *kept = Some((day, new));
        }
        kept.as_ref().map_or(Ok(Value::Null), |k| shown(self, db, &k.1))
    }

    /// 在背景先建好作品總覽、搜尋索引與今天的推薦，第一次開啟才不用等。
    fn learn(self: &Arc<Self>) {
        let me = self.clone();
        tokio::task::spawn_blocking(move || me.teach());
    }

    fn teach(&self) {
        // 排著的寫入先做完，不然算好就作廢了
        let (tell, written) = std::sync::mpsc::channel();
        self.db.post(move |_| { let _ = tell.send(()); Ok(()) });
        let _ = written.recv();
        if let Err(e) = self.db.read(|db| self.works(db)) {
            crate::log(&format!("整理作品失敗：{e}"));
        } else if let Err(e) = self.db.read(|db| self.searcher(db)) {
            crate::log(&format!("建立搜尋索引失敗：{e}"));
        } else if let Err(e) = self.db.read(|db| self.today(db)) {
            crate::log(&format!("每日推薦失敗：{e}"));
        } else if let Err(e) = self.db.read(|db| self.front(db)) {
            crate::log(&format!("首頁失敗：{e}"));
        }
    }

    /// 匯入或復原了最愛與次數：排序、推薦與畫面都要重算。
    pub(crate) fn brought(self: &Arc<Self>) {
        *lock(&self.search) = None;
        *lock(&self.daily) = None;
        self.learn();
        self.broadcast(&json!({"type": "library"}));
    }

    /// 有新的讀音：在背景重建，換上之前照用舊的。途中音樂庫又變了就不換，那邊會自己重建。
    fn respell(&self) {
        let scans = self.scans.load(Ordering::SeqCst);
        match self.db.read(|db| spelt(db, self.works(db)?)) {
            Ok(new) => {
                let mut kept = lock(&self.search);
                if !self.scanning() && scans == self.scans.load(Ordering::SeqCst) {
                    *kept = Some(Arc::new(new));
                }
            }
            Err(e) => crate::log(&format!("建立搜尋索引失敗：{e}")),
        }
    }

    /// 播過一次，搜尋的排序跟著變。正在重建時不等，重建時會從資料庫算。
    pub(crate) fn count(&self, id: i64) {
        if let Ok(Some(x)) = self.search.try_lock().as_deref() {
            x.played(id);
        }
    }

    pub(crate) fn searcher(&self, db: &Connection) -> Result<Arc<search::Index>> {
        let mut kept = lock(&self.search);
        if let Some(x) = &*kept {
            return Ok(x.clone());
        }
        let new = Arc::new(spelt(db, self.works(db)?)?);
        // 掃描途中的結果不留
        if !self.scanning.load(Ordering::SeqCst) {
            *kept = Some(new.clone());
        }
        Ok(new)
    }

    /// 電台開著時，後面不夠就補；佇列快播完而且設定要接電台時，從最後播的內容開始。
    fn tune(self: &Arc<Self>) {
        let (turn, seed, auto, gone) = { let r = lock(&self.radio); (r.turn, r.seed, r.auto, r.gone.clone()) };
        let scans = self.scans.load(Ordering::SeqCst);
        let (queue, at) = self.player.queue();
        let left = queue.len() as i64 - 1 - at;
        let need = if seed.is_some() { left < 8 } else { auto && self.player.ending() };
        if queue.is_empty() || !need || self.tuning.swap(true, Ordering::SeqCst) {
            return;
        }
        let me = self.clone();
        // 換了電台，或選歌途中掃描完、有些歌可能已經不在，都要重選
        let still = { let me = me.clone(); move || lock(&me.radio).turn == turn && me.scans.load(Ordering::SeqCst) == scans };
        tokio::spawn(async move {
            let app = me.clone();
            let got = me.query(move |db| {
                // 出發點被刪掉或移走時，改從最近播的接下去
                let seed = match seed {
                    Some(s) if s.title(db)?.is_some() => Some(s),
                    _ => radio::seed_of(db, &queue)?,
                };
                let Some(seed) = seed else { return Ok(None) };
                let Some(title) = seed.title(db)? else { return Ok(None) };
                let x = app.index(db)?;
                let p = radio::Profile::steered(db, &x, seed, &queue)?;
                let picks = radio::pick(&x, &p, &radio::Taste::load(db)?.on(&x), &queue, &gone, (15 - left).max(1) as usize, &mut fastrand::Rng::new());
                let mut picks = radio::explain(db, &x, &p, &picks)?;
                x.at_hand(db, &app.away(), &mut picks)?;
                Ok(Some((seed, title, picks)))
            }).await;
            let mut more = false;
            match got {
                Ok(Some((seed, title, picks))) if !picks.is_empty() => {
                    let ids: Vec<i64> = picks.iter().map(|p| p.0).collect();
                    // 先記下理由，佇列更新時畫面才有得顯示
                    let fresh = {
                        let mut r = lock(&me.radio);
                        let fresh = r.turn == turn;
                        if fresh {
                            (r.seed, r.title) = (Some(seed), title);
                            // 說不出理由的也要記，才知道是電台排的
                            r.why.extend(picks);
                        }
                        fresh
                    };
                    match me.player.extend(ids, &still).await {
                        Ok(true) => {
                            let here: HashSet<i64> = me.player.queue().0.into_iter().collect();
                            let mut r = lock(&me.radio);
                            r.why.retain(|k, _| here.contains(k));
                            me.keep_radio(&r);
                        }
                        Ok(false) => more = !fresh || !still(),
                        Err(e) => crate::log(&format!("電台補歌失敗：{e}")),
                    }
                }
                Ok(_) => more = !still(),
                Err(e) => crate::log(&format!("電台選歌失敗：{e}")),
            }
            me.tuning.store(false, Ordering::SeqCst);
            // 算到一半換了電台，用新的再算一次
            if more {
                me.tune();
            }
        });
    }

    /// 剛說了不播：電台排好、還沒播到的現在就拿掉，手機上的也是；歌連同其他版本，專輯與人物是裡面的每一首。正在播的、放過的與使用者自己加的不動。
    /// `id` 是剛按的那一首：按的是已經播過去的那一格時，也拿掉那一格。
    async fn less(self: &Arc<Self>, id: Option<i64>) -> Result<()> {
        // 選到一半的那一批還不知道，要重選
        self.redial();
        let picked = !lock(&self.radio).why.is_empty();
        if !picked && !self.zones.anyone() {
            return Ok(());
        }
        let me = self.clone();
        let all = tokio::spawn(async move {
            let app = me.clone();
            let all = me.query(move |db| {
                let mut all = mute::tracks(db, f64::MAX)?;
                app.last(db)?.along(&mut all);
                if let Some(id) = id {
                    all.extend(app.versions(db, id)?);
                }
                Ok(all)
            }).await?;
            me.zones.less(&all);
            Ok::<_, String>(all)
        });
        // 剛開啟時索引還要等一下；電腦沒開電台就不必等
        if !picked {
            return Ok(());
        }
        let all = all.await.map_err(|e| e.to_string())??;
        let (queue, at) = self.player.queue();
        let (past, next) = queue.split_at(queue.len().min(usize::try_from(at + 1).unwrap_or(0)));
        let now = past.last().copied().filter(|_| at >= 0);
        let gone: HashSet<i64> = { let r = lock(&self.radio); next.iter().filter(|i| all.contains(i) && !past.contains(i)).copied().chain(id.filter(|i| queue.contains(i))).filter(|i| r.why.contains_key(i) && now != Some(*i)).collect() };
        if gone.is_empty() {
            return Ok(());
        }
        let old = self.before(true);
        let r = self.player.prune(|i| !gone.contains(&i)).await;
        self.done(old, None);
        r
    }

    /// 磁碟拔掉了：電台已經排好的也換成放得出來的那一份，否則連續幾首放不出來就停了。
    pub(crate) fn unplugged(&self) -> Result<()> {
        let mut l: Vec<(i64, Value)> = { let mut r = lock(&self.radio); r.turn += 1; r.why.clone().into_iter().collect() };
        let was: Vec<i64> = l.iter().map(|x| x.0).collect();
        self.db.read(|db| self.last(db)?.at_hand(db, &self.away(), &mut l))?;
        let ids: HashMap<i64, i64> = was.into_iter().zip(l.iter().map(|x| x.0)).filter(|(a, b)| a != b).collect();
        if !ids.is_empty() {
            lock(&self.radio).why.extend(l);
            self.player.renumber(&ids);
        }
        Ok(())
    }

    async fn play_radio(self: &Arc<Self>, seed: Seed) -> std::result::Result<(), Response> {
        let away = self.away();
        let (title, first) = self.query(move |db| Ok((seed.title(db)?, first_song(db, seed, &away)?))).await.map_err(internal)?;
        let (Some(title), Some(first)) = (title, first) else { return Err(not_found()) };
        self.dial(Some((seed, title)));
        let r = self.player.keep_or_play(first).await.map_err(internal);
        self.redial();
        r
    }

    pub fn scan_state(&self) -> Value {
        let mut m = lock(&self.scan).clone();
        m.insert("type".into(), json!("scan"));
        Value::Object(m)
    }

    /// 播放中每秒送一次位置；視窗關掉又沒在播一陣子後自動結束。
    async fn tick(self: Arc<Self>) {
        let (mut faults, mut beat) = (crate::steady::count(), Instant::now());
        let (mut alone, mut seen, mut kept) = (Instant::now(), Instant::now(), (false, Instant::now()));
        loop {
            sleep(Duration::from_secs(1)).await;
            self.streams.tick();
            self.player.doze().await;
            let playing = self.player.playing();
            self.health.tick(playing, self.player.position().0, beat.elapsed());
            beat = Instant::now();
            if playing && self.sockets() > 0 {
                let (pos, dur) = self.player.position();
                self.broadcast(&json!({"type": "pos", "pos": pos, "dur": dur}));
            }
            if faults != crate::steady::count() {
                faults = crate::steady::count();
                self.broadcast(&json!({"type": "notice"}));
            }
            // 被強制結束或斷電時，最多倒退半分鐘；停著不寫
            if playing != kept.0 || playing && kept.1.elapsed() > Duration::from_secs(30) {
                kept = (playing, Instant::now());
                self.keep_place();
            }
            // 等幾秒：重新整理或斷線重連時會短暫沒有畫面
            if self.sockets() > 0 {
                seen = Instant::now();
            } else if seen.elapsed() > Duration::from_secs(3) {
                self.stop_comparing().await;
            }
            // 開著手機遙控時不自動結束，否則手機就叫不醒
            if playing || self.remote.on() || self.alarm.on() || self.tray.holds() || self.sockets() > 0 || self.ext.busy.any() {
                alone = Instant::now();
            } else if self.idle_exit.is_some_and(|t| alone.elapsed() > t) {
                self.quit();
            }
        }
    }

    // ---- 掃描 ----

    /// 使用者要求的掃描，會顯示進度。`confirm`：少掉的檔案就是刪掉了。
    pub(crate) fn run_scan(&self, confirm: bool) {
        if self.scanning.swap(true, Ordering::SeqCst) {
            return;
        }
        if let Value::Object(m) = json!({"running": true, "stage": "list", "done": 0, "total": 0, "result": null, "error": null}) {
            *lock(&self.scan) = m;
        }
        self.db.post(|db| crate::update::up_set(db, "scan", &json!(up_tries(db) + 1)));
        self.keep.scan(confirm);
    }

    /// 網頁以外的字，換成選的語言。
    pub fn said(&self, text: &str) -> String {
        crate::lang::said(&crate::lang::read(self.home()), text)
    }

    /// 視窗在網頁載入前的底色，和選的外觀與背景相同；要和 `look.js` 一致。
    pub fn backdrop(&self) -> [u8; 3] {
        let look = self.db.read(|db| Ok(lib::kv_get(db, "look"))).ok().flatten().unwrap_or_default();
        match (look["shelf"] == true, look["plain"] == true) {
            (false, false) => [0x0d, 0x0e, 0x11],
            (false, true) => [0, 0, 0],
            (true, false) => [0xdf, 0xe5, 0xe6],
            (true, true) => [0xff, 0xff, 0xff],
        }
    }

    pub(crate) fn scan_step(&self, stage: &'static str, done: usize, total: usize) {
        if stage == lib::READY {
            *lock(&self.facets) = None;
            *lock(&self.works) = None;
            *lock(&self.index) = None;
            *lock(&self.search) = None;
            lock(&self.scan).insert(stage.into(), json!(done));
            return self.broadcast(&self.scan_state());
        }
        lock(&self.scan).extend([("stage".into(), json!(stage)), ("done".into(), json!(done)), ("total".into(), json!(total))]);
        self.broadcast(&self.scan_state());
    }

    pub(crate) fn scan_done(&self, r: &Result<lib::Summary>) {
        {
            let mut s = lock(&self.scan);
            match r {
                Ok(x) => { s.insert("result".into(), x.json()); }
                Err(e) => { s.insert("error".into(), json!(e)); }
            }
            s.insert("running".into(), json!(false));
        }
        // 掃到一半就結束的，下次開啟時接著掃
        if !self.quitting() {
            self.db.post(|db| crate::update::up_set(db, "scan", &Value::Null));
        }
        self.scanning.store(false, Ordering::SeqCst);
        self.broadcast(&self.scan_state());
    }

    /// 重新對哪些歌是片頭曲、片尾曲、插入歌；有變時作品、搜尋與電台要重算。
    fn rematch(&self) {
        match self.ext.match_songs() {
            Ok(true) => {
                self.scans.fetch_add(1, Ordering::SeqCst);
                *lock(&self.works) = None;
                *lock(&self.index) = None;
                self.scans.fetch_add(1, Ordering::SeqCst);
                *lock(&self.search) = None;
                self.broadcast(&json!({"type": "library"}));
            }
            Ok(false) => {}
            Err(e) => crate::log(&format!("對片頭曲與片尾曲失敗：{e}")),
        }
    }

    /// 音樂庫的內容變了：重算清單，佇列拿掉已經不在的歌，通知畫面。
    pub(crate) async fn refreshed(&self) -> Result<()> {
        self.scans.fetch_add(1, Ordering::SeqCst);
        *lock(&self.facets) = None;
        *lock(&self.works) = None;
        *lock(&self.index) = None;
        // 記完次數、還沒清掉的那一下，可能有人用舊的篩選資料算好回答留著；再記一次，那些就不算數
        self.scans.fetch_add(1, Ordering::SeqCst);
        let Some(me) = self.me.upgrade() else { return Ok(()) };
        let r = me.prune().await;
        self.tints.retry();
        self.ext.nudge();
        self.loudness.rescanned();
        self.zones.library();
        self.changed(false);
        *lock(&me.search) = None;
        *lock(&me.daily) = None;
        me.learn();
        me.read_sorts();
        me.tune();
        self.broadcast(&json!({"type": "library"}));
        // 五萬首要 0.2 秒，不讓更正的人等；有變時才會再通知一次
        tokio::task::spawn_blocking(move || me.rematch());
        r
    }

    async fn prune(self: &Arc<Self>) -> Result<()> {
        let alive = self.query(all_ids).await?;
        self.player.prune(|id| alive.contains(&id)).await?;
        let (ids, index) = self.player.queue();
        let now = usize::try_from(index).ok().and_then(|i| ids.get(i).copied());
        self.stale.store(now.filter(|i| !alive.contains(i)).unwrap_or(-1), Ordering::SeqCst);
        Ok(())
    }

    /// 登記一件用硬碟的背景工作，丟掉時結束：做完之前不自動結束，響度分析與線上資料也讓路。
    /// 登記一件不能中斷的工作（測試用）。
    pub fn busy(&self) -> crate::jobs::Job {
        self.ext.busy.start()
    }

    /// 換成這些歌開始放，原本的佇列可以復原。
    pub(crate) async fn put_on(&self, ids: Vec<i64>, at: i64, shuffle: bool, name: String, hold: impl Fn() -> bool) -> Result<()> {
        let old = self.before(false);
        self.dial(None);
        let r = self.player.play_for(ids, at, shuffle, hold).await;
        self.redial();
        self.done(old, Some(name));
        r
    }

    /// 電台也排了、使用者自己又加的，之後按少播不能拿掉。
    fn chosen(&self, ids: &[i64]) {
        let mut r = lock(&self.radio);
        let had = r.why.len();
        ids.iter().for_each(|i| drop(r.why.remove(i)));
        if r.why.len() < had {
            self.keep_radio(&r);
        }
    }

    pub(crate) fn work(self: &Arc<Self>) -> Work {
        Work(self.clone(), Some(self.ext.busy.start()))
    }

    pub fn scanning(&self) -> bool {
        self.scanning.load(Ordering::SeqCst)
    }

    pub(crate) fn quitting(&self) -> bool {
        *self.quit.borrow()
    }

    /// 在背景補讀檔案裡的讀音。掃描開始就停下，掃描完再接著讀；結束程式時不必等它。
    fn read_sorts(&self) {
        let (me, path, turn) = (self.me.clone(), self.db_path.clone(), self.reading.clone());
        std::thread::spawn(move || {
            let _one = lock(&turn);
            // 掃描、備份時先等著；要結束就停下，下次開啟再接著讀
            let stop = || loop {
                match me.upgrade() {
                    Some(app) if !app.quitting() => if !app.ext.busy.any() { return false },
                    _ => return true,
                }
                std::thread::sleep(Duration::from_millis(200));
            };
            let saved = || if let Some(app) = me.upgrade() { app.again.read.fetch_add(1, Ordering::SeqCst); };
            match crate::steady::attempt("補讀音", || crate::romaji::fill_by(&path, &stop, &saved)).unwrap_or_else(|| Err(crate::steady::BROKE.into())) {
                Ok(n) => if let Some(app) = me.upgrade().filter(|_| n > 0) { app.respell() },
                Err(e) => crate::log(&format!("讀音沒有讀完，下次再補：{e}")),
            }
        });
    }

    pub(crate) fn folders(&self) -> Result<Vec<String>> {
        let v = self.db.read(|db| Ok(lib::kv_get(db, "folders")))?;
        Ok(v.iter().flat_map(|v| v.as_array().into_iter().flatten()).filter_map(Value::as_str).map(str::to_string).collect())
    }

    fn facets(&self, db: &Connection) -> Result<Arc<HashMap<i64, Value>>> {
        let mut f = lock(&self.facets);
        if let Some(f) = &*f {
            return Ok(f.clone());
        }
        let scans = self.scans.load(Ordering::SeqCst);
        let new = Arc::new(browse::facets(db)?);
        // 算到一半音樂庫又變了，結果就不留
        if self.scans.load(Ordering::SeqCst) == scans {
            *f = Some(new.clone());
        }
        Ok(new)
    }

    pub(crate) fn works(&self, db: &Connection) -> Result<Arc<Vec<works::Work>>> {
        let mut w = lock(&self.works);
        if let Some(w) = &*w {
            return Ok(w.clone());
        }
        let scans = self.scans.load(Ordering::SeqCst);
        let new = Arc::new(works::all(db)?);
        // 掃描途中的結果不留
        if self.scans.load(Ordering::SeqCst) == scans && !self.scanning.load(Ordering::SeqCst) {
            *w = Some(new.clone());
        }
        Ok(new)
    }

    // ---- 路由 ----

    pub fn router(self: Arc<Self>) -> Router {
        shared()
            .route("/api/queues", get(queue::kept))
            .route("/api/window", post(window))
            .route("/api/settings", get(settings))
            .route("/api/outputs/at", post(output_at))
            .route("/api/folders", post(set_folders))
            .route("/api/scan", post(start_scan))
            .route("/api/ext", get(ext_status).post(ext_switch))
            .route("/api/ext/sources", get(ext_sources))
            .route("/api/lyrics/{id}/shift", post(lyrics_shift))
            .route("/api/ext/{kind}/{id}/options", get(ext_options).post(ext_pick))
            .route("/api/taste", get(rated))
            .route("/api/mute", get(muted))
            .route("/api/eq", get(eq_view).post(eq_edit))
            .route("/api/sofa", post(sofa_add).layer(DefaultBodyLimit::max(sofa::SIZE * 4 / 3 + 4096)))
            .route("/api/loudness", get(loudness_view).post(loudness_edit))
            .route("/api/desk", get(desk_view).post(desk_edit))
            .route("/api/remote", get(remote::status).post(remote::switch))
            .route("/api/remote/invite", post(remote::invite))
            .route("/api/remote/party", post(remote::party))
            .route("/api/remote/cancel", post(remote::cancel))
            .route("/api/remote/revoke", post(remote::revoke))
            .route("/api/remote/allow", post(remote::allow))
            .route("/api/remote/host", post(remote::host))
            .route("/api/remote/port", post(remote::port))
            .route("/api/remote/away", get(crate::away::check).post(crate::away::switch))
            .route("/api/zones", get(zone::list))
            .route("/api/zones/move", post(zone::transfer))
            .route("/api/power", get(crate::power::view).post(crate::power::change))
            .merge(lists::shared())
            .merge(lists::local())
            .merge(crate::update::routes())
            .merge(crate::welcome::routes())
            .merge(crate::moved::routes())
            .merge(crate::place::routes())
            .merge(crate::report::routes())
            .merge(upkeep::router())
            .fallback(asset)
            .layer(DefaultBodyLimit::max(8 << 20))
            .layer(middleware::from_fn_with_state(self.clone(), guard))
            .with_state(self)
    }
}

/// 本機介面與手機都有的功能：看音樂庫、控制播放。會改設定的不可以放在這裡。
pub(crate) fn shared() -> Router<Ctx> {
    Router::new()
        .route("/ws", get(ws))
        .route("/api/albums", get(albums))
        .route("/api/albums/{id}", get(album))
        .route("/api/people", get(people))
        .route("/api/people/{id}", get(person))
        .route("/api/people/{id}/tracks", get(person_tracks))
        .route("/api/tracks", get(tracks))
        .route("/api/search", get(find))
        .route("/api/say", get(say))
        .route("/api/queue", get(queue_view))
        .route("/api/home", get(home))
        .route("/api/stats", get(stats))
        .route("/api/daily", get(today))
        .route("/api/browse/albums", get(browse_albums))
        .route("/api/browse/people", get(browse_people))
        .route("/api/browse/works", get(browse_works))
        .route("/api/missing", get(missing))
        .route("/api/sticker/{code}", get(crate::sticker::open))
        .route("/api/browse/yomi", get(browse_yomi))
        .route("/api/tints", get(tints))
        .route("/api/ids", get(track_ids))
        .route("/api/rows", get(track_rows))
        .route("/api/outputs", get(outputs))
        .route("/api/do/{action}", post(act))
        .route("/api/ext/{kind}/{id}", get(ext_view))
        .route("/api/wave/{id}", get(crate::wave::view))
        .route("/api/scans/{id}", get(crate::scans::count))
        .route("/api/scans/{id}/{n}", get(crate::scans::page))
        .route("/api/versions/{id}", get(crate::versions::answer))
        .route("/cover/{name}", get(cover))
}

/// 電台從哪一首開始。不選不播的；從不播的專輯或人物開的，只有這一首是。
pub(crate) fn first_song(db: &Connection, seed: Seed, away: &[String]) -> Result<Option<i64>> {
    let sql = match seed {
        Seed::Track(id) => return Ok(Some(id)),
        Seed::Album(_) => "SELECT id FROM tracks WHERE album_id=?1 OR album_id IN (SELECT o.album_id FROM lb_disc d JOIN lb_disc o ON o.main=d.main WHERE d.album_id=?1) ORDER BY dur<60,RANDOM()",
        Seed::Person(_) => "SELECT t.id FROM tracks t LEFT JOIN lb_disc s ON s.album_id=t.album_id WHERE t.id IN (SELECT track_id FROM credits WHERE person_id=?1 OR char_id=?1) ORDER BY t.dur<60,COALESCE(s.main,t.album_id) IN (SELECT album_id FROM lb_same WHERE main<>album_id),RANDOM()",
        Seed::List(_) | Seed::Tag(_) | Seed::Work(_) => {
            let mut all = seed.members(db)?;
            fastrand::shuffle(&mut all);
            return radio::first(db, &all, away);
        }
    };
    let (Seed::Track(id) | Seed::Album(id) | Seed::Person(id) | Seed::List(id) | Seed::Tag(id) | Seed::Work(id)) = seed;
    radio::first(db, &lib::ids(db, sql, vec![id.into()])?, away)
}

pub(crate) fn all_ids(db: &Connection) -> Result<HashSet<i64>> {
    Ok(lib::ids(db, "SELECT id FROM tracks", vec![])?.into_iter().collect())
}

/// 同一個標頭出現兩次時，不能只看第一個。
pub(crate) fn one(h: &HeaderMap, k: header::HeaderName) -> Option<&str> {
    let mut all = h.get_all(k).iter();
    let first = all.next().map(|v| v.to_str().unwrap_or("?"));
    if all.next().is_some() { Some("?") } else { first }
}

/// Host 必須是自己的位址；有 Origin 時也要是自己。
pub(crate) fn same_site(h: &HeaderMap, hosts: &[String]) -> bool {
    one(h, header::HOST).is_some_and(|x| hosts.iter().any(|h| h.eq_ignore_ascii_case(x)))
        && one(h, header::ORIGIN).is_none_or(|o| o.is_empty() || hosts.iter().any(|h| o.strip_prefix("http://") == Some(h)))
}

pub(crate) fn is_json(h: &HeaderMap) -> bool {
    one(h, header::CONTENT_TYPE).unwrap_or_default().split(';').next().unwrap_or_default().trim().eq_ignore_ascii_case("application/json")
}

pub(crate) fn protect(mut resp: Response, cached: bool) -> Response {
    let h = resp.headers_mut();
    if !cached {
        h.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-cache"));
    }
    // 外部文字萬一混進標記，也不能執行程式或連到別處
    h.insert(header::CONTENT_SECURITY_POLICY, HeaderValue::from_static("default-src 'self'; style-src 'self' 'unsafe-inline'; object-src 'none'; base-uri 'none'; form-action 'none'; frame-ancestors 'none'"));
    h.insert(header::X_CONTENT_TYPE_OPTIONS, HeaderValue::from_static("nosniff"));
    // 別的網站不能用圖片試出這台電腦有沒有 Rondo、有哪些封面
    h.insert("cross-origin-resource-policy", HeaderValue::from_static("same-origin"));
    h.insert(header::REFERRER_POLICY, HeaderValue::from_static("no-referrer"));
    resp
}

/// 會改東西的要求放進獨立的工作做完：視窗關了、手機斷線時，連線這邊會被丟掉，不能讓事情只做一半。
pub(crate) async fn finish(mut req: Request, next: Next) -> Response {
    if req.method() != Method::POST {
        return next.run(req).await;
    }
    let here = Arc::new(());
    req.extensions_mut().insert(Asker(Arc::downgrade(&here)));
    let r = tokio::spawn(next.run(req)).await.unwrap_or_else(|_| internal(crate::steady::BROKE.into()));
    drop(here);
    r
}

/// 送要求來的那一端。斷線時 `finish` 會被丟掉，這裡就看得出來沒有人在等了。
#[derive(Clone)]
struct Asker(Weak<()>);

impl Asker {
    fn gone(&self) -> bool {
        self.0.strong_count() == 0
    }
}

/// 別的網站不能透過瀏覽器控制播放器：檢查 Host、Origin，寫入一律要求 JSON。
async fn guard(State(app): State<Ctx>, req: Request, next: Next) -> Response {
    if !same_site(req.headers(), &[format!("127.0.0.1:{}", app.port), format!("localhost:{}", app.port)]) {
        return StatusCode::FORBIDDEN.into_response();
    }
    if req.method() == Method::POST && !is_json(req.headers()) {
        return StatusCode::UNSUPPORTED_MEDIA_TYPE.into_response();
    }
    // 只是看分析進度不算操作
    if req.uri().path() != "/api/loudness" {
        app.touch();
    }
    let cached = req.uri().path().starts_with("/cover/");
    // 只記路由的樣板；沒有對應路由的網址不記
    let (route, began) = (req.extensions().get::<MatchedPath>().cloned(), Instant::now());
    let r = finish(req, next).await;
    if let Some(route) = route {
        app.report.timed(route.as_str(), began.elapsed());
    }
    protect(r, cached)
}

pub type Ctx = Arc<App>;
pub(crate) type Reply = std::result::Result<Response, Response>;
pub(crate) type Args = Query<HashMap<String, String>>;

/// 已經是文字的 JSON。
fn kept(data: Bytes) -> Response {
    ([(header::CONTENT_TYPE, "application/json; charset=utf-8")], data).into_response()
}

pub(crate) fn js(data: &Value, status: StatusCode) -> Response {
    (status, [(header::CONTENT_TYPE, "application/json; charset=utf-8")], data.to_string()).into_response()
}

/// 連續幾次掃描沒有做完
fn up_tries(db: &Connection) -> i64 {
    crate::update::up_get(db, "scan").and_then(|v| v.as_i64()).unwrap_or(0)
}

pub(crate) fn error(status: StatusCode, msg: impl std::fmt::Display) -> Response {
    js(&json!({"error": msg.to_string()}), status)
}

pub(crate) fn internal(msg: String) -> Response {
    crate::log(&msg);
    error(StatusCode::INTERNAL_SERVER_ERROR, msg)
}

pub(crate) fn bad(what: impl std::fmt::Display) -> Response {
    error(StatusCode::BAD_REQUEST, format!("參數不正確：{what}"))
}

pub(crate) fn not_found() -> Response {
    error(StatusCode::NOT_FOUND, "找不到")
}

pub(crate) fn ok(data: impl Into<Value>) -> Reply {
    Ok(js(&data.into(), StatusCode::OK))
}

pub(crate) fn found(x: Option<Value>) -> Reply {
    x.map_or_else(|| Err(not_found()), ok)
}

/// 網址裡的編號只接受數字。
pub(crate) fn number(s: &str) -> std::result::Result<i64, Response> {
    s.parse().ok().filter(|n| *n >= 0 && !s.starts_with('+')).ok_or_else(not_found)
}

pub(crate) fn page(q: &HashMap<String, String>) -> std::result::Result<(i64, i64), Response> {
    let n = |k: &str, default: i64, top: i64| match q.get(k) {
        Some(v) => v.trim().parse::<i64>().map(|x| x.clamp(0, top)).map_err(|_| bad(k)),
        None => Ok(default),
    };
    Ok((n("limit", 200, 1000)?, n("offset", 0, 1_000_000_000)?))
}

// ---- 查詢 ----

async fn albums(State(app): State<Ctx>) -> Reply {
    ok(app.query(lib::albums).await.map_err(internal)?)
}

async fn album(State(app): State<Ctx>, phone: Option<Extension<Paired>>, Seg(id): Seg<String>) -> Reply {
    let id = number(&id)?;
    let mut a = app.query(move |db| lib::album(db, id)).await.map_err(internal)?;
    if let (Some(a), Some(_)) = (a.as_mut().and_then(Value::as_object_mut), phone) {
        a.remove("folder"); // 手機不需要知道檔案放在哪裡
    }
    found(a)
}

async fn people(State(app): State<Ctx>, Query(mut q): Args) -> Reply {
    let role = q.remove("role");
    ok(app.query(move |db| lib::people(db, role.as_deref())).await.map_err(internal)?)
}

async fn person(State(app): State<Ctx>, Seg(id): Seg<String>) -> Reply {
    let id = number(&id)?;
    found(app.query(move |db| {
        let mut p = lib::person(db, id)?;
        if let Some(p) = &mut p {
            browse::mark(db, &mut p["albums"])?;
            browse::mark(db, &mut p["appears"])?;
        }
        Ok(p)
    }).await.map_err(internal)?)
}

async fn person_tracks(State(app): State<Ctx>, Seg(id): Seg<String>, Query(q): Args) -> Reply {
    let (id, (limit, offset)) = (number(&id)?, page(&q)?);
    ok(app.query(move |db| lib::person_tracks(db, id, q.get("role").map(String::as_str), limit, offset)).await.map_err(internal)?)
}

/// 照讀音排時才會來拿。
async fn browse_yomi(State(app): State<Ctx>) -> Reply {
    app.same("yomi".into(), |_, db| crate::yomi::order(db).map(|o| json!({"people": o.people, "albums": o.albums}))).await
}

async fn tracks(State(app): State<Ctx>, Query(q): Args) -> Reply {
    let (limit, offset) = page(&q)?;
    ok(app.query(move |db| lib::tracks(db, q.get("kind").map_or("all", |k| k), limit, offset)).await.map_err(internal)?)
}

async fn find(State(app): State<Ctx>, Query(q): Args) -> Reply {
    let text: String = q.get("q").map(|s| s.chars().take(200).collect()).unwrap_or_default();
    let me = app.clone();
    ok(app.query(move |db| {
        let mut r = me.searcher(db)?.find(db, &text)?;
        browse::mark(db, &mut r["albums"])?;
        // 音樂庫的標籤沒有寫、線上補到的作者
        let more = crate::ext::credit::find(db, &text)?;
        if !more.is_empty() {
            r["crew"] = json!(more);
        }
        Ok(r)
    }).await.map_err(internal)?)
}

/// 打一句話就放歌：理解成什麼、有哪幾首。只看不播；只是平常的搜尋時是 `null`。
async fn say(State(app): State<Ctx>, Query(q): Args) -> Reply {
    let text: String = q.get("q").map(|s| s.chars().take(200).collect()).unwrap_or_default();
    let me = app.clone();
    ok(app.query(move |db| {
        let x = me.searcher(db)?;
        crate::say::say(db, &*x.names(db)?, &text, lib::now(), || x.found(&text), &mut fastrand::Rng::new())
    }).await.map_err(internal)?)
}

async fn home(State(app): State<Ctx>) -> Reply {
    let me = app.clone();
    Ok(kept(app.query(move |db| me.front(db)).await.map_err(internal)?))
}

/// 沒有給起訖時間就是全部。
async fn stats(State(app): State<Ctx>, Query(q): Args) -> Reply {
    let at = |k: &str, none: f64| q.get(k).map_or(Ok(none), |v| v.parse().ok().filter(|x: &f64| x.is_finite()).ok_or_else(|| bad(k)));
    let (from, to) = (at("from", f64::MIN)?, at("to", f64::MAX)?);
    // 要比的前一段
    let before = if q.contains_key("since") { Some((at("since", 0.0)?, at("until", from)?)) } else { None };
    app.same(format!("stats {from} {to} {before:?}"), move |me, db| crate::stats::full(db, from, to, before, &me.works(db)?)).await
}

async fn today(State(app): State<Ctx>) -> Reply {
    let me = app.clone();
    ok(app.query(move |db| me.today(db)).await.map_err(internal)?)
}

async fn browse_albums(State(app): State<Ctx>) -> Reply {
    app.same("albums".into(), |me, db| browse::albums(db, &*me.facets(db)?)).await
}

async fn browse_works(State(app): State<Ctx>) -> Reply {
    let me = app.clone();
    ok(app.query(move |db| works::list(db, &me.works(db)?.iter().collect::<Vec<_>>())).await.map_err(internal)?)
}

/// 知道的主題歌裡，音樂庫有哪些、還缺哪些；`work` 是只看一部，`peek` 是只問有沒有資料。
/// 沒算好時在背景算，先給上次的，`done` 是 false，過一會再問。
async fn missing(State(app): State<Ctx>, Query(q): Args) -> Reply {
    let me = app.clone();
    ok(ext(&app, move |x| {
        let Some(mark) = x.gaps_mark(me.scans.load(Ordering::SeqCst))? else { return Ok(json!({"on": false, "done": true, "works": []})) };
        if q.contains_key("peek") {
            return Ok(json!({"on": true}));
        }
        let (all, done) = x.gaps(&mark);
        if !done && !x.counting.swap(true, Ordering::SeqCst) {
            let me = Arc::downgrade(&me);
            std::thread::spawn(move || count_gaps(&me));
        }
        let all = all.unwrap_or_default();
        let works = all.as_array().into_iter().flatten().filter(|w| q.get("work").is_none_or(|k| w["key"] == k.as_str())).collect::<Vec<_>>();
        Ok(json!({"on": true, "done": done, "short": x.gaps_short(), "works": works}))
    }).await.map_err(internal)?)
}

/// 算到和現在的音樂庫一樣為止。掃描途中先等著。
fn count_gaps(me: &std::sync::Weak<App>) {
    let stop = || me.upgrade().is_none_or(|a| a.quitting());
    let at: Mutex<Option<String>> = Mutex::default();
    let once = || -> Result<bool> {
        let Some(app) = me.upgrade().filter(|a| !a.quitting()) else { return Ok(true) };
        if app.scanning() {
            return Ok(false);
        }
        let Some(mark) = app.ext.gaps_mark(app.scans.load(Ordering::SeqCst))? else { return Ok(true) };
        if app.ext.gaps(&mark).1 {
            return Ok(true);
        }
        *lock(&at) = Some(mark.clone());
        let works = app.db.read(|db| app.works(db))?;
        // 要算好幾秒，不能一直抓著整個程式：結束、還原備份時要等它
        let x = app.ext.clone();
        drop(app);
        x.count_gaps(mark, &works, &stop)?;
        Ok(false)
    };
    loop {
        let r = crate::steady::attempt("比對還缺的歌", once);
        match r {
            Some(Ok(false)) if !stop() => { std::thread::sleep(Duration::from_millis(100)); continue }
            Some(Ok(_)) => {}
            bad => {
                if let Some(Err(e)) = bad { crate::log(&format!("比對還缺的歌失敗：{e}")) }
                if let (Some(app), Some(mark)) = (me.upgrade(), lock(&at).take()) { app.ext.give_up_gaps(mark) }
            }
        }
        break;
    }
    if let Some(app) = me.upgrade() {
        app.ext.counting.store(false, Ordering::SeqCst);
    }
}

/// 書背的顏色。第一次用到時才算，沒算完的 `done` 是 false，過一會再問。
async fn tints(State(app): State<Ctx>) -> Reply {
    let me = app.clone();
    let (tints, done) = app.query(move |db| Ok(me.tints.get(lib::covers_in_use(db)?))).await.map_err(internal)?;
    ok(json!({"done": done, "tints": tints}))
}

async fn browse_people(State(app): State<Ctx>, Query(mut q): Args) -> Reply {
    let role = q.remove("role");
    app.same(format!("people {}", role.as_deref().unwrap_or_default()), move |_, db| browse::people(db, role.as_deref())).await
}

/// 整個音樂庫照這個順序；照次數排的會跟著播放變，不留。
fn steady(sort: &str) -> bool {
    matches!(sort, "" | "title" | "artist" | "album" | "year" | "added" | "dur")
}

async fn whole(app: &Ctx, sort: String, desc: bool) -> Reply {
    app.same(format!("tracks {sort} {desc}"), move |_, db| Ok(lib::picked_ids(db, "all", "", &sort, desc)?.unwrap_or_default())).await
}

/// 整份清單的編號；內容由 `/api/rows` 依畫面需要分段取。
async fn track_ids(State(app): State<Ctx>, Query(q): Args) -> Reply {
    let mut b = Map::new();
    for k in ["kind", "role", "person", "with", "album", "list", "tag", "work", "q", "sort", "desc"] {
        if let Some(v) = q.get(k) {
            b.insert(k.into(), json!(v));
        }
    }
    // 曲目頁：整個音樂庫，沒有篩選
    let text = |k: &str| b.get(k).and_then(Value::as_str).unwrap_or_default().to_string();
    let (sort, desc) = (text("sort"), text("desc") == "1");
    if text("kind") == "all" && b.keys().all(|k| matches!(k.as_str(), "kind" | "sort" | "desc")) && steady(&sort) {
        return whole(&app, sort, desc).await;
    }
    ok(ids_of(&app, &Value::Object(b)).await?)
}

async fn track_rows(State(app): State<Ctx>, Query(q): Args) -> Reply {
    let list: Vec<i64> = q.get("ids").map_or("", |s| s).split(',').map(|s| number(s.trim())).collect::<std::result::Result<_, _>>().map_err(|_| bad("ids"))?;
    if list.len() > 400 {
        return Err(bad("ids"));
    }
    ok(app.query(move |db| lib::tracks_by_id(db, &list)).await.map_err(internal)?)
}

async fn window(State(app): State<Ctx>, body: Bytes) -> Reply {
    let b: Value = serde_json::from_slice(&body).map_err(bad)?;
    if let Some(on) = b.get("mini") {
        let on = on.as_bool().ok_or_else(|| bad("mini"))?;
        app.tray.mini.get().ok_or_else(not_found)?(on);
        app.stop_comparing().await;
        return ok(json!({"ok": true}));
    }
    // 外觀由網頁自己記；這裡只留一份，讓視窗在網頁載入前就用對的底色
    if let Some(look) = b["look"].as_str() {
        let look = json!({"shelf": look == "shelf", "plain": b["plain"] == true});
        app.db.write(move |db| lib::kv_set(db, "look", &look)).await.map_err(internal)?;
        return ok(json!({"ok": true}));
    }
    // 語言也是網頁自己記；這裡的給系統匣、選檔案的視窗與開不起來時的訊息用
    if let Some(lang) = b["lang"].as_str() {
        if !crate::lang::write(app.home(), lang).map_err(|e| internal(e.to_string()))? {
            return Err(bad("lang"));
        }
        app.tray.named.get().into_iter().for_each(|f| f());
        return ok(json!({"ok": true}));
    }
    let on = b["full"].as_bool().ok_or_else(|| bad("full"))?;
    app.full_screen.get().ok_or_else(not_found)?(on);
    ok(json!({"ok": true}))
}

/// 只取目前這首前後的範圍，五萬首的佇列也不會卡。
async fn queue_view(State(app): State<Ctx>) -> Reply {
    let (ids, index) = app.player.queue();
    let lo = (index - 20).max(0) as usize;
    let part = ids.get(lo..(lo + 320).min(ids.len())).unwrap_or_default().to_vec();
    let mut tracks = app.query(move |db| lib::tracks_by_id(db, &part)).await.map_err(internal)?;
    let radio = lock(&app.radio);
    for t in &mut tracks {
        if let Some(w) = t["id"].as_i64().and_then(|i| radio.why.get(&i)) {
            t["why"] = w.clone();
        }
    }
    ok(json!({"start": lo, "tracks": tracks}))
}

/// 加到佇列，和電腦上按的一樣可以復原。
pub(crate) async fn queued(app: &Ctx, ids: Vec<i64>, next: bool) -> Reply {
    if app.player.queue().0.len() + ids.len() > zone::MOST {
        return Err(error(StatusCode::CONFLICT, "佇列太長了"));
    }
    let old = app.before(true);
    app.chosen(&ids);
    let r = app.player.add(ids, next).await;
    app.done(old, None);
    r.map_err(|e| error(StatusCode::CONFLICT, e))?;
    ok(json!({"ok": true}))
}

/// 只接受自己產生的檔名，不可能讀到縮圖資料夾以外的檔案。
async fn cover(State(app): State<Ctx>, Seg(name): Seg<String>) -> Reply {
    let valid = name.strip_suffix("_s.jpg").or(name.strip_suffix("_l.jpg"))
        .is_some_and(|h| h.len() == 20 && h.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')));
    if !valid {
        return Err(not_found());
    }
    let file = app.cache.join(name);
    let data = tokio::task::spawn_blocking(move || std::fs::read(file)).await.ok().and_then(|r| r.ok()).ok_or_else(not_found)?;
    Ok(([(header::CONTENT_TYPE, "image/jpeg"), (header::CACHE_CONTROL, "public, max-age=31536000, immutable")], data).into_response())
}

/// 介面檔案編進執行檔，只有這份清單裡的路徑存在。
pub(crate) fn part(path: &str) -> Option<(&'static str, &'static [u8])> {
    Some(match path {
        "/" | "/index.html" => ("text/html; charset=utf-8", include_bytes!("../../web/index.html")),
        "/app.js" => ("text/javascript; charset=utf-8", include_bytes!("../../web/app.js")),
        "/air.js" => ("text/javascript; charset=utf-8", include_bytes!("../../web/air.js")),
        "/ui.js" => ("text/javascript; charset=utf-8", include_bytes!("../../web/ui.js")),
        "/items.js" => ("text/javascript; charset=utf-8", include_bytes!("../../web/items.js")),
        "/say.js" => ("text/javascript; charset=utf-8", include_bytes!("../../web/say.js")),
        "/palette.js" => ("text/javascript; charset=utf-8", include_bytes!("../../web/palette.js")),
        "/versions.js" => ("text/javascript; charset=utf-8", include_bytes!("../../web/versions.js")),
        "/queue-drag.js" => ("text/javascript; charset=utf-8", include_bytes!("../../web/queue-drag.js")),
        "/playlist-tools.js" => ("text/javascript; charset=utf-8", include_bytes!("../../web/playlist-tools.js")),
        "/stats.js" => ("text/javascript; charset=utf-8", include_bytes!("../../web/stats.js")),
        "/match.js" => ("text/javascript; charset=utf-8", include_bytes!("../../web/match.js")),
        "/player.js" => ("text/javascript; charset=utf-8", include_bytes!("../../web/player.js")),
        "/pages.js" => ("text/javascript; charset=utf-8", include_bytes!("../../web/pages.js")),
        "/settings.js" => ("text/javascript; charset=utf-8", include_bytes!("../../web/settings.js")),
        "/phone-settings.js" => ("text/javascript; charset=utf-8", include_bytes!("../../web/phone-settings.js")),
        "/playlist.js" => ("text/javascript; charset=utf-8", include_bytes!("../../web/playlist.js")),
        "/playlist-pick.js" => ("text/javascript; charset=utf-8", include_bytes!("../../web/playlist-pick.js")),
        "/playlist-rule.js" => ("text/javascript; charset=utf-8", include_bytes!("../../web/playlist-rule.js")),
        "/playlist-import.js" => ("text/javascript; charset=utf-8", include_bytes!("../../web/playlist-import.js")),
        "/moved.js" => ("text/javascript; charset=utf-8", include_bytes!("../../web/moved.js")),
        "/quiz.js" => ("text/javascript; charset=utf-8", include_bytes!("../../web/quiz.js")),
        "/alarm.js" => ("text/javascript; charset=utf-8", include_bytes!("../../web/alarm.js")),
        "/scans.js" => ("text/javascript; charset=utf-8", include_bytes!("../../web/scans.js")),
        "/season.js" => ("text/javascript; charset=utf-8", include_bytes!("../../web/season.js")),
        "/chain.js" => ("text/javascript; charset=utf-8", include_bytes!("../../web/chain.js")),
        "/stickers.js" => ("text/javascript; charset=utf-8", include_bytes!("../../web/stickers.js")),
        "/tidy.js" => ("text/javascript; charset=utf-8", include_bytes!("../../web/tidy.js")),
        "/welcome.js" => ("text/javascript; charset=utf-8", include_bytes!("../../web/welcome.js")),
        "/edit.js" => ("text/javascript; charset=utf-8", include_bytes!("../../web/edit.js")),
        "/eq.js" => ("text/javascript; charset=utf-8", include_bytes!("../../web/eq.js")),
        "/look.js" => ("text/javascript; charset=utf-8", include_bytes!("../../web/look.js")),
        "/first.js" => ("text/javascript; charset=utf-8", include_bytes!("../../web/first.js")),
        "/lang-zh-Hans.js" => ("text/javascript; charset=utf-8", include_bytes!("../../web/lang-zh-Hans.js")),
        "/lang-ja.js" => ("text/javascript; charset=utf-8", include_bytes!("../../web/lang-ja.js")),
        "/lang-en.js" => ("text/javascript; charset=utf-8", include_bytes!("../../web/lang-en.js")),
        "/lang.css" => ("text/css; charset=utf-8", include_bytes!("../../web/lang.css")),
        "/missing.js" => ("text/javascript; charset=utf-8", include_bytes!("../../web/missing.js")),
        "/missing.css" => ("text/css; charset=utf-8", include_bytes!("../../web/missing.css")),
        "/sofa.js" => ("text/javascript; charset=utf-8", include_bytes!("../../web/sofa.js")),
        "/shelf.js" => ("text/javascript; charset=utf-8", include_bytes!("../../web/shelf.js")),
        "/plain.css" => ("text/css; charset=utf-8", include_bytes!("../../web/plain.css")),
        "/shelf.css" => ("text/css; charset=utf-8", include_bytes!("../../web/shelf.css")),
        "/update.js" => ("text/javascript; charset=utf-8", include_bytes!("../../web/update.js")),
        "/far.js" => ("text/javascript; charset=utf-8", include_bytes!("../../web/far.js")),
        "/report.js" => ("text/javascript; charset=utf-8", include_bytes!("../../web/report.js")),
        "/wave.js" => ("text/javascript; charset=utf-8", include_bytes!("../../web/wave.js")),
        "/style.css" => ("text/css; charset=utf-8", include_bytes!("../../web/style.css")),
        "/icon.svg" => ("image/svg+xml", include_bytes!("../../web/icon.svg")),
        _ => return None,
    })
}

pub(crate) async fn asset(req: Request) -> Response {
    give(&req, part(req.uri().path()))
}

pub(crate) fn give(req: &Request, found: Option<(&'static str, &'static [u8])>) -> Response {
    let Some((kind, data)) = found else { return not_found() };
    if !matches!(*req.method(), Method::GET | Method::HEAD) {
        return StatusCode::METHOD_NOT_ALLOWED.into_response();
    }
    file(req.headers(), kind, data)
}

/// 內容的記號。壓縮過與沒壓縮的共用一個，所以是弱的。
pub(crate) fn mark(data: &[u8]) -> HeaderValue {
    let mut sum = std::hash::DefaultHasher::new();
    data.hash(&mut sum);
    HeaderValue::from_str(&format!("W/\"{:016x}\"", sum.finish())).expect("只有英數字")
}

/// 附上記號：瀏覽器已經有同一份時只回 304，不重送，也不必重新編譯程式。
pub(crate) fn file(h: &HeaderMap, kind: &'static str, data: impl Into<Bytes>) -> Response {
    let data = data.into();
    let tag = mark(&data);
    let mut r = if has(h, &tag) { StatusCode::NOT_MODIFIED.into_response() } else { ([(header::CONTENT_TYPE, kind)], data).into_response() };
    r.headers_mut().insert(header::ETAG, tag);
    r
}

/// 對方手上的就是這一份。
pub(crate) fn has(h: &HeaderMap, tag: &HeaderValue) -> bool {
    h.get(header::IF_NONE_MATCH).is_some_and(|v| v.as_bytes().split(|b| *b == b',').any(|x| x.trim_ascii() == tag.as_bytes()))
}

// ---- WebSocket ----

async fn ws(State(app): State<Ctx>, phone: Option<Extension<Paired>>, up: WebSocketUpgrade) -> Response {
    up.max_message_size(1 << 16).max_frame_size(1 << 16).on_upgrade(move |s| async move {
        app.sockets.fetch_add(1, Ordering::SeqCst);
        if phone.is_none() {
            app.up.seen();
        }
        talk(&app, s, phone.map(|p| p.0 .0)).await;
        app.sockets.fetch_sub(1, Ordering::SeqCst);
    })
}

async fn talk(app: &Ctx, mut s: WebSocket, phone: Option<i64>) {
    let mut change = app.remote.watch();
    let mut events = app.events.subscribe();
    let mut quit = app.quit.subscribe();
    let mut fresh = true;
    let mut beat = tokio::time::interval(Duration::from_secs(25));
    beat.tick().await;
    let mut heard = true;
    loop {
        if phone.is_some_and(|p| !app.remote.valid(p)) {
            return;
        }
        if fresh {
            for m in [Some(app.snapshot(true).await), phone.is_none().then(|| app.scan_state())].into_iter().flatten() {
                if s.send(Message::Text(m.to_string().into())).await.is_err() {
                    return;
                }
            }
            fresh = false;
        }
        tokio::select! {
            e = events.recv() => match e {
                Ok((_, false)) if phone.is_some() => {}
                Ok((text, _)) => if s.send(Message::Text(text)).await.is_err() { return },
                // 對方太慢漏掉了一些，重送完整狀態
                Err(broadcast::error::RecvError::Lagged(_)) => fresh = true,
                Err(_) => return,
            },
            m = s.recv() => match m {
                Some(Ok(Message::Close(_)) | Err(_)) | None => return,
                Some(Ok(_)) => heard = true,
            },
            _ = beat.tick() => {
                if !heard || s.send(Message::Ping(Bytes::new())).await.is_err() {
                    return;
                }
                heard = false;
            }
            // 撤銷或關掉遙控時，回到最上面重新檢查
            _ = async { drop(change.changed().await) }, if phone.is_some() => {}
            _ = async { drop(quit.wait_for(|q| *q).await) } => return,
        }
    }
}

// ---- 控制 ----

fn truthy(v: &Value) -> bool {
    match v {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64() != Some(0.0),
        Value::String(s) => !s.is_empty(),
        Value::Array(a) => !a.is_empty(),
        Value::Object(o) => !o.is_empty(),
    }
}

fn float(b: &Value, k: &str) -> std::result::Result<f64, Response> {
    match &b[k] {
        Value::Number(n) => n.as_f64(),
        Value::String(s) => s.trim_matches(is_space).parse().ok(),
        _ => None,
    }.filter(|x: &f64| x.is_finite()).ok_or_else(|| bad(k))
}

pub(crate) fn to_int(v: &Value) -> Option<i64> {
    match v {
        Value::Number(n) => n.as_i64().or_else(|| n.as_f64().filter(|f| f.abs() < 9e15).map(|f| f as i64)),
        Value::String(s) => s.trim_matches(is_space).parse().ok(),
        _ => None,
    }
}

fn int(b: &Value, k: &str) -> std::result::Result<i64, Response> {
    to_int(&b[k]).ok_or_else(|| bad(k))
}

/// 歌曲來源：直接給 ids，或給專輯 / 人物 / 清單，由這裡展開。
pub(crate) async fn ids_of(app: &Ctx, b: &Value) -> std::result::Result<Vec<i64>, Response> {
    if let Some(ids) = b.get("ids") {
        return ids.as_array().and_then(|v| v.iter().map(to_int).collect()).ok_or_else(|| bad("ids"));
    }
    if let Some(list) = b.get("albums") {
        // 照選的順序一張接一張，和一張一張加完全相同
        let list: Vec<i64> = list.as_array().and_then(|v| v.iter().map(to_int).collect()).ok_or_else(|| bad("albums"))?;
        return app.query(move |db| {
            let homes = crate::discs::homes(db)?;
            let list: Vec<i64> = list.iter().map(|a| homes.get(a).copied().unwrap_or(*a)).collect();
            let mut at: HashMap<i64, Vec<i64>> = HashMap::new();
            let mut q = db.prepare(&format!("SELECT COALESCE(s.main,t.album_id),t.id FROM tracks t{} WHERE t.album_id IN (SELECT value FROM json_each(?)) ORDER BY 1,{}", lib::DISCS, lib::WITHIN)).map_err(|e| e.to_string())?;
            for r in q.query_map([json!(crate::discs::every(db, &list)?).to_string()], |r| Ok((r.get(0)?, r.get(1)?))).map_err(|e| e.to_string())? {
                let (album, id) = r.map_err(|e| e.to_string())?;
                at.entry(album).or_default().push(id);
            }
            Ok(list.iter().filter_map(|a| at.get(a)).flatten().copied().collect())
        }).await.map_err(internal);
    }
    if b.get("album").is_some() {
        let id = int(b, "album")?;
        return app.query(move |db| lib::album_ids(db, id)).await.map_err(internal);
    }
    if b.get("person").is_some() {
        let (id, role) = (int(b, "person")?, b["role"].as_str().map(str::to_string));
        if !b["with"].is_null() {
            let with = int(b, "with")?;
            return app.query(move |db| lib::shared_track_ids(db, id, role.as_deref(), with)).await.map_err(internal);
        }
        return app.query(move |db| lib::person_track_ids(db, id, role.as_deref())).await.map_err(internal);
    }
    if let Some(key) = b.get("work") {
        let (key, me) = (key.as_str().ok_or_else(|| bad("work"))?.to_string(), app.clone());
        return app.query(move |db| me.works(db)?.iter().find(|w| w.key == key).map_or(Ok(Vec::new()), |w| works::tracks(db, w))).await.map_err(internal);
    }
    if let Some(ids) = lists::source(app, b).await? {
        return Ok(ids);
    }
    match b["kind"].as_str() {
        Some(k @ ("all" | "liked" | "recent")) => {
            let k = k.to_string();
            let text = |k: &str| b[k].as_str().unwrap_or_default().chars().take(200).collect::<String>();
            let (q, sort, desc) = (text("q"), text("sort"), b["desc"] == true || b["desc"] == "1");
            if k == "all" && q.is_empty() && sort.is_empty() && b["shuffle"] == true {
                return app.query(lib::every_id).await.map_err(internal);
            }
            if k == "all" && q.is_empty() && steady(&sort) {
                // 畫面上剛列過的，不必再排一次
                let r = axum::body::to_bytes(whole(app, sort, desc).await?.into_body(), usize::MAX).await.map_err(|e| internal(e.to_string()))?;
                return serde_json::from_slice(&r).map_err(|e| internal(e.to_string()));
            }
            app.query(move |db| lib::picked_ids(db, &k, &q, &sort, desc)).await.map_err(internal)?.ok_or_else(|| bad("sort"))
        }
        // 不認得的來源要說出來；回空清單的話，按了播放什麼都不會發生
        _ => Err(error(StatusCode::BAD_REQUEST, "沒有指定要播放什麼")),
    }
}

/// 手機能用的操作；沒列在這裡的一律不行。
const PHONE_ACTIONS: [&str; 19] = ["play", "sleep", "add", "move", "undo", "toggle", "next", "prev", "seek", "goto", "remove", "clear", "radio", "radio_off", "shuffle", "repeat", "volume", "output", "like"];

async fn act(State(app): State<Ctx>, phone: Option<Extension<Paired>>, Extension(asker): Extension<Asker>, Seg(action): Seg<String>, body: Bytes) -> Reply {
    let b: Value = serde_json::from_slice(&body).map_err(bad)?;
    if !b.is_object() {
        return Err(bad("JSON"));
    }
    // 輸出裝置可以換，獨占模式是設定
    if phone.is_some() && (!PHONE_ACTIONS.contains(&action.as_str()) || (action == "output" && b.as_object().is_none_or(|b| b.keys().any(|k| k != "device")))) {
        return Err(error(StatusCode::FORBIDDEN, "手機不能改這個設定"));
    }
    let p = &app.player;
    if ["play", "goto", "next", "prev", "toggle"].contains(&action.as_str()) {
        app.health.gave_up();
    }
    match action.as_str() {
        "play" => {
            let mut ids = ids_of(&app, &b).await?;
            let at = match lists::start(&app, &b, &mut ids).await? {
                Some(n) => n,
                None => b["start"].as_i64().and_then(|s| ids.iter().position(|i| *i == s)).unwrap_or(0),
            };
            if ids.is_empty() {
                return ok(json!({"ok": true})); // 空清單不打斷正在播的電台
            }
            let name = app.name_of(&b).await;
            // 手機等不到回覆，已經改由手機自己播：這邊放好，但不出聲
            app.put_on(ids, at as i64, truthy(&b["shuffle"]), name, || b["or_here"] == true && asker.gone()).await
        }
        "add" => {
            let ids = ids_of(&app, &b).await?;
            // 把整個佇列再加一次就是兩倍，幾十次就能用完記憶體；手機不能這樣拖垮電腦
            let have = p.queue().0.len();
            if phone.is_some() && have > 0 && have + ids.len() > zone::MOST {
                return Err(error(StatusCode::CONFLICT, "佇列太長了"));
            }
            let at = b.get("at").map(|_| int(&b, "at")).transpose()?;
            let (old, n) = (app.before(true), ids.len());
            app.chosen(&ids);
            let r = match at {
                Some(at) => p.add_at(ids, at).await,
                None => p.add(ids, truthy(&b["next"])).await,
            };
            app.done(old, None);
            if r.is_ok() {
                return ok(json!({"ok": true, "added": n}));
            }
            r
        }
        "move" => {
            let (i, id, to) = (int(&b, "index")?, int(&b, "id")?, int(&b, "to")?);
            // 手機看到的位置可能過時了：帶了目標那首（空的是最後面）就認歌，不只認位置
            let before = b.get("before").map(|v| if v.is_null() { Ok(None) } else { int(&b, "before").map(Some) }).transpose()?;
            let old = app.before(true);
            let r = match before {
                Some(song) => p.shift_song(i, id, to, song).await,
                None => p.shift_to(i, id, to).await.map(|()| true),
            };
            app.done(old, None);
            if r == Ok(false) {
                return Err(error(StatusCode::CONFLICT, "佇列已經變動，請再試一次"));
            }
            r.map(drop)
        }
        "undo" => app.undo().await,
        "switch" => match app.switch(int(&b, "id")?).await {
            Ok(false) => return Err(not_found()),
            r => r.map(drop),
        },
        "toggle" => p.toggle().await,
        "next" => p.next().await,
        "prev" => p.prev().await,
        "seek" => p.seek(float(&b, "to")?).await,
        "goto" if b["id"].is_null() => p.goto(int(&b, "index")?).await,
        "goto" => p.goto_song(int(&b, "index")?, int(&b, "id")?).await,
        "remove" => {
            let i = int(&b, "index")?;
            // 帶了編號就認歌：連按時，後面的位置已經往前移了
            let song = if b["id"].is_null() { None } else { Some(int(&b, "id")?) };
            let old = app.before(true);
            let gone = match song {
                Some(id) => old.ids().contains(&id).then_some(id),
                None => usize::try_from(i).ok().and_then(|i| old.ids().get(i).copied()),
            };
            if let Some(id) = gone {
                let mut r = lock(&app.radio);
                if r.seed.is_some() && !r.gone.contains(&id) {
                    r.gone.push(id);
                    app.keep_radio(&r);
                }
            }
            let r = match song {
                Some(id) => p.remove_song(i, id).await.map(drop),
                None => p.remove(i).await,
            };
            app.done(old, None);
            r
        }
        "clear" => {
            let old = app.before(false);
            app.dial(None);
            let r = p.clear().await;
            app.done(old, Some(String::new()));
            r
        }
        "radio" => {
            let (seed, old) = (Seed::load(&b).ok_or_else(|| bad("track"))?, app.before(false));
            app.play_radio(seed).await?;
            app.done(old, Some(app.name_of(&b).await));
            Ok(())
        }
        "radio_off" => {
            app.dial(None);
            app.changed(true);
            Ok(())
        }
        "taste" => {
            let (id, v) = (int(&b, "id")?, int(&b, "v")?);
            app.db.write(move |db| {
                if v >= 0 {
                    mute::set(db, "track", id, false)?;
                }
                lib::rate(db, id, v)
            }).await.map_err(internal)?;
            if v < 0 { app.less(Some(id)).await } else { Ok(()) }
        }
        "mute" => {
            let (id, kind) = (int(&b, "id")?, b["kind"].as_str().filter(|k| matches!(*k, "track" | "album" | "person")).ok_or_else(|| bad("kind"))?.to_string());
            let on = truthy(b.get("on").ok_or_else(|| bad("on"))?);
            let (tell, known) = std::sync::mpsc::channel();
            let of = kind.clone();
            app.db.write(move |db| { let _ = tell.send(mute::set(db, &of, id, on)?); Ok(()) }).await.map_err(internal)?;
            if known.recv() != Ok(true) {
                return Err(not_found());
            }
            if on { app.less((kind == "track").then_some(id)).await } else { Ok(()) }
        }
        "auto" => {
            let on = truthy(b.get("on").ok_or_else(|| bad("on"))?);
            {
                let mut r = lock(&app.radio);
                r.auto = on;
                app.keep_radio(&r);
            }
            app.changed(false);
            Ok(())
        }
        "sleep" => {
            let to = match b["mode"].as_str() {
                Some("off") => None,
                Some("track") => Some(Sleep::Track),
                Some("album") => Some(Sleep::Album),
                Some("time") => {
                    let m = float(&b, "minutes")?;
                    if !(m > 0.0 && m <= 1440.0) {
                        return Err(bad("minutes"));
                    }
                    Some(Sleep::At(Instant::now() + Duration::from_secs_f64(m * 60.0)))
                }
                _ => return Err(bad("mode")),
            };
            p.set_sleep(to).await
        }
        "shuffle" => {
            let old = app.before(true);
            let r = p.shuffle_rest().await;
            app.done(old, None);
            r
        }
        "repeat" => p.set_repeat(b.get("mode").ok_or_else(|| bad("mode"))?.as_str().unwrap_or("off")).await,
        // 拖著音量時換了播放機：那個數字是給原本那台的，用在另一台可能突然很大聲
        "volume" if b["on"].as_str().is_some_and(|on| { let now = p.device(); on != now && (far::is(on) || far::is(&now)) }) => Ok(()),
        "volume" if !b["by"].is_null() => app.volume_by(float(&b, "by")?).await,
        "volume" => app.volume(float(&b, "to")?).await,
        "output" if !b["fixed"].is_null() => app.fix_volume(truthy(&b["fixed"])).await,
        "output" if !b["each"].is_null() => app.each_volume(truthy(&b["each"])).await,
        "output" if !b["rest"].is_null() => {
            p.far.set_rest(truthy(&b["rest"]));
            app.changed(false);
            app.keep_far().await
        }
        "output" if !b["more"].is_null() => {
            let on = truthy(&b["more"]);
            app.more.store(on, Ordering::SeqCst);
            app.db.write(move |db| lib::kv_set(db, "far_more", &json!(on))).await
        }
        "output" if !b["fine"].is_null() => p.set_fine(truthy(&b["fine"])).await,
        "output" => {
            let at = match b["at"].as_str() { Some(a) => Some(a.parse().map_err(|_| bad("at"))?), None => None };
            app.output_to(b["device"].as_str(), Some(&b["exclusive"]).filter(|v| !v.is_null()).map(truthy), at, phone.is_some()).await?;
            Ok(())
        }
        "like" => {
            let (id, on) = (int(&b, "id")?, truthy(b.get("on").ok_or_else(|| bad("on"))?));
            let r = app.db.write(move |db| lib::like(db, id, on)).await;
            app.changed(false);
            r
        }
        _ => return Err(not_found()),
    }.map_err(internal)?;
    ok(json!({"ok": true}))
}

/// 電台不播的歌、專輯與人物。
async fn muted(State(app): State<Ctx>) -> Reply {
    ok(app.query(mute::view).await.map_err(internal)?)
}

/// 說過多播（1）與不播（-1）的歌。
async fn rated(State(app): State<Ctx>) -> Reply {
    ok(json!(app.query(lib::rated).await.map_err(internal)?))
}

/// 可以選的輸出裝置。網路播放機先給認得的，在背景再找一次，有變時送出 `outputs`。
/// 手機只看得到它能選的；找到了但還沒在電腦上選過的只給名字（`first`），畫面才說得出來。
async fn outputs(State(app): State<Ctx>, phone: Option<Extension<Paired>>) -> Reply {
    let all = app.player.devices().await.map_err(internal)?;
    let mut list: Vec<Value> = all.as_array().into_iter().flatten().filter(|d| d["name"].as_str().is_some_and(crate::player::speaker)).cloned().collect();
    let (mut players, mut first) = (app.player.far_list(), Vec::new());
    if phone.is_some() {
        first = players.extract_if(.., |d| d["kept"] == false).filter(|d| d["other"].is_null()).map(|d| d["description"].clone()).take(3).collect();
    }
    list.extend(players);
    let me = Arc::downgrade(&app);
    far::Desk::look(&app.player, move || if let Some(app) = me.upgrade() { app.broadcast(&json!({"type": "outputs"})) });
    ok(json!({"devices": list, "first": first, "device": app.player.device(), "rest": app.player.far.rest(), "more": app.more.load(Ordering::SeqCst), "barred": app.player.far.barred()}))
}

/// 找不到的播放機用 IP 加進來（`at`），或不再列出（`forget`）。
async fn output_at(State(app): State<Ctx>, body: Bytes) -> Reply {
    let b: Value = serde_json::from_slice(&body).map_err(bad)?;
    if let Some(id) = b["forget"].as_str() {
        app.player.far.forget(id);
        app.keep_far().await.map_err(internal)?;
        return ok(json!({"ok": true}));
    }
    let at = b["at"].as_str().map(str::trim).filter(|a| !a.is_empty() && a.len() < 300).ok_or_else(|| bad("at"))?;
    let id = app.player.far.add(at).await.map_err(|e| error(StatusCode::NOT_FOUND, e))?;
    let v = app.player.far.save();
    app.db.post(move |db| lib::kv_set(db, "far", &v));
    app.broadcast(&json!({"type": "outputs"}));
    ok(json!({"name": id}))
}

// ---- 等化器 ----

/// 加入一個 SOFA 檔，現在的裝置就用它。
async fn sofa_add(State(app): State<Ctx>, body: Bytes) -> Reply {
    let b: Value = serde_json::from_slice(&body).map_err(bad)?;
    let data = b["data"].as_str().and_then(|d| base64::Engine::decode(&base64::engine::general_purpose::STANDARD, d).ok()).ok_or_else(|| bad("data"))?;
    let name = b["name"].as_str().unwrap_or_default().to_string();
    drop((b, body));
    // 一次讀一個，讀檔可能要好幾秒
    let _one = app.sofa_one.lock().await;
    if lock(&app.sofas).len() >= sofa::MOST {
        return Err(error(StatusCode::BAD_REQUEST, "SOFA 檔已經太多了，先移除一個"));
    }
    let (exe, dir) = (app.player.exe().to_path_buf(), app.sofa_dir());
    let new = tokio::task::spawn_blocking(move || sofa::read(&exe, &dir, &name, &data)).await.map_err(|e| internal(e.to_string()))?;
    let new = new.map_err(|m| error(StatusCode::BAD_REQUEST, m))?;
    let id = new.id;
    lock(&app.sofas).push(new);
    app.keep_sofas().await.map_err(internal)?;
    app.use_sofa(Some(id)).await.map_err(internal)?;
    ok(json!({"id": id}))
}

async fn eq_view(State(app): State<Ctx>) -> Reply {
    let mut v = lock(&app.eq).json();
    // 播到網路播放機時，看到與改到的都是電腦的裝置，切回來才用得到
    let device = app.player.home();
    let out = lock(&app.outputs).get(&device);
    v["cross"] = json!(out.cross);
    let all: Vec<Value> = lock(&app.sofas).iter().map(|s| json!({"id": s.id, "name": s.name})).collect();
    v["sofa"] = json!(out.sofa.filter(|n| all.iter().any(|s| s["id"] == *n)));
    v["sofas"] = json!(all);
    v["sofa_size"] = json!(sofa::SIZE);
    v["compare"] = json!(app.compare.load(Ordering::SeqCst));
    v["device"] = json!(device);
    ok(v)
}

async fn eq_edit(State(app): State<Ctx>, body: Bytes) -> Reply {
    let b: Value = serde_json::from_slice(&body).map_err(bad)?;
    let device = app.player.home();
    if let Some(on) = b.get("compare") {
        app.compare.store(on.as_bool().ok_or_else(|| bad("compare"))?, Ordering::SeqCst);
        app.player.refilter().await.map_err(internal)?;
        return ok(json!({"ok": true}));
    }
    if b.get("cross").is_some() {
        let n = usize::try_from(int(&b, "cross")?).ok().filter(|n| *n <= eq::CROSS.len()).ok_or_else(|| bad("cross"))?;
        lock(&app.outputs).edit(&device, |o| (o.cross, o.sofa) = (n, None));
        app.keep_outputs().await.map_err(internal)?;
        app.player.refilter().await.map_err(internal)?;
        return ok(json!({"ok": true}));
    }
    if b.get("sofa").is_some() {
        let id = int(&b, "sofa")?;
        if !lock(&app.sofas).iter().any(|s| s.id == id) {
            return Err(not_found());
        }
        app.use_sofa(Some(id)).await.map_err(internal)?;
        return ok(json!({"ok": true}));
    }
    if b.get("drop_sofa").is_some() {
        let id = int(&b, "drop_sofa")?;
        lock(&app.sofas).retain(|s| s.id != id);
        lock(&app.outputs).drop_sofa(id);
        app.keep_sofas().await.map_err(internal)?;
        app.keep_outputs().await.map_err(internal)?;
        app.player.refilter().await.map_err(internal)?;
        return ok(json!({"ok": true}));
    }
    // 改了設定就回到聽得到效果的狀態
    app.compare.store(false, Ordering::SeqCst);
    let id = {
        let mut e = lock(&app.eq);
        let id = if let Some(v) = b.get("save") {
            e.save(Set::parse(v).ok_or_else(|| bad("save"))?).map_err(bad)?
        } else if let Some(v) = b.get("import") {
            let new = Set::import(v["name"].as_str().unwrap_or_default(), v["text"].as_str().ok_or_else(|| bad("text"))?);
            e.save(new.map_err(|m| error(StatusCode::BAD_REQUEST, m))?).map_err(bad)?
        } else if b.get("delete").is_some() {
            let id = int(&b, "delete")?;
            e.delete(id);
            id
        } else {
            let id = int(&b, "use")?;
            if !e.select(b["device"].as_str().unwrap_or(&device), id, truthy(&b["on"])) {
                return Err(not_found());
            }
            id
        };
        id
    };
    // 輪到自己寫的時候才取內容，先後交錯也不會把舊的寫回去
    let me = app.clone();
    app.db.write(move |db| { let v = lock(&me.eq).json(); lib::kv_set(db, "eq", &v) }).await.map_err(internal)?;
    app.player.refilter().await.map_err(internal)?;
    ok(json!({"id": id}))
}

// ---- 音量平衡與桌面 ----

async fn loudness_view(State(app): State<Ctx>) -> Reply {
    ok(app.loudness.status())
}

async fn loudness_edit(State(app): State<Ctx>, body: Bytes) -> Reply {
    let b: Value = serde_json::from_slice(&body).map_err(bad)?;
    let mode = match b.get("mode") {
        Some(m) => Some(m.as_str().and_then(Mode::parse).ok_or_else(|| bad("mode"))?),
        None => None,
    };
    let paused = match b.get("paused") {
        Some(p) => Some(p.as_bool().ok_or_else(|| bad("paused"))?),
        None => None,
    };
    app.loudness.set(mode, paused).await.map_err(internal)?;
    if mode.is_some() {
        app.player.refilter().await.map_err(internal)?;
    }
    app.tell_loudness();
    ok(app.loudness.status())
}

async fn desk_view(State(app): State<Ctx>) -> Reply {
    let mut v = app.tray.json();
    // 網頁拿來對照：清掉瀏覽器資料或換了電腦，兩邊會不一樣
    let lang = crate::lang::read(app.home());
    if lang != crate::lang::BASE {
        v["lang"] = json!(lang);
    }
    ok(v)
}

async fn desk_edit(State(app): State<Ctx>, body: Bytes) -> Reply {
    let b: Value = serde_json::from_slice(&body).map_err(bad)?;
    if let Some(on) = b.get("keys") {
        app.tray.keys.store(on.as_bool().ok_or_else(|| bad("keys"))?, Ordering::SeqCst);
        app.tray.apply_keys();
    } else {
        app.tray.keep.store(b["tray"].as_bool().ok_or_else(|| bad("tray"))?, Ordering::SeqCst);
    }
    let v = app.tray.saved();
    app.db.write(move |db| lib::kv_set(db, "desk", &v)).await.map_err(internal)?;
    ok(app.tray.json())
}

// ---- 外部資料 ----

/// 這些查詢可能要等網路或讀音檔，一律放到別的執行緒。
pub(crate) async fn ext<T: Send + 'static>(app: &Ctx, f: impl FnOnce(&Ext) -> Result<T> + Send + 'static) -> Result<T> {
    let app = app.clone();
    tokio::task::spawn_blocking(move || f(&app.ext)).await.map_err(|e| e.to_string())?
}

async fn ext_view(State(app): State<Ctx>, Seg((kind, id)): Seg<(String, String)>, Query(q): Args) -> Reply {
    let n = || number(&id);
    found(match kind.as_str() {
        "album" => { let n = n()?; ext(&app, move |x| x.album_view(n)).await }
        "person" => { let n = n()?; ext(&app, move |x| x.person_again(n, q.get("asked").map(String::as_str))).await }
        "lyrics" => { let n = n()?; ext(&app, move |x| x.lyrics_view(n)).await }
        "work" => {
            let me = app.clone();
            let all = app.query(move |db| me.works(db)).await.map_err(internal)?;
            ext(&app, move |x| x.work_among(&id, &all)).await
        }
        "crew" => ext(&app, move |x| x.crew_view(&id)).await,
        "song" => { let n = n()?; ext(&app, move |x| x.song_view(n)).await }
        _ => return Err(not_found()),
    }.map_err(internal)?)
}

async fn ext_options(State(app): State<Ctx>, Seg((kind, id)): Seg<(String, String)>, Query(q): Args) -> Reply {
    let kind = crate::ext::pickable(&kind).ok_or_else(not_found)?;
    let text: String = q.get("q").map(|s| s.chars().take(200).collect()).unwrap_or_default();
    ok(ext(&app, move |x| x.options(kind, &id, &text)).await.map_err(|e| error(StatusCode::BAD_GATEWAY, e))?)
}

async fn rematch(app: &Ctx) -> std::result::Result<(), Response> {
    let me = app.clone();
    tokio::task::spawn_blocking(move || me.rematch()).await.map_err(|e| internal(e.to_string()))
}

async fn ext_pick(State(app): State<Ctx>, Seg((kind, id)): Seg<(String, String)>, body: Bytes) -> Reply {
    let b: Value = serde_json::from_slice(&body).map_err(bad)?;
    // 一首歌可以屬於好幾部，一次拿掉或放回一部
    if let Some(work) = b["work"].as_str().filter(|_| kind == "song").map(str::to_string) {
        let (id, on) = (number(&id)?, b["on"] == true);
        ext(&app, move |x| x.set_song(id, &work, on)).await.map_err(bad)?;
        rematch(&app).await?;
        return ok(json!({"ok": true}));
    }
    let to = b["ref"].as_str().ok_or_else(|| bad("ref"))?.to_string();
    ext(&app, move |x| x.pick(&kind, &id, &to)).await.map_err(bad)?;
    ok(json!({"ok": true}))
}

async fn lyrics_shift(State(app): State<Ctx>, Seg(id): Seg<String>, body: Bytes) -> Reply {
    let b: Value = serde_json::from_slice(&body).map_err(bad)?;
    let (n, to) = (number(&id)?, b["to"].as_f64().ok_or_else(|| bad("to"))?);
    ext(&app, move |x| x.set_shift(n, to)).await.map_err(bad)?;
    ok(json!({"ok": true}))
}

async fn ext_status(State(app): State<Ctx>) -> Reply {
    ok(ext(&app, |x| x.status()).await.map_err(internal)?)
}

async fn ext_switch(State(app): State<Ctx>, body: Bytes) -> Reply {
    let b: Value = serde_json::from_slice(&body).map_err(bad)?;
    if let Some(on) = b["bangumi"].as_bool() {
        ext(&app, move |x| x.set_bangumi(on)).await.map_err(internal)?;
        rematch(&app).await?;
        if !on {
            // 它的封面沒有了，播放列與別的畫面也要重讀
            app.changed(false);
            app.broadcast(&json!({"type": "library"}));
        }
        return ok(json!({"ok": true}));
    }
    if let Some(on) = b["credits"].as_bool() {
        ext(&app, move |x| x.set_credits(on)).await.map_err(internal)?;
        return ok(json!({"ok": true}));
    }
    match b["cast"].as_str() {
        Some("get") => return ok(json!({"ok": app.ext.get_cast()})),
        Some("stop") => {
            app.ext.offline.halt();
            return ok(json!({"ok": true}));
        }
        Some("clear") => {
            ext(&app, |x| x.offline.clear()).await.map_err(internal)?;
            rematch(&app).await?;
            return ok(json!({"ok": true}));
        }
        Some(_) => return Err(bad("cast")),
        None => {}
    }
    let on = b["on"].as_bool().ok_or_else(|| bad("on"))?;
    ext(&app, move |x| x.set_on(on)).await.map_err(internal)?;
    ok(json!({"ok": true}))
}

async fn ext_sources(State(app): State<Ctx>, Query(q): Args) -> Reply {
    let (limit, offset) = page(&q)?;
    ok(ext(&app, move |x| x.sources(limit, offset)).await.map_err(internal)?)
}

/// 視窗要打開的外部網頁：只允許資料來源與授權條款的網域。
pub fn may_open(url: &str) -> bool {
    is_source_page(url)
}

// ---- 設定與掃描 ----

async fn settings(State(app): State<Ctx>) -> Reply {
    let mut s = app.query(|db| {
        Ok(lib::rows(db, &format!("SELECT (SELECT COUNT(*) FROM tracks) tracks,(SELECT COUNT(*) FROM albums a WHERE a.n>0 AND NOT {}) albums,
            (SELECT COUNT(*) FROM people WHERE n>0) people", lib::INSIDE), vec![])?.remove(0))
    }).await.map_err(internal)?;
    let folders = app.folders().map_err(internal)?;
    s["folders"] = json!(folders);
    (s["each"], s["fixed"]) = (json!(app.each.load(Ordering::SeqCst)), json!(lock(&app.outputs).get(&app.player.home()).fixed));
    s["devices"] = app.player.devices().await.unwrap_or_else(|_| json!([]));
    if let (Value::Object(s), Value::Object(p)) = (&mut s, app.player.settings()) {
        s.extend(p);
        s.insert("device".into(), json!(app.player.device()));
    }
    ok(s)
}

async fn set_folders(State(app): State<Ctx>, body: Bytes) -> Reply {
    let b: Value = serde_json::from_slice(&body).map_err(bad)?;
    let none = json!([]);
    let mut want: Vec<String> = Vec::new();
    let (known, away) = (app.folders().map_err(internal)?, app.away());
    let list: Vec<String> = b.get("folders").unwrap_or(&none).as_array().ok_or_else(|| bad("folders"))?.iter()
        .map(|p| p.as_str().map(str::to_string).ok_or_else(|| bad("folders"))).collect::<std::result::Result<_, _>>()?;
    for p in list.iter().cloned() {
        // 原本就有的不必再看，斷線的網路資料夾問一次可能要等很久
        let p = if known.contains(&p) { p } else {
            let near: Vec<String> = want.iter().chain(known.iter().filter(|k| list.contains(k))).filter(|k| !away.contains(&lib::normpath(k))).cloned().collect();
            tokio::task::spawn_blocking(move || folder(&p, &near)).await.map_err(|e| internal(e.to_string()))?.map_err(|e| error(StatusCode::BAD_REQUEST, e))?
        };
        if !want.contains(&p) {
            want.push(p);
        }
    }
    if app.scanning.load(Ordering::SeqCst) {
        return Err(error(StatusCode::CONFLICT, "掃描進行中，完成後再改"));
    }
    app.db.write(move |db| lib::kv_set(db, "folders", &json!(want))).await.map_err(internal)?;
    app.run_scan(false);
    ok(json!({"ok": true}))
}

/// 新加的資料夾：整理寫法，確認打得開，也不是 `near` 裡某一個的另一種寫法。
fn folder(p: &str, near: &[String]) -> Result<String> {
    let p = crate::share::typed(p)?;
    let d = Path::new(&p);
    if !d.is_absolute() {
        return Err(format!("找不到資料夾：{p}"));
    }
    std::fs::read_dir(d).map_err(|e| crate::trouble::folder(d, &e))?;
    let p = lib::spelled(&p);
    match crate::share::twin(&p, near) {
        Some(k) if !near.contains(&p) => Err(format!("和已經加入的資料夾是同一個地方：{k}")),
        _ => Ok(p),
    }
}

async fn start_scan(State(app): State<Ctx>, body: Bytes) -> Reply {
    let b: Value = serde_json::from_slice(&body).map_err(bad)?;
    if b["remove"] == true && app.scanning.load(Ordering::SeqCst) {
        return Err(error(StatusCode::CONFLICT, "掃描進行中，完成後再試"));
    }
    app.run_scan(b["remove"] == true);
    ok(json!({"ok": true}))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn a_burst_of_queries_waits_in_line() {
        let Some(mpv) = crate::player::find_mpv() else {
            assert!(std::env::var_os("RONDO_REQUIRE").is_none(), "找不到 mpv");
            return;
        };
        let tmp = tempfile::tempdir().unwrap();
        let app = App::start(Config { data: tmp.path().into(), mpv, null_audio: true, idle_exit: None, web: Arc::new(crate::ext::net::Nowhere), remote_port: 0 }, 0).await.unwrap();
        let (now, top) = (Arc::new(AtomicUsize::new(0)), Arc::new(AtomicUsize::new(0)));
        let all: Vec<_> = (0..60).map(|_| {
            let (app, now, top) = (app.clone(), now.clone(), top.clone());
            tokio::spawn(async move {
                app.query(move |_| {
                    top.fetch_max(now.fetch_add(1, Ordering::SeqCst) + 1, Ordering::SeqCst);
                    std::thread::sleep(Duration::from_millis(20));
                    now.fetch_sub(1, Ordering::SeqCst);
                    Ok(())
                }).await
            })
        }).collect();
        for t in all {
            t.await.unwrap().unwrap();
        }
        app.player.stop().await;
        let top = top.load(Ordering::SeqCst);
        assert!((2..=crate::db::IDLE).contains(&top), "同時 {top} 個");
    }
}
