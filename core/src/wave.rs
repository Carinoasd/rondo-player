//! 進度條的波形：每首歌固定 800 格，一格一個位元組，是那一段的響度。
//!
//! 解碼用 `loudness.rs` 的，音量平衡量過的順便留下，不解碼第二次；沒有的在這裡補：正在播的先，再來是接下來的，
//! 最後趁沒有人用的時候慢慢算整個音樂庫。結果放在 `waves.db`，隨時可以重算：不備份、不匯出，壞了或刪掉就重來。
use crate::db::lock;
use crate::library::{self as lib, Result};
use crate::loudness::{outline, Loudness, Pace, Stop, SAME};
use crate::server::{self as srv, Ctx, Reply};
use crate::{cue, tags};
use axum::extract::{Path as Seg, State};
use base64::{engine::general_purpose::STANDARD, Engine};
use rusqlite::{params, Connection, ErrorCode, OptionalExtension};
use serde_json::json;
use sha2::{Digest, Sha256};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, Weak};
use std::time::{Duration, Instant};

/// 一首歌幾格。播放列最寬大約畫四百根，留一倍給高解析度的大螢幕。
pub const CELLS: usize = 800;

// ---------- 形狀 ----------

/// 解碼時邊聽邊記的能量。不必先知道多長：記滿了就兩格併成一格。
pub(crate) struct Shape {
    cells: Vec<f64>,
    /// 一格有多少取樣
    step: usize,
    at: usize,
    sum: f64,
}

impl Default for Shape {
    fn default() -> Self {
        Self { cells: Vec::with_capacity(Self::MOST), step: 1, at: 0, sum: 0.0 }
    }
}

impl Shape {
    const MOST: usize = CELLS * 20;

    pub(crate) fn add(&mut self, energy: f64) {
        self.sum += energy;
        self.at += 1;
        if self.at == self.step {
            self.cells.push(std::mem::take(&mut self.sum));
            self.at = 0;
            if self.cells.len() == Self::MOST {
                self.cells = self.cells.as_chunks().0.iter().map(|[a, b]| a + b).collect();
                self.step *= 2;
            }
        }
    }

    /// 每一格的高度，0 到 255；最大聲的那一格是 255。
    pub(crate) fn bars(mut self) -> Vec<u8> {
        let total = self.cells.len() as f64 + self.at as f64 / self.step as f64;
        self.cells.push(self.sum);
        let wide = total / CELLS as f64;
        // 從頭累加，兩端切在格子中間也算得準
        let mut sums = vec![0.0];
        sums.extend(self.cells.iter().scan(0.0, |s, c| { *s += c; Some(*s) }));
        let part = self.at as f64 / self.step as f64;
        let upto = |x: f64| {
            let i = (x as usize).min(self.cells.len() - 1);
            let long = if i + 1 == self.cells.len() { part } else { 1.0 };
            sums[i] + self.cells[i] * if long > 0.0 { ((x - i as f64) / long).clamp(0.0, 1.0) } else { 0.0 }
        };
        let loud: Vec<f64> = (0..CELLS).map(|i| (upto((i + 1) as f64 * wide) - upto(i as f64 * wide)).max(0.0).sqrt()).collect();
        let top = loud.iter().fold(0f64, |a, b| a.max(*b));
        // 平均不到 -100 dB 就是無聲，不把雜訊放大成滿格
        if total <= 0.0 || top * top / (wide * self.step as f64) < 1e-10 {
            return vec![0; CELLS];
        }
        let low = base(&loud) / top;
        loud.iter().map(|x| (((x / top - low) / (1.0 - low)).clamp(0.0, 1.0) * 255.0).round() as u8).collect()
    }
}

/// 從哪裡開始畫。母帶壓得很大聲的歌，最小聲的地方也有七成，照實畫會像一塊磚：
/// 比較安靜的那一成有多高，就從它的一半開始。強弱分明的歌那裡本來就低，幾乎不變。
fn base(loud: &[f64]) -> f64 {
    let mut all = loud.to_vec();
    all.sort_by(f64::total_cmp);
    all[CELLS / 10] / 2.0
}

// ---------- 存放 ----------

/// 算法改了就加一，舊的全部重算。
const RULES: i64 = 1;
/// 解不開的檔案隔這麼久再試一次。
const RETRY: f64 = 7.0 * 86400.0;
/// 不見的檔案（多半是磁碟沒接）先留這麼久。
const KEEP: f64 = 30.0 * 86400.0;

