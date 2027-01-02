//! 讓音樂庫自己跟上硬碟，以及更正、專輯版本、備份的 API。
//!
//! 會改索引的工作（掃描、監看到的變動、更正後的重建、每日備份）全部排在同一個執行緒依序做，
//! 不會互相蓋掉，掃描途中來的變動也不會遺失。沒有事做時這個執行緒完全不醒。
use crate::steady::{attempt, stopped, Pace, BROKE};
use crate::backup;
use crate::db::lock;
use crate::library::{self as lib, Result, Summary};
use crate::server::{bad, error, found, internal, number, ok, page, App, Args, Ctx, Reply};
use crate::sync::{self, Options};
use crate::watch::{look, Look, Pending, Signal, Watcher};
use crate::share::Line;
use crate::{discs, edit, editions, folders, tidy, undo};
use axum::body::Bytes;
use axum::extract::{DefaultBodyLimit, Path as Seg, Query, State};
use axum::http::StatusCode;
use axum::routing::{get, post};
use axum::Router;
use rusqlite::Connection;
use serde_json::{json, Value};
use std::collections::{BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::{channel, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex, Weak};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};
use tokio::runtime::Handle;
use tokio::sync::oneshot;

pub(crate) enum Msg {
    Seen(Signal),
    Scan(bool),
    Redo(HashSet<i64>, oneshot::Sender<Result<()>>),
    /// 音樂資料夾換了位置：原本的、新的
    Move(String, String, oneshot::Sender<Result<()>>),
    /// 第二個備份位置改了
    Copy,
    Stop,
}

pub(crate) struct Upkeep {
    tx: Sender<Msg>,
    /// 停下手上的工作：要結束了，或使用者要重新掃描
    cancel: AtomicBool,
    /// 一次少太多而先留著的檔案數
    held: AtomicUsize,
    /// 現在讀不到的音樂資料夾
    away: Mutex<BTreeSet<String>>,
    /// 自動備份、第二個位置上次為什麼沒成功
    trouble: Mutex<[Option<String>; 2]>,
    /// 最近幾次改版本或多片，用來復原
    back: Mutex<Vec<(i64, editions::Back)>>,
    /// 結束後要不要重新啟動（還原備份）
    again: AtomicBool,
    thread: Mutex<Option<JoinHandle<()>>>,
}

impl Upkeep {
    pub fn new() -> (Self, Receiver<Msg>) {
        let (tx, rx) = channel();
        (Self { tx, cancel: AtomicBool::new(false), held: AtomicUsize::new(0), away: Mutex::default(), trouble: Mutex::default(), back: Mutex::default(), again: AtomicBool::new(false), thread: Mutex::default() }, rx)
    }

    pub fn scan(&self, confirm: bool) {
        self.cancel.store(true, Ordering::SeqCst);
        let _ = self.tx.send(Msg::Scan(confirm));
    }

    /// 結束後要不要重新啟動。
    pub fn stay(&self, on: bool) {
        self.again.store(on, Ordering::SeqCst);
    }

    /// 停下來並等它做完手上的事。
    pub fn stop(&self) {
        self.cancel.store(true, Ordering::SeqCst);
        let _ = self.tx.send(Msg::Stop);
        if let Some(t) = lock(&self.thread).take() {
            // 磁碟沒有回應時，檔案系統的呼叫停不下來；不為了它一直關不掉。資料庫每一步都是完整的交易，下次接著做
            let end = Instant::now() + Duration::from_secs(15);
            while !t.is_finished() && Instant::now() < end {
                std::thread::sleep(Duration::from_millis(20));
            }
            if t.is_finished() {
                let _ = t.join();
            } else {
                crate::log("音樂資料夾沒有回應，不等它了");
            }
        }
    }
}

impl Drop for Upkeep {
    fn drop(&mut self) {
        let _ = self.tx.send(Msg::Stop);
    }
}

impl App {
    /// 不等排程，馬上看一次每日備份。
    #[doc(hidden)]
    pub fn recheck_backup(&self) {
        let _ = self.keep.tx.send(Msg::Copy);
    }

    /// 現在離線的音樂資料夾。
    pub fn away(&self) -> Vec<String> {
        lock(&self.keep.away).iter().cloned().collect()
    }

    /// 音樂資料夾換了位置：先備份，再換掉所有的路徑，接著掃描新位置。
    pub(crate) async fn move_folder(self: &Arc<Self>, from: String, to: String) -> std::result::Result<(), axum::response::Response> {
        if self.scanning() {
            return Err(error(StatusCode::CONFLICT, "掃描進行中，完成後再改"));
        }
        let (tx, rx) = oneshot::channel();
        let _ = self.keep.tx.send(Msg::Move(from, to, tx));
        rx.await.map_err(|_| internal("正在結束".into()))?.map_err(|e| error(StatusCode::BAD_REQUEST, e))?;
        self.run_scan(false);
        Ok(())
    }

    /// `run` 結束後要不要用還原的資料重新開始。
    pub fn restarting(&self) -> bool {
        self.keep.again.load(Ordering::SeqCst)
    }

    pub(crate) fn data(&self) -> &Path {
        self.db_path.parent().unwrap_or(Path::new("."))
    }
}

/// 啟動時先讓畫面出來，再檢查程式沒開時的變動。
const FIRST: Duration = Duration::from_secs(5);
/// 監看萬一漏掉，每天補查一次。
const AGAIN: Duration = Duration::from_secs(86400);
/// 多久看一次該不該做每日備份。
const BACKUP: Duration = Duration::from_secs(6 * 3600);
/// 備份沒成功時多久再試。
const RETRY: Duration = Duration::from_secs(3600);
/// 留著等確認的，隔多久看一次回來了沒。
const PEEK: Duration = Duration::from_secs(60);

pub(crate) fn start(app: &Arc<App>, inbox: Receiver<Msg>) {
    let (me, rt) = (Arc::downgrade(app), Handle::current());
    let t = std::thread::spawn(move || {
        // 換編號、更新清單會用到 tokio::spawn；不在執行環境裡會 panic，自動更新就停了
        let here = rt.clone();
        let _in = here.enter();
        Keeper::new(me, rt).run(inbox)
    });
    *lock(&app.keep.thread) = Some(t);
}

struct Keeper {
    app: Weak<App>,
    rt: Handle,
    watcher: Option<(BTreeSet<String>, Watcher)>,
    /// 掛載在音樂資料夾裡的其他磁碟，要另外監看
    mounts: BTreeSet<String>,
    pending: Pending,
    /// 通知有漏，要整個比對一次的根目錄，以及什麼時候做
    whole: BTreeSet<String>,
    whole_at: Instant,
    whole_since: Instant,
    /// 讀不到的路徑：晚點再看，越來越久，最後交給每天的補查
    retry: Vec<(Instant, String)>,
    tries: HashMap<String, u32>,
    check: Instant,
    backup: Instant,
    /// 出錯之後隔多久再自己試
    pace: Pace,
    again: Option<Duration>,
    /// 留著等確認的其中幾首，以及下次看它們回來了沒的時間
    waiting: Vec<String>,
    peek: Instant,
}

impl Keeper {
    fn new(app: Weak<App>, rt: Handle) -> Self {
        let now = Instant::now();
        Self { app, rt, watcher: None, mounts: BTreeSet::new(), pending: Pending::new(), whole: BTreeSet::new(), whole_at: now, whole_since: now, retry: Vec::new(), tries: HashMap::new(), check: now + FIRST, backup: now + Duration::from_secs(30), pace: Pace::default(), again: None, waiting: Vec::new(), peek: now }
    }

    fn run(mut self, inbox: Receiver<Msg>) {
        attempt("更新音樂庫", || if let Some(app) = self.app.upgrade() {
            if let Err(e) = lib::connect(&app.db_path).and_then(|db| { edit::ensure_covers(&db, &app.cache)?; rekey(&db) }) {
                crate::log(&format!("整理音樂庫失敗：{e}"));
            }
            self.renew(&app);
            self.watch(&app);
        });
        loop {
            let now = Instant::now();
            let mut at = self.check.min(self.backup);
            if let Some(t) = self.retry.iter().map(|x| x.0).min() {
                at = at.min(t);
            }
            if !self.waiting.is_empty() {
                at = at.min(self.peek);
            }
            let mut wait = at.saturating_duration_since(now);
            if !self.whole.is_empty() {
                wait = wait.min(self.whole_at.saturating_duration_since(now));
            }
            if let Some(d) = self.pending.next(now) {
                wait = wait.min(d);
            }
            let msg = match inbox.recv_timeout(wait) {
                Ok(m) => Some(m),
                Err(RecvTimeoutError::Timeout) => None,
                Err(RecvTimeoutError::Disconnected) => return,
            };
            let Some(app) = self.app.upgrade().filter(|a| !a.quitting()) else { return };
            if matches!(msg, Some(Msg::Stop)) {
                return;
            }
            if attempt("更新音樂庫", || self.handle(&app, msg)).is_none() {
                self.mend(&app);
            }
        }
    }

    /// 做到一半出錯：畫面不能一直停在「掃描中」，也不能馬上又做同一件。
    fn mend(&mut self, app: &Arc<App>) {
        if app.scanning() {
            app.scan_done(&Err(BROKE.into()));
        }
        let wait = self.wait();
        // 出錯的那一件可能是檔案變動的通知，已經拿不回來了：隔一下整個比對一次
        self.check = Instant::now() + wait;
        self.backup = self.backup.max(Instant::now() + wait.min(RETRY));
    }

    /// 出錯之後隔多久再試；一直出錯就等每天的補查，使用者按的不受影響。
    fn wait(&mut self) -> Duration {
        self.pace.wait().unwrap_or_else(|| {
            stopped("更新音樂庫");
            AGAIN
        })
    }

    fn handle(&mut self, app: &Arc<App>, msg: Option<Msg>) {
        {
            match msg {
                Some(Msg::Stop) => {}
                Some(Msg::Seen(s)) => self.seen(app, s),
                Some(Msg::Scan(confirm)) => self.scan(app, Some(confirm)),
                Some(Msg::Redo(ids, done)) => {
                    let r = self.redo(app, &ids);
                    let _ = done.send(r);
                }
                Some(Msg::Move(from, to, done)) => {
                    let _work = app.work();
                    let r = backup::make(app.data(), &app.data().join("backups"), backup::Kind::Before).map_err(|e| format!("備份失敗，沒有更改：{e}"))
                        .and_then(|_| sync::relocate(&app.db_path, &app.folders()?, &from, &to));
                    let _ = done.send(r);
                }
                Some(Msg::Copy) => self.back_up(app),
                None => self.tick(app),
            }
        }
    }

    /// 拆人名的規則改過：畫面先用原本的索引，重建好再換。
    fn renew(&self, app: &Arc<App>) {
        let r = lib::connect(&app.db_path).and_then(|mut db| {
            if !lib::outdated(&db) {
                return Ok(());
            }
            let _work = app.work();
            let roots = lib::kv_get(&db, "folders").and_then(|v| serde_json::from_value::<Vec<String>>(v).ok()).unwrap_or_default();
            lib::refresh(&mut db, &roots)?;
            rekey(&db)?;
            self.tell(app)
        });
        if let Err(e) = r {
            crate::log(&format!("重建索引失敗，下次再試：{e}"));
        }
    }