/// 音樂庫裡的一個檔案，大小與修改時間沒變就是同一個。
#[derive(Clone, Debug)]
pub(crate) struct File {
    pub(crate) path: String,
    pub(crate) mtime: f64,
    pub(crate) size: i64,
}

fn file(r: &rusqlite::Row) -> rusqlite::Result<File> {
    Ok(File { path: r.get(0)?, mtime: r.get(1)?, size: r.get(2)? })
}

/// 路徑換成編號，五萬首省下十幾 MB。
fn key(path: &str) -> i64 {
    i64::from_le_bytes(*Sha256::digest(path).first_chunk().expect("32 個位元組"))
}

struct Store {
    path: PathBuf,
    db: Mutex<Option<Connection>>,
    told: AtomicBool,
}

impl Store {
    fn connect(&self) -> rusqlite::Result<Connection> {
        let db = Connection::open(&self.path)?;
        db.busy_timeout(Duration::from_secs(10))?;
        // 一頁放得下十九首；頁面太小會浪費兩成
        db.execute_batch("PRAGMA page_size=16384")?;
        db.query_row("PRAGMA journal_mode=WAL", [], |_| Ok(()))?;
        db.execute_batch("PRAGMA synchronous=NORMAL")?;
        if db.query_row("PRAGMA user_version", [], |r| r.get::<_, i64>(0))? != RULES {
            db.execute_batch(&format!("DROP TABLE IF EXISTS wave; PRAGMA user_version={RULES}"))?;
        }
        // `data` 是空的表示解不開
        db.execute_batch("CREATE TABLE IF NOT EXISTS wave(id INTEGER PRIMARY KEY, mtime REAL, size INT, at REAL, data BLOB);
            CREATE INDEX IF NOT EXISTS wave_same ON wave(size,mtime);")?;
        Ok(db)
    }

    /// 用到才打開，不拖慢啟動。檔案壞掉就刪掉重來；其他的錯記下來，當作沒有波形。
    fn with<T>(&self, f: impl Fn(&mut Connection) -> rusqlite::Result<T>) -> Option<T> {
        let mut kept = lock(&self.db);
        for again in [false, true] {
            let r = match kept.as_mut() {
                Some(db) => f(db),
                None => self.connect().and_then(|db| f(kept.insert(db))),
            };
            let e = match r {
                Ok(v) => return Some(v),
                Err(e) => e,
            };
            let bad = matches!(e.sqlite_error_code(), Some(ErrorCode::DatabaseCorrupt | ErrorCode::NotADatabase)) || e.to_string().contains("no such");
            if bad && !again {
                *kept = None;
                for end in ["", "-wal", "-shm"] {
                    let _ = std::fs::remove_file(format!("{}{end}", self.path.display()));
                }
                continue;
            }
            if !self.told.swap(true, Ordering::SeqCst) {
                crate::log(&format!("波形的檔案無法使用：{e}"));
            }
            break;
        }
        None
    }

    /// 有對得上的結果就回傳；空的表示解不開。
    fn get(&self, f: &File) -> Option<Vec<u8>> {
        self.with(|db| {
            db.prepare_cached("SELECT data FROM wave WHERE id=? AND size=? AND abs(mtime-?)<1e-5 AND (length(data)>0 OR at>?)")?
                .query_row(params![key(&f.path), f.size, f.mtime, lib::now() - RETRY], |r| r.get(0)).optional()
        })?
    }

    fn put(&self, f: &File, data: &[u8]) -> bool {
        self.with(|db| db.prepare_cached("INSERT OR REPLACE INTO wave(id,mtime,size,at,data) VALUES(?,?,?,?,?)")?.execute(params![key(&f.path), f.mtime, f.size, lib::now(), data])).is_some()
    }

    /// 清掉已經不在音樂庫的。`files` 是現在的檔案，`away` 是最近不見的；換了位置的檔案，大小與時間只對得上一個時跟著走。
    fn sweep(&self, files: &[File], away: &HashSet<i64>) {
        let same = |size: i64, mtime: f64| (size, (mtime * 1000.0).round() as i64);
        self.with(|db| {
            let here: HashMap<i64, &File> = files.iter().map(|f| (key(&f.path), f)).collect();
            let all: Vec<(i64, f64, i64)> = db.prepare("SELECT id,mtime,size FROM wave")?.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?.collect::<rusqlite::Result<_>>()?;
            let have: HashSet<i64> = all.iter().map(|x| x.0).collect();
            let lost: Vec<_> = all.into_iter().filter(|x| !here.contains_key(&x.0) && !away.contains(&x.0)).collect();
            if lost.is_empty() {
                return Ok(());
            }
            let mut new: HashMap<_, Vec<i64>> = HashMap::new();
            here.iter().filter(|(id, _)| !have.contains(id)).for_each(|(id, f)| new.entry(same(f.size, f.mtime)).or_default().push(*id));
            let mut old: HashMap<_, usize> = HashMap::new();
            lost.iter().for_each(|x| *old.entry(same(x.2, x.1)).or_default() += 1);
            let tx = db.transaction()?;
            for (id, mtime, size) in lost {
                let k = same(size, mtime);
                match new.get(&k).map(Vec::as_slice) {
                    Some([to]) if old[&k] == 1 => tx.prepare_cached("UPDATE wave SET id=? WHERE id=?")?.execute([*to, id])?,
                    _ => tx.prepare_cached("DELETE FROM wave WHERE id=?")?.execute([id])?,
                };
            }
            tx.commit()
        });
    }
}

// ---------- 補上還沒有的 ----------

/// 波形的檔案，以及畫面正在等的歌。
pub struct Waves {
    store: Store,
    /// 新的在後面
    asked: Mutex<Vec<(i64, File)>>,
    stale: AtomicBool,
}

/// 同時等的最多幾首：電腦與幾支手機各播各的。快速連按換歌時，前面的不必算完。
const WAITING: usize = 4;

/// 為了哪一種歌而算。
#[derive(Clone, Copy, PartialEq)]
enum For {
    Now,
    Soon,
    Rest,
}

/// 整個音樂庫走到哪裡。
#[derive(Default)]
struct Tour {
    after: String,
    /// 這一輪有還不能算的：檔案不在，或等音量平衡先量
    left: bool,
    done: bool,
    /// 最早什麼時候接著算
    free: Option<Instant>,
}

impl Waves {
    pub(crate) fn new(library: &Path) -> Self {
        Self { store: Store { path: library.with_file_name("waves.db"), db: Mutex::default(), told: AtomicBool::new(false) }, asked: Mutex::default(), stale: AtomicBool::new(true) }
    }