    fn tick(&mut self, app: &Arc<App>) {
        let now = Instant::now();
        let (due, later) = std::mem::take(&mut self.retry).into_iter().partition(|x| x.0 <= now);
        self.retry = later;
        let due: Vec<(Instant, String)> = due;
        // 整個音樂資料夾斷過線的，列出來比對就好，不必每首都看
        let roots = if due.is_empty() { Vec::new() } else { tops(app) };
        let (whole, due): (Vec<String>, Vec<String>) = due.into_iter().map(|x| x.1).partition(|p| roots.contains(p));
        if !whole.is_empty() {
            self.whole.extend(whole);
            self.whole_at = now;
        }
        self.pending.note(due, now);
        self.back_yet(app, now);
        if self.check <= now {
            // 沒有設定資料夾時不掃：那代表「全部移除」，只有使用者能決定
            if app.folders().is_ok_and(|f| !f.is_empty()) {
                self.scan(app, None);
            }
            self.check = Instant::now() + self.again.take().unwrap_or(AGAIN);
        }
        if !self.whole.is_empty() && self.whole_at <= now {
            for root in std::mem::take(&mut self.whole) {
                match sync::compare(&app.db_path, &root, &app.keep.cancel) {
                    // 又斷了：監看沒有發現的話，晚點再看
                    Ok((p, _)) if p.is_empty() && !lock(&app.keep.away).contains(&root) && !Path::new(&root).is_dir() => self.later(vec![root]),
                    Ok((p, bad)) => {
                        // 還有看不清楚的（檔案被占用、剛接回來）就晚點再看，次數接著算
                        if !bad.contains(&root) {
                            self.tries.remove(&root);
                        }
                        if p.is_empty() && bad.is_empty() {
                            self.recount(app);
                        }
                        self.later(bad);
                        self.pending.note(p, Instant::now());
                    }
                    Err(e) => crate::log(&format!("比對資料夾失敗：{e}")),
                }
            }
        }
        // 正在結束時不必再看，磁碟慢也不會卡住；斷線的資料夾只確認一次，不一個一個等
        let line = Line::new(&if self.pending.is_empty() { Vec::new() } else { tops(app) }, &[]);
        let paths = self.pending.due(Instant::now(), |p| {
            if app.keep.cancel.load(Ordering::Relaxed) || line.off(p) {
                return Look::Unknown;
            }
            let l = look(p);
            if l == Look::Unknown {
                line.failed(p);
            }
            l
        });
        if !paths.is_empty() {
            self.update(app, paths);
        }
        if self.backup <= now {
            self.back_up(app);
        }
    }

    /// 每日備份，再放一份到第二個位置。那顆硬碟不在時略過，每小時看一次，回來就補上。
    fn back_up(&mut self, app: &Arc<App>) {
        let _work = app.work();
        let first = attempt("備份", || backup::daily(app.data())).unwrap_or_else(|| Err(BROKE.into())).map(|p| if let Some(p) = p { crate::log(&format!("已備份：{}", p.display())) });
        if first.is_err() && backup::mend::look(app.data()) {
            crate::log("資料庫已損壞，下次開啟時會自動修復");
        }
        let second = self.copy(app);
        self.backup = Instant::now() + if first.is_err() || second.is_err() { RETRY } else { BACKUP };
        let new = [first.err(), second.err()];
        let mut old = lock(&app.keep.trouble);
        if *old != new {
            new.iter().flatten().for_each(|e| crate::log(&format!("自動備份沒有完成，稍後再試：{e}")));
            *old = new;
            drop(old);
            app.broadcast(&json!({"type": "library"}));
        }
    }

    fn copy(&self, app: &Arc<App>) -> Result<()> {
        let db = lib::open(&app.db_path)?;
        let Some(dir) = lib::kv_get(&db, SECOND).and_then(|v| Some(PathBuf::from(v.as_str()?))) else { return Ok(()) };
        let mut mine: Vec<String> = lib::kv_get(&db, MINE).and_then(|v| serde_json::from_value(v).ok()).unwrap_or_default();
        if backup::mirror(app.data(), &dir, &mut mine)?.is_some() {
            lib::kv_set(&db, MINE, &json!(mine))?;
        }
        Ok(())
    }

    fn seen(&mut self, app: &Arc<App>, s: Signal) {
        let mut away = lock(&app.keep.away);
        let known = |r: &String| app.folders().is_ok_and(|f| f.iter().any(|x| lib::normpath(x) == *r));
        let changed = match s {
            Signal::Paths(p) => { self.pending.note(p, Instant::now()); false }
            // 大量複製時會連續發生：每次往後延，但至少每半分鐘看一次
            Signal::Rescan(r) => {
                let now = Instant::now();
                if self.whole.is_empty() {
                    self.whole_since = now;
                }
                self.whole_at = (now + Duration::from_secs(2)).min(self.whole_since + Duration::from_secs(30)).max(now);
                self.whole.insert(r);
                false
            }
            Signal::Away(r) => {
                // 底下的都不必再試，回來時會整個檢查
                self.pending.forget(&r);
                self.retry.retain(|x| !lib::within(&x.1, &r));
                self.tries.retain(|p, _| !lib::within(p, &r));
                known(&r) && away.insert(r)
            }
            Signal::Back(r) => away.remove(&r),
        };
        drop(away);
        if changed {
            if let Err(e) = app.unplugged() {
                crate::log(&format!("電台換成放得出來的版本失敗：{e}"));
            }
            app.broadcast(&json!({"type": "library"}));
        }
    }

    /// 監看清單變了才重新開始。
    fn watch(&mut self, app: &Arc<App>) {
        let mut roots: BTreeSet<String> = tops(app).into_iter().collect();
        lock(&app.keep.away).retain(|r| roots.contains(r));
        self.mounts.retain(|m| roots.iter().any(|r| lib::within(m, r)));
        roots.extend(self.mounts.iter().cloned());
        if self.watcher.as_ref().is_some_and(|w| w.0 == roots) {
            return;
        }
        self.watcher = None;
        let tx = app.keep.tx.clone();
        let w = Watcher::start(roots.iter().cloned().collect(), move |s| drop(tx.send(Msg::Seen(s))));
        self.watcher = Some((roots, w));
    }

    /// `loud` 是使用者要求的（值是有沒有確認過刪除），會顯示進度；None 是自己補查。
    fn scan(&mut self, app: &Arc<App>, loud: Option<bool>) {
        let (_work, began) = (app.work(), Instant::now());
        app.keep.cancel.store(false, Ordering::SeqCst);
        // 沒有設定資料夾時，自己不清任何東西；使用者拿掉資料夾會走有聲的那條路
        if app.quitting() || loud.is_none() && app.folders().is_ok_and(|r| r.is_empty()) {
            return;
        }
        // 先監看再掃描，中間的變動才不會漏掉
        self.watch(app);
        let last = Mutex::new((Instant::now(), ""));
        let step = |stage, done, total| {
            let mut last = lock(&last);
            if loud.is_some() && (stage != last.1 || last.0.elapsed() > Duration::from_millis(300) || done == total) {
                *last = (Instant::now(), stage);
                app.scan_step(stage, done, total);
            }
        };
        let r = app.folders().and_then(|roots| {
            // 設定讀不出來和「沒有資料夾」不同，不能因此把整個音樂庫清掉
            let set = |db: &Connection| db.query_row("SELECT EXISTS(SELECT 1 FROM kv WHERE k='folders' AND v<>'[]') OR NOT EXISTS(SELECT 1 FROM kv WHERE k='folders') AND EXISTS(SELECT 1 FROM files)", [], |r| r.get::<_, i64>(0)).map_err(|e| e.to_string());
            if roots.is_empty() && app.db.read(set)? > 0 {
                return Err("音樂資料夾的設定讀不到，這次不掃描；請重新加入資料夾".into());
            }
            attempt("掃描", || sync::scan(&app.db_path, &app.cache, &roots, &Options { progress: &step, confirm: loud == Some(true), rebuild: loud.is_some(), stop: &app.keep.cancel, workers: None, skip: &|p| self.pending.contains(p) })).unwrap_or_else(|| Err(BROKE.into()))
        });
        // 先更新數量再通知畫面，不然畫面重讀時會看到舊的
        let mut told = true;
        if let Ok(s) = &r {
            (self.waiting, self.peek) = (s.waiting.clone(), Instant::now() + PEEK);
            told = app.keep.held.swap(s.held, Ordering::SeqCst) == s.held || loud.is_some() || s.changed();
        }
        let mut r = self.after(app, r, loud.is_some());
        if let Ok(s) = &r {
            self.check = Instant::now() + AGAIN;
            let mounts: BTreeSet<String> = s.mounts.iter().cloned().collect();
            if mounts != self.mounts {
                self.mounts = mounts;
                self.watch(app);
            }
        }
        if !told {
            app.broadcast(&json!({"type": "library"}));
        }
        if app.quitting() {
            r = r.or(Ok(Summary::default()));
        }
        if let Err(e) = &r {
            crate::log(&format!("掃描失敗：{e}"));
            if e == BROKE {
                self.again = Some(self.wait());
            }
        }
        if loud.is_some() {
            app.scan_done(&r);
            app.report.scanned(began.elapsed(), app.scan_state());
        }
    }

    fn update(&mut self, app: &Arc<App>, paths: Vec<String>) {
        let _work = app.work();
        app.keep.cancel.store(false, Ordering::SeqCst);
        if app.quitting() {
            return;
        }
        let r = app.folders().and_then(|roots| {
            attempt("更新音樂庫", || sync::refresh(&app.db_path, &app.cache, &roots, &paths, &Options { stop: &app.keep.cancel, skip: &|p| self.pending.contains(p), ..Default::default() })).unwrap_or_else(|| Err(BROKE.into()))
        });
        for p in &paths {
            if !r.as_ref().is_ok_and(|s| s.unsure.contains(p)) {
                self.tries.remove(p);
            }
        }
        let before = app.keep.held.load(Ordering::SeqCst);
        match self.after(app, r, false) {
            Ok(s) => {
                // 看過了卻都和原本一樣：可能是不見的那些回來了
                if !s.changed() && s.held == 0 && s.unsure.is_empty() {
                    self.recount(app);
                }
                self.mounts.extend(s.mounts);
                self.watch(app);
                if s.held > before {
                    (self.waiting, self.peek) = (s.waiting, Instant::now() + PEEK);
                    app.keep.held.store(s.held, Ordering::SeqCst);
                    app.broadcast(&json!({"type": "library"}));
                }
            }
            // 使用者要重新掃描時會停在一半，接下來的掃描會看到全部
            Err(e) => {
                crate::log(&format!("自動更新失敗：{e}"));
                self.later(paths);
            }
        }
    }

    /// 留著等確認的檔案又看得到了：馬上補查一次，重新算還有幾個不見。
    fn recount(&mut self, app: &App) {
        if app.keep.held.load(Ordering::SeqCst) > 0 {
            self.check = Instant::now();
        }
    }