    pub(crate) fn rescanned(&self) {
        self.stale.store(true, Ordering::SeqCst);
    }

    /// 正在等的歌裡最新的一首。
    fn first(&self) -> Option<File> {
        lock(&self.asked).last().map(|x| x.1.clone())
    }

    /// 不必再等這首，回傳它的曲目編號。
    fn answered(&self, path: &str) -> Vec<i64> {
        let mut asked = lock(&self.asked);
        let ids = asked.iter().filter(|x| x.1.path == path).map(|x| x.0).collect();
        asked.retain(|x| x.1.path != path);
        ids
    }
}

/// 問一首歌的波形得到的。
#[derive(Clone, Debug, PartialEq)]
pub enum Got {
    /// 空的是解不開
    Ready(Vec<u8>),
    Wait,
    Unknown,
}

impl Loudness {
    /// `hurry`：還沒有的話馬上去算，好了會通知。
    pub fn wave(&self, id: i64, hurry: bool) -> Result<Got> {
        let f = self.db.read(|db| db.prepare_cached("SELECT f.path,f.mtime,f.size FROM tracks t JOIN files f ON f.path=t.path WHERE t.id=?").and_then(|mut q| q.query_row([id], file).optional()).map_err(|e| e.to_string()))?;
        let Some(f) = f else { return Ok(Got::Unknown) };
        if let Some(b) = self.waves.store.get(&f) {
            return Ok(Got::Ready(b));
        }
        if hurry {
            {
                let mut asked = lock(&self.waves.asked);
                asked.retain(|x| x.0 != id);
                asked.push((id, f.clone()));
                let over = asked.len().saturating_sub(WAITING);
                asked.drain(..over);
            }
            // 剛好在這中間算好的話，不會再通知
            if let Some(b) = self.waves.store.get(&f) {
                self.waves.answered(&f.path);
                return Ok(Got::Ready(b));
            }
            self.nudge();
        }
        Ok(Got::Wait)
    }

    /// 存下一首的波形，通知等著的畫面。
    pub(crate) fn waved(&self, f: &File, bars: &[u8]) -> bool {
        let ok = self.waves.store.put(f, bars);
        for id in self.waves.answered(&f.path) {
            if let Some(desk) = self.desk.get().filter(|_| ok && !bars.is_empty()) {
                desk.waved(id);
            }
        }
        ok
    }

    /// 接下來要播、還沒有波形的。音量平衡等一下就會量的留給它。
    fn next_up(&self, ids: &[i64], skip: &HashSet<String>) -> Result<Option<File>> {
        let sql = format!("SELECT f.path,f.mtime,f.size,a.path IS NOT NULL FROM tracks t JOIN files f ON f.path=t.path LEFT JOIN au_loud a ON {SAME} WHERE t.id=?");
        let list: Vec<(File, bool)> = self.db.read(|db| {
            let mut q = db.prepare_cached(&sql).map_err(|e| e.to_string())?;
            ids.iter().filter_map(|id| q.query_row([id], |r| Ok((file(r)?, r.get(3)?))).optional().map_err(|e| e.to_string()).transpose()).collect()
        })?;
        Ok(list.into_iter().filter(|(f, known)| (*known || !self.wanted()) && !skip.contains(&f.path)).map(|x| x.0).find(|f| self.waves.store.get(f).is_none()))
    }

    /// 音樂庫裡還沒有波形的下一首，依路徑順序走。
    fn next_left(&self, t: &mut Tour) -> Result<Option<File>> {
        let sql = format!("SELECT f.path,f.mtime,f.size,a.path IS NOT NULL FROM files f LEFT JOIN au_loud a ON {SAME} WHERE f.path>? ORDER BY f.path LIMIT 200");
        while !self.quit.load(Ordering::SeqCst) {
            let list: Vec<(File, bool)> = self.db.read(|db| db.prepare_cached(&sql).and_then(|mut q| q.query_map([&t.after], |r| Ok((file(r)?, r.get(3)?)))?.collect()).map_err(|e| e.to_string()))?;
            if list.is_empty() {
                (t.done, t.after) = (true, String::new());
                return Ok(None);
            }
            for (f, known) in list {
                t.after.clone_from(&f.path);
                if self.waves.store.get(&f).is_some() {
                    continue;
                }
                if same(&f) && (known || !self.wanted()) {
                    return Ok(Some(f));
                }
                t.left = true;
            }
        }
        Ok(None)
    }