    /// 東西回來時不一定有通知（網路資料夾、開啟時就是空的），也可能同時有別的變動：偶爾看一下留著的那幾首，有一首在就補查。
    fn back_yet(&mut self, app: &App, now: Instant) {
        if self.waiting.is_empty() || self.peek > now {
            return;
        }
        self.peek = now + PEEK;
        let line = Line::new(&tops(app), &[]);
        // 斷線的只問一次
        if self.waiting.iter().any(|p| !line.off(p) && std::fs::metadata(p).inspect_err(|_| { line.failed(p); }).is_ok()) {
            self.waiting.clear();
            self.recount(app);
        }
    }

    fn after(&mut self, app: &Arc<App>, r: Result<Summary>, always: bool) -> Result<Summary> {
        let s = r?;
        self.later(s.unsure.clone());
        if let Err(e) = lib::connect(&app.db_path).and_then(|db| rekey(&db)) {
            crate::log(&format!("搬移外部資料的配對失敗，下次再試：{e}"));
        }
        if !s.ids.is_empty() {
            app.renumber(s.ids.clone());
        }
        if always || s.changed() {
            self.tell(app)?;
        }
        Ok(s)
    }

    fn tell(&self, app: &Arc<App>) -> Result<()> {
        // 播放清單先跟上，畫面更新時清單已經是新的
        app.relink(&lib::open(&app.db_path)?);
        self.rt.block_on(app.refreshed())
    }

    fn later(&mut self, paths: Vec<String>) {
        for p in paths {
            let n = self.tries.entry(p.clone()).or_default();
            if *n < 6 && !self.retry.iter().any(|x| x.1 == p) {
                self.retry.push((Instant::now() + Duration::from_secs(15 << (2 * *n).min(8)), p));
                *n += 1;
            }
        }
        if self.tries.len() > 10_000 {
            self.tries.clear();
        }
    }

    fn redo(&mut self, app: &Arc<App>, ids: &HashSet<i64>) -> Result<()> {
        let _work = app.work();
        sync::redo(&app.db_path, &app.cache, &app.folders()?, ids, &Options::default())?;
        rekey(&lib::connect(&app.db_path)?)?;
        self.tell(app)
    }
}

/// 音樂資料夾，寫法和資料庫裡的路徑相同。
fn tops(app: &App) -> Vec<String> {
    app.folders().unwrap_or_default().iter().map(|r| lib::normpath(r)).collect()
}

/// 專輯換了鍵（搬家、改名）：外部資料的配對跟著走。新鍵上使用者選過的優先，其次是舊鍵的。
/// 歌、人換了名稱時（見 `sync::renew`），選過的歌詞、調過的時間、人物的配對也一樣；舊鍵可能還有別的歌在用，所以是多抄一份。
#[doc(hidden)]
pub fn rekey(db: &Connection) -> Result<()> {
    let run = || -> rusqlite::Result<()> {
        let list: Vec<(i64, String, String)> = db.prepare("SELECT rowid,old,new FROM lb_rekey ORDER BY rowid")?.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?.collect::<rusqlite::Result<_>>()?;
        for (row, old, new) in list {
            let tx = db.unchecked_transaction()?;
            tx.execute("DELETE FROM x_art WHERE key=?1 AND EXISTS(SELECT 1 FROM x_item WHERE kind='album' AND key=?2 AND by='user') AND NOT EXISTS(SELECT 1 FROM x_item WHERE kind='album' AND key=?1 AND by='user')", [&new, &old])?;
            tx.execute("DELETE FROM x_item WHERE key=?1 AND kind IN ('album','art','bgm:art','credit') AND by IS NOT 'user' AND EXISTS(SELECT 1 FROM x_item o WHERE o.key=?2 AND o.kind=x_item.kind AND (o.by='user' OR o.state='ok'))", [&new, &old])?;
            tx.execute("UPDATE OR IGNORE x_item SET key=?1 WHERE key=?2 AND kind IN ('album','art','bgm:art','credit')", [&new, &old])?;
            tx.execute("DELETE FROM x_item WHERE key=? AND kind IN ('album','art','bgm:art','credit')", [&old])?;
            // 在亂碼的名字上按過「不要配對」，不是說本人已經配好的不要
            tx.execute("DELETE FROM x_item WHERE key=?1 AND kind IN ('lyrics','shift','person') AND by IS NOT 'user' AND EXISTS(SELECT 1 FROM x_item o WHERE o.key=?2 AND o.kind=x_item.kind AND o.by='user' AND NOT (o.kind='person' AND o.state='off' AND x_item.state='ok'))", [&new, &old])?;
            tx.execute("INSERT OR IGNORE INTO x_item(kind,key,state,ref,by,data,options,at,due,tries) SELECT kind,?1,state,ref,by,data,options,at,due,tries FROM x_item WHERE key=?2 AND kind IN ('lyrics','shift','person') AND by='user'", [&new, &old])?;
            tx.execute("UPDATE OR IGNORE x_art SET key=?1 WHERE key=?2", [&new, &old])?;
            tx.execute("DELETE FROM x_art WHERE key=?", [&old])?;
            tx.execute("UPDATE OR IGNORE x_hint SET src=?1 WHERE src=?2", [&new, &old])?;
            tx.execute("DELETE FROM x_hint WHERE src=?", [&old])?;
            tx.execute("DELETE FROM lb_rekey WHERE rowid=?", [row])?;
            tx.commit()?;
        }
        Ok(())
    };
    run().map_err(|e| e.to_string())?;
    crate::ext::local::follow(db)
}

// ---------- API ----------

/// 會改資料庫或讀整個檔案的，放到別的執行緒。
pub(crate) async fn away<T: Send + 'static>(app: &Ctx, f: impl FnOnce(&Arc<App>) -> Result<T> + Send + 'static) -> Result<T> {
    let app = app.clone();
    tokio::task::spawn_blocking(move || f(&app)).await.map_err(|e| e.to_string())?
}

fn parse(body: &Bytes) -> std::result::Result<Value, axum::response::Response> {
    serde_json::from_slice(body).map_err(bad)
}

fn refused(e: impl std::fmt::Display) -> axum::response::Response {
    error(StatusCode::BAD_REQUEST, e)
}

fn ids(b: &Value) -> std::result::Result<Vec<i64>, axum::response::Response> {
    b["ids"].as_array().and_then(|l| l.iter().map(Value::as_i64).collect()).ok_or_else(|| bad("ids"))
}

/// 只有本機介面能用；會改資料的都不給手機。
pub(crate) fn router() -> Router<Ctx> {
    Router::new()
        .route("/api/library", get(status))
        .route("/api/edit", get(edits).post(change))
        .route("/api/edit/undo", get(undoable).post(undo_edit))
        .route("/api/edit/cover", post(cover).layer(DefaultBodyLimit::max(48 << 20)))
        .route("/api/edit/{kind}/{id}", get(edit_view))
        .route("/api/editions", post(regroup))
        .route("/api/editions/{id}", get(editions_of))
        .route("/api/notices", get(notices).post(heard))
        .route("/api/tidy", get(untidy).post(put_right))
        .route("/api/folder", get(folder))
        .route("/api/folder/ids", get(folder_ids))
        .route("/api/backup", get(backups).post(back_up))
        .route("/api/backup/second", post(second))
        .route("/api/export", post(export))
        .route("/api/backup/check", post(check))
        .route("/api/backup/restore", post(restore))
}

async fn status(State(app): State<Ctx>) -> Reply {
    ok(json!({"scanning": app.scanning(), "held": app.keep.held.load(Ordering::SeqCst), "away": app.away(), "trouble": lock(&app.keep.trouble).iter().any(Option::is_some)}))
}

/// 沒有做成、使用者該知道的事。
async fn notices(State(app): State<Ctx>) -> Reply {
    let stopped = crate::steady::halted();
    let mut list = lock(&app.told).clone();
    if !stopped.is_empty() {
        list.push(format!("「{}」一直出錯，已經先停下。重新開啟 Rondo 會再試；還是不行時，請存一份問題報告", stopped.join("」「")));
    }
    let lost = app.query(|db| Ok(backup::missing(db))).await.map_err(internal)?.map(|x| x.0);
    ok(json!({"list": list, "faults": crate::steady::count(), "lost": lost}))
}

async fn heard(State(app): State<Ctx>) -> Reply {
    lock(&app.told).clear();
    app.db.write(|db| db.execute("DELETE FROM kv WHERE k=?", [backup::TOLD]).and_then(|_| db.execute("UPDATE kv SET v='false' WHERE k=?", [backup::LOST])).map(drop).map_err(|e| e.to_string())).await.map_err(internal)?;
    ok(json!({"ok": true}))
}

async fn edits(State(app): State<Ctx>, Query(q): Args) -> Reply {
    let (limit, offset) = page(&q)?;
    ok(app.query(move |db| edit::all(db, limit, offset)).await.map_err(internal)?)
}

async fn edit_view(State(app): State<Ctx>, Seg((kind, id)): Seg<(String, String)>) -> Reply {
    let id = number(&id)?;
    let roots = app.folders().map_err(internal)?;
    found(app.query(move |db| edit::view(db, &kind, id, &roots)).await.map_err(internal)?)
}

/// 重建這些專輯，成功時回覆 `v`。正在掃描時不等：掃描完會接著做。
async fn redone(app: &Ctx, albums: HashSet<i64>, mut v: Value) -> Reply {
    let (tx, rx) = oneshot::channel();
    let _ = app.keep.tx.send(Msg::Redo(albums, tx));
    match tokio::time::timeout(Duration::from_secs(15), rx).await {
        Ok(Ok(r)) => r.map_err(internal)?,
        Ok(Err(_)) => return Err(internal("正在結束".into())),
        Err(_) => v["later"] = json!(true),
    }
    ok(v)
}

async fn change(State(app): State<Ctx>, body: Bytes) -> Reply {
    let b = parse(&body)?;
    let (kind, ids) = (b["kind"].as_str().ok_or_else(|| bad("kind"))?.to_string(), ids(&b)?);
    let set = b["set"].as_object().cloned().ok_or_else(|| bad("set"))?;
    let (hit, batch) = away(&app, move |app| {
        let mut db = lib::open(&app.db_path)?;
        // 多片套裝的每一片一起改，才不會因為名稱不同就散掉；復原也是一次。片名只改那一片的
        let ids = if kind == "album" && !set.keys().all(|f| discs::part(f).is_some()) { discs::every(&db, &ids)? } else { ids };
        edit::change(&mut db, &kind, &ids, &set)
    }).await.map_err(refused)?;
    redone(&app, hit, json!({"ok": true, "batch": batch})).await
}

async fn undoable(State(app): State<Ctx>) -> Reply {
    ok(app.query(undo::recent).await.map_err(internal)?)
}

/// 復原一次更正；之後又改過的不動，說有幾項。
async fn undo_edit(State(app): State<Ctx>, body: Bytes) -> Reply {
    let batch = parse(&body)?["batch"].as_i64().ok_or_else(|| bad("batch"))?;
    let roots = app.folders().map_err(internal)?;
    let r = away(&app, move |app| undo::run(&mut lib::open(&app.db_path)?, batch, &roots)).await.map_err(refused)?;
    redone(&app, r.hit, json!({"ok": true, "done": r.done, "skipped": r.skipped})).await
}