    fn sweep(&self) -> Result<()> {
        let (files, away) = self.db.read(|db| {
            let run = || -> rusqlite::Result<(Vec<File>, HashSet<i64>)> {
                Ok((db.prepare("SELECT path,mtime,size FROM files")?.query_map([], file)?.collect::<rusqlite::Result<_>>()?,
                    db.prepare("SELECT path FROM lb_gone WHERE at>?")?.query_map([lib::now() - KEEP], |r| Ok(key(&r.get::<_, String>(0)?)))?.collect::<rusqlite::Result<_>>()?))
            };
            run().map_err(|e| e.to_string())
        })?;
        // 一首都沒有的多半是還沒掃描，不急著清
        if !files.is_empty() {
            self.waves.store.sweep(&files, &away);
        }
        Ok(())
    }
}

/// 檔案還是掃描時的那一個嗎。
pub(crate) fn same(f: &File) -> bool {
    // 整軌裡的一首，大小欄不是檔案大小
    std::fs::metadata(cue::real(&f.path)).is_ok_and(|m| (m.len() as i64 == f.size || cue::is_part(&f.path)) && (lib::mtime(&m) - f.mtime).abs() < 1e-5)
}

/// 整個音樂庫每算完一首，休息這首花的時間的幾倍。
const REST: u32 = 2;

pub(crate) fn work(me: &Weak<Loudness>) {
    let Ok(rt) = tokio::runtime::Builder::new_current_thread().enable_all().build() else { return };
    let (mut tour, mut skip, mut last) = (Tour::default(), HashSet::new(), 0);
    // 解碼的程式開不起來，或結果存不進去時，過一陣子再試
    let mut broken = Instant::now();
    loop {
        let Some(me) = me.upgrade() else { return };
        if me.quit.load(Ordering::SeqCst) {
            return;
        }
        let Some(desk) = me.desk.get() else { return };
        let seen = me.calls.load(Ordering::SeqCst);
        if seen != last {
            last = seen;
            skip.clear();
        }
        let found = pick(&me, desk.as_ref(), &mut tour, &skip, broken);
        let (f, why) = match found {
            Ok(Ok(x)) => x,
            Ok(Err(wait)) => {
                me.rest(seen, wait);
                continue;
            }
            Err(e) => {
                crate::log(&format!("波形：{e}"));
                me.rest(seen, Duration::from_secs(60));
                continue;
            }
        };
        let began = Instant::now();
        let cut = me.db.read(|db| cue::of(db, &f.path));
        let cut = match cut {
            Ok(c) if same(&f) && (c.is_some() || !cue::is_part(&f.path)) => c,
            // 檔案不在，或音樂庫正在更新
            _ => {
                me.waves.answered(&f.path);
                tour.left |= why == For::Rest;
                skip.insert(f.path);
                continue;
            }
        };
        let real = Path::new(cue::real(&f.path));
        let pace = || {
            if me.quit.load(Ordering::SeqCst) || me.waves.first().is_some_and(|x| x.path != f.path) || why != For::Now && me.paused() {
                return Pace::Quit;
            }
            match why {
                For::Now => desk.now(),
                _ if me.busy.load(Ordering::SeqCst) => Pace::Stop,
                For::Soon => desk.pace(true),
                For::Rest => desk.spare(),
            }
        };
        // 正在播的這首很快就好，音量平衡先等一下，不搶硬碟
        me.rush.store(why == For::Now, Ordering::SeqCst);
        let got = rt.block_on(outline(&me.mpv, real, tags::gains(real).seconds, cut, &pace, if why == For::Now { 0.0 } else { 2.0 }));
        me.rush.store(false, Ordering::SeqCst);
        let bars = match got {
            Ok(b) => b,
            Err(Stop::Bad(_)) => Vec::new(),
            Err(Stop::Yield) => {
                // 還沒算完的，下次從同一首開始
                if why == For::Rest {
                    tour.after = f.path;
                    tour.after.pop();
                }
                continue;
            }
            Err(Stop::Tool(e)) => {
                crate::log(&format!("波形無法啟動 mpv：{e}"));
                broken = Instant::now() + Duration::from_secs(600);
                continue;
            }
        };
        // 算到一半檔案被換掉的不算；存不進去就隔久一點，不要一直重算同一首
        if same(&f) && !me.waved(&f, &bars) {
            broken = Instant::now() + Duration::from_secs(600);
        }
        if why == For::Rest {
            tour.free = Some(Instant::now() + (began.elapsed() * REST).max(Duration::from_secs(1)));
        }
    }
}

/// 現在該算哪一首；沒有的話，過多久再看。
#[allow(clippy::type_complexity)]
fn pick(me: &Loudness, desk: &dyn crate::loudness::Desk, tour: &mut Tour, skip: &HashSet<String>, broken: Instant) -> Result<std::result::Result<(File, For), Duration>> {
    let secs = Duration::from_secs;
    let now = Instant::now();
    if now < broken {
        return Ok(Err(broken - now));
    }
    if let Some(f) = me.waves.first() {
        return Ok(if desk.now() == Pace::Stop { Err(Duration::from_millis(200)) } else { Ok((f, For::Now)) });
    }
    if me.waves.stale.load(Ordering::SeqCst) {
        tour.done = false;
    }
    if me.paused() {
        return Ok(Err(secs(3600)));
    }
    if me.busy.load(Ordering::SeqCst) {
        return Ok(Err(secs(2)));
    }
    if let Some(f) = me.next_up(&desk.upcoming(), skip)? {
        return Ok(if desk.pace(true) == Pace::Stop { Err(secs(2)) } else { Ok((f, For::Soon)) });
    }
    if tour.done {
        return Ok(Err(secs(3600)));
    }
    if desk.spare() == Pace::Stop {
        return Ok(Err(secs(10)));
    }
    if me.waves.stale.swap(false, Ordering::SeqCst) {
        me.sweep()?;
        *tour = Tour::default();
    }
    if let Some(t) = tour.free.filter(|t| now < *t) {
        return Ok(Err(t - now));
    }
    if let Some(f) = me.next_left(tour)? {
        return Ok(Ok((f, For::Rest)));
    }
    // 有跳過的（磁碟拔掉了，或音量平衡還沒量到），隔十分鐘再走一輪
    (tour.done, tour.free) = (!std::mem::take(&mut tour.left), Some(now + secs(600)));
    Ok(Err(secs(600)))
}

/// 一首歌的波形；`wait` 是還沒好，好了會從即時連線通知。都沒有就是算不出來。
pub(crate) async fn view(State(app): State<Ctx>, Seg(id): Seg<String>) -> Reply {
    let id = srv::number(&id)?;
    let me = app.clone();
    match tokio::task::spawn_blocking(move || me.loudness.wave(id, true)).await.map_err(|e| srv::internal(e.to_string()))?.map_err(srv::internal)? {
        Got::Ready(b) if b.is_empty() => srv::ok(json!({})),
        Got::Ready(b) => srv::ok(json!({"wave": STANDARD.encode(b)})),
        Got::Wait => srv::ok(json!({"wait": true})),
        Got::Unknown => Err(srv::not_found()),
    }
}