async fn cover(State(app): State<Ctx>, body: Bytes) -> Reply {
    let b = parse(&body)?;
    let data = b["data"].as_str().and_then(unbase64).ok_or_else(|| bad("data"))?;
    drop((b, body));
    let hash = away(&app, move |app| edit::add_cover(&lib::open(&app.db_path)?, &app.cache, &data)).await.map_err(refused)?;
    ok(json!({"cover": hash}))
}

fn unbase64(s: &str) -> Option<Vec<u8>> {
    let (mut out, mut acc, mut bits) = (Vec::with_capacity(s.len() / 4 * 3), 0u32, 0);
    for c in s.trim_end_matches('=').bytes() {
        let v = match c {
            b'A'..=b'Z' => c - b'A',
            b'a'..=b'z' => c - b'a' + 26,
            b'0'..=b'9' => c - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            _ => return None,
        };
        acc = acc << 6 | v as u32;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((acc >> bits) as u8);
            acc &= (1 << bits) - 1;
        }
    }
    Some(out)
}

pub(crate) async fn editions_of(State(app): State<Ctx>, Seg(id): Seg<String>) -> Reply {
    let id = number(&id)?;
    found(app.query(move |db| {
        let v = editions::view(db, id)?;
        let joined = tidy::joined(db, id)?;
        // 每一片自己的品番與封面；只有一片的不帶
        let each = crate::library::each_disc(db, id)?;
        Ok(v.map(|mut v| { v["joined"] = json!(joined); if let Some(l) = each { v["each"] = l } v }))
    }).await.map_err(internal)?)
}

/// 改版本或多片。回覆的 `back` 用來復原這一次：`{do: "back", ids: [back]}`。
async fn regroup(State(app): State<Ctx>, body: Bytes) -> Reply {
    let b = parse(&body)?;
    let (what, ids) = (b["do"].as_str().ok_or_else(|| bad("do"))?.to_string(), ids(&b)?);
    let back = away(&app, move |app| {
        let mut db = lib::open(&app.db_path)?;
        let mut kept = lock(&app.keep.back);
        if what == "back" {
            let i = kept.iter().position(|x| Some(&x.0) == ids.first()).ok_or("太久以前了，不能復原")?;
            let r = editions::undo(&mut db, &kept[i].1).map(|()| None);
            kept.remove(i);
            return r;
        }
        let back = editions::change(&mut db, &what, &ids)?;
        let id = (lib::now() * 1000.0) as i64;
        kept.push((id, back));
        let over = kept.len().saturating_sub(20);
        kept.drain(..over);
        Ok(Some(id))
    }).await.map_err(refused)?;
    // 正在掃描時，掃描可能用改之前的內容歸類；排在後面再歸一次
    redone(&app, HashSet::new(), json!({"ok": true, "back": back})).await
}

async fn untidy(State(app): State<Ctx>, Query(q): Args) -> Reply {
    let (skipped, shell) = (q.get("skipped").is_some_and(|v| v == "1"), app.shell.get().is_some());
    let mut v = app.query(move |db| tidy::report(db, skipped)).await.map_err(internal)?;
    v["reveal"] = json!(shell);
    ok(v)
}

/// 整理：合成一張、拆開、依檔名編曲號、忽略。
async fn put_right(State(app): State<Ctx>, body: Bytes) -> Reply {
    let b = parse(&body)?;
    let what = b["do"].as_str().ok_or_else(|| bad("do"))?.to_string();
    if what == "skip" {
        let get = |k: &str| b[k].as_str().map(str::to_string).ok_or_else(|| bad(k));
        let (kind, key, on) = (get("kind")?, get("key")?, b["on"].as_bool().ok_or_else(|| bad("on"))?);
        // 忽略過的不自動排成多片，放回來就要重新歸類
        let split = kind == "split";
        app.db.write(move |db| tidy::skip(db, &kind, &key, on)).await.map_err(refused)?;
        return if split { redone(&app, HashSet::new(), json!({"ok": true})).await } else { ok(json!({"ok": true})) };
    }
    let ids = ids(&b)?;
    let (hit, batch) = away(&app, move |app| {
        let mut db = lib::connect(&app.db_path)?;
        match (what.as_str(), ids.as_slice()) {
            ("join", _) => Ok((tidy::join(&mut db, &ids)?, None)),
            ("part", [id]) => Ok((tidy::part(&mut db, *id)?, None)),
            ("number", [id]) => tidy::renumber(&mut db, *id),
            _ => Err("不認得的動作".into()),
        }
    }).await.map_err(refused)?;
    redone(&app, hit, json!({"ok": true, "batch": batch})).await
}

async fn folder(State(app): State<Ctx>, Query(q): Args) -> Reply {
    let (roots, dir) = (app.folders().map_err(internal)?, q.get("path").cloned());
    let shell = app.shell.get().is_some();
    let v = app.query(move |db| folders::view(db, &roots, dir.as_deref())).await.map_err(internal)?;
    found(v.map(|mut v| { v["reveal"] = json!(shell); v }))
}

async fn folder_ids(State(app): State<Ctx>, Query(q): Args) -> Reply {
    let dir = q.get("path").cloned().ok_or_else(|| bad("path"))?;
    ok(json!(app.query(move |db| folders::ids(db, &dir)).await.map_err(internal)?))
}

/// 使用者上次手動備份到哪個資料夾。
const DIR: &str = "lb_backup_dir";
/// 每日備份另外放一份的資料夾，以及放過去的檔名。
const SECOND: &str = "lb_backup_second";
const MINE: &str = "lb_backup_mine";

async fn backups(State(app): State<Ctx>) -> Reply {
    let (dir, second, late) = app.query(|db| Ok((lib::kv_get(db, DIR), lib::kv_get(db, SECOND), lib::kv_get(db, backup::LATE)))).await.map_err(internal)?;
    let v = away(&app, move |app| {
        let mut list = backup::list(app.data());
        list.extend(backup::upgrades(app.data()));
        for d in [&dir, &second].into_iter().flatten().filter_map(Value::as_str) {
            list.extend(backup::list_in(Path::new(d)));
        }
        list.sort_by(|a, b| b.created.cmp(&a.created).then_with(|| a.path.cmp(&b.path)));
        list.dedup_by(|a, b| a.path == b.path);
        let trouble = lock(&app.keep.trouble).clone();
        // 補做的，裡面不是升級前的樣子
        let late: Vec<i64> = late.and_then(|v| serde_json::from_value(v).ok()).unwrap_or_default();
        let list: Vec<Value> = list.iter().map(|b| {
            let mut v = b.json();
            if b.kind == backup::Kind::Upgrade && late.contains(&b.created) {
                v["kind"] = json!("late");
            }
            v
        }).collect();
        Ok(json!({"dir": dir, "second": second, "trouble": trouble, "list": list}))
    });
    ok(v.await.map_err(internal)?)
}

fn full(b: &Value, k: &str) -> std::result::Result<PathBuf, axum::response::Response> {
    b[k].as_str().map(|s| PathBuf::from(crate::text::strip(s))).filter(|p| p.is_absolute()).ok_or_else(|| refused("要輸入完整的路徑"))
}

async fn back_up(State(app): State<Ctx>, body: Bytes) -> Reply {
    let dir = full(&parse(&body)?, "dir")?;
    let _work = app.work();
    let text = dir.to_string_lossy().into_owned();
    let made = away(&app, move |app| backup::make(app.data(), &dir, backup::Kind::Manual)).await.map_err(refused)?;
    app.db.write(move |db| lib::kv_set(db, DIR, &json!(text))).await.map_err(internal)?;
    ok(json!({"path": made.to_string_lossy()}))
}

/// 最愛、播放紀錄、更正、播放清單等匯出成 JSON 與 M3U8。
async fn export(State(app): State<Ctx>, body: Bytes) -> Reply {
    let dir = full(&parse(&body)?, "dir")?;
    let _work = app.work();
    let made = away(&app, move |app| crate::export::export(app.data(), &dir)).await.map_err(refused)?;
    ok(json!({"path": made.to_string_lossy()}))
}

/// 選第二個備份位置；null 是不用。
async fn second(State(app): State<Ctx>, body: Bytes) -> Reply {
    let b = parse(&body)?;
    let dir = if b["dir"].is_null() { None } else { Some(full(&b, "dir")?) };
    if let Some(d) = dir.clone() {
        let data = app.data().to_path_buf();
        away(&app, move |_| if !d.is_dir() { Err("找不到這個資料夾".into()) } else if d == data.join("backups") { Err("要選別的資料夾".into()) } else { Ok(()) }).await.map_err(refused)?;
    }
    app.db.write(move |db| lib::kv_set(db, SECOND, &json!(dir))).await.map_err(internal)?;
    let _ = app.keep.tx.send(Msg::Copy);
    ok(json!({"ok": true}))
}

async fn check(State(app): State<Ctx>, body: Bytes) -> Reply {
    let file = full(&parse(&body)?, "path")?;
    ok(away(&app, move |app| backup::check(app.data(), &file)).await.map_err(refused)?.json())
}

/// 檢查並準備好之後重新啟動，在還沒開啟資料庫時換上去。
async fn restore(State(app): State<Ctx>, body: Bytes) -> Reply {
    let file = full(&parse(&body)?, "path")?;
    let work = app.work();
    let info = away(&app, move |app| backup::prepare(app.data(), &file)).await.map_err(refused)?;
    let me = app.clone();
    tokio::spawn(async move {
        // 先讓畫面收到回覆
        tokio::time::sleep(Duration::from_millis(300)).await;
        drop(work);
        me.restart();
    });
    ok(info.json())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn base64() {
        assert_eq!(unbase64("UmluZG8=").unwrap(), b"Rindo");
        assert_eq!(unbase64("/+8A").unwrap(), [255, 239, 0]);
        assert!(unbase64("a b").is_none());
    }

    #[test]
    fn matches_follow_a_moved_album() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("library.db");
        drop(crate::ext::store::Store::open(&path).unwrap());
        let db = lib::connect(&path).unwrap();
        let put = |key: &str, by: &str, r: &str| db.execute("INSERT INTO x_item(kind,key,state,ref,by) VALUES('album',?,'ok',?,?)", [key, r, by]).unwrap();
        put("舊1", "user", "甲");
        put("新1", "auto", "乙");
        put("舊2", "auto", "丙");
        put("新2", "user", "丁");
        db.execute_batch("INSERT INTO x_art VALUES('舊1','c1'),('新1','c2'); INSERT INTO x_hint VALUES('人','r','舊1');
            INSERT INTO x_item(kind,key,state,ref,by) VALUES('bgm:art','舊1','ok','子','auto'); INSERT INTO lb_rekey VALUES('舊1','新1'),('舊2','新2'),('新1','新3');").unwrap();
        rekey(&db).unwrap();
        let list = |sql: &str| -> Vec<String> { db.prepare(sql).unwrap().query_map([], |r| r.get(0)).unwrap().collect::<rusqlite::Result<_>>().unwrap() };
        assert_eq!(list("SELECT key||ref||by FROM x_item ORDER BY 1"), ["新2丁user", "新3子auto", "新3甲user"]);
        assert_eq!(list("SELECT key||cover FROM x_art UNION ALL SELECT src FROM x_hint"), ["新3c1", "新3"]);
        assert!(list("SELECT old FROM lb_rekey").is_empty());
    }
}
