//! 誰配哪個角色的離線資料：Bangumi 官方每週匯出一次的整包（<https://github.com/bangumi/Archive>），從裡面挑出動畫的配音，
//! 存成 `cast.db`。只補 AniList 沒有的；和音樂庫分開放，可以整個刪掉重來，不備份也不匯出。
//!
//! 同一次下載也做 `songs.db`（見 `songs.rs`）。`cast.db` 的格式不動，退回舊版照樣能用。
//!
//! 遊戲不收：很多原版沒有語音，配音是移植時才有的。
//! 只收「作品首發時角色的原聲」（關聯種類 0），譯配與真人演員不收。同一個角色有兩位以上、或另外有日文配音的，留著但標成分不出來。
use super::judge::tkey;
use super::songs;
use super::net::{Request, Web};
use crate::db::lock;
use crate::library::Result;
use crate::names;
use flate2::read::DeflateDecoder;
use axum::http::Uri;
use rusqlite::{params, Connection, OpenFlags};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::io::{BufRead, BufReader, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;

/// 內容或存法改了就加一，舊的檔案不用。
const VERSION: i64 = 1;
/// 給人看的頁面，與說明最新一份在哪裡的檔案。
pub const PAGE: &str = "https://github.com/bangumi/Archive";
const LATEST: &str = "https://raw.githubusercontent.com/bangumi/Archive/master/aux/latest.json";
const FILES: &str = "https://github.com/bangumi/Archive/releases/download/archive/";
/// 現在是 475 MB；大得離譜的不下載。
const MOST: u64 = 2 << 30;
/// 使用者按了取消。
const STOP: &str = "停止";

fn err(e: impl std::fmt::Display) -> String {
    e.to_string()
}

/// 整包的 ZIP 裡的一個檔案，邊解壓縮邊一行一行讀，不整個放進記憶體。
pub(crate) fn lines(zip: &Path, name: &str) -> Result<impl Iterator<Item = Result<String>>> {
    let bad = || format!("壓縮檔裡沒有 {name}");
    let mut f = File::open(zip).map_err(err)?;
    let size = f.metadata().map_err(err)?.len();
    let tail = size.min(66_000);
    f.seek(SeekFrom::Start(size - tail)).map_err(err)?;
    let mut end = Vec::new();
    f.read_to_end(&mut end).map_err(err)?;
    let at = end.windows(4).rposition(|w| w == b"PK\x05\x06").ok_or_else(bad)?;
    let n = |b: &[u8], at: usize, len: usize| b.get(at..at + len).map(|x| x.iter().rev().fold(0u64, |a, c| a << 8 | u64::from(*c))).ok_or_else(bad);
    let (len, start) = (n(&end, at + 12, 4)?, n(&end, at + 16, 4)?);
    f.seek(SeekFrom::Start(start)).map_err(err)?;
    let mut dir = Vec::new();
    Read::by_ref(&mut f).take(len.min(1 << 20)).read_to_end(&mut dir).map_err(err)?;
    let mut at = 0;
    while dir.get(at..at + 4) == Some(b"PK\x01\x02") {
        let (method, packed) = (n(&dir, at + 10, 2)?, n(&dir, at + 20, 4)?);
        let (a, b, c, head) = (n(&dir, at + 28, 2)? as usize, n(&dir, at + 30, 2)? as usize, n(&dir, at + 32, 2)? as usize, n(&dir, at + 42, 4)?);
        if dir.get(at + 46..at + 46 + a) == Some(name.as_bytes()) && method == 8 {
            let mut local = [0; 30];
            f.seek(SeekFrom::Start(head)).map_err(err)?;
            f.read_exact(&mut local).map_err(err)?;
            f.seek(SeekFrom::Current((n(&local, 26, 2)? + n(&local, 28, 2)?) as i64)).map_err(err)?;
            return Ok(BufReader::with_capacity(1 << 18, DeflateDecoder::new(BufReader::with_capacity(1 << 18, f.take(packed)))).lines().map(|l| l.map_err(err)));
        }
        at += 46 + a + b + c;
    }
    Err(bad())
}

pub(crate) fn rows(zip: &Path, name: &str) -> Result<impl Iterator<Item = Result<Value>>> {
    Ok(lines(zip, name)?.map(|l| serde_json::from_str(&l?).map_err(err)))
}

/// 每一行開頭是 `{"id":1,"type":2,`，不是動畫的不必整行解析。
fn anime(line: &str) -> Option<i64> {
    ids(line).filter(|x| x.1 == 2).map(|x| x.0)
}

/// 每一行開頭的編號與種類；沒寫種類的是 0。
pub(crate) fn ids(line: &str) -> Option<(i64, i64)> {
    let (id, rest) = line.strip_prefix("{\"id\":")?.split_once(',')?;
    let kind = rest.strip_prefix("\"type\":").and_then(|x| x.split_once(',')?.0.parse().ok()).unwrap_or(0);
    Some((id.parse().ok()?, kind))
}

/// 說停就停。
pub(crate) type Stop<'a> = &'a dyn Fn() -> Result<()>;

/// 從下載的整包做出 `to`。`stop` 說停就停，回傳有幾部作品。
pub fn build(zip: &Path, to: &Path, stop: &dyn Fn() -> bool) -> Result<usize> {
    let halt = || if stop() { Err(STOP.to_string()) } else { Ok(()) };
    // （作品、角色）→ 原聲的人；另外有日文配音的，首發不是日文
    let mut cast: HashMap<(i64, i64), Vec<i64>> = HashMap::new();
    let mut dubbed: HashSet<(i64, i64)> = HashSet::new();
    for (i, r) in rows(zip, "person-characters.jsonlines")?.enumerate() {
        let r = r?;
        if i % 4096 == 0 { halt()?; }
        let n = |k: &str| r[k].as_i64().ok_or("匯出的格式不同");
        let at = (n("subject_id")?, n("character_id")?);
        match n("type")? {
            0 => { let l = cast.entry(at).or_default(); if !l.contains(&n("person_id")?) { l.push(n("person_id")?) } }
            4 => drop(dubbed.insert(at)),
            _ => {}
        }
    }
    let voiced: HashSet<i64> = cast.keys().map(|x| x.0).collect();
    let _ = std::fs::remove_file(to);
    let mut db = Connection::open(to).map_err(err)?;
    db.execute_batch("PRAGMA journal_mode=OFF; PRAGMA synchronous=OFF;
        CREATE TABLE work(id INTEGER PRIMARY KEY, key TEXT NOT NULL, title TEXT NOT NULL, year INTEGER NOT NULL, format TEXT NOT NULL);
        CREATE TABLE meta(k TEXT PRIMARY KEY, v TEXT);
        CREATE TABLE name(id INTEGER PRIMARY KEY, name TEXT NOT NULL);
        CREATE TABLE role(work INTEGER NOT NULL, key TEXT NOT NULL, char INTEGER NOT NULL, voice INTEGER NOT NULL, vkey TEXT NOT NULL, sure INTEGER NOT NULL);").map_err(err)?;
    let tx = db.transaction().map_err(err)?;
    let mut works = HashSet::new();
    {
        let mut put = tx.prepare("INSERT INTO work VALUES(?,?,?,?,?)").map_err(err)?;
        for (i, l) in lines(zip, "subject.jsonlines")?.enumerate() {
            let l = l?;
            if i % 4096 == 0 { halt()?; }
            let Some(id) = anime(&l).filter(|x| voiced.contains(x)) else { continue };
            let v: Value = serde_json::from_str(&l).map_err(err)?;
            let title = v["name"].as_str().unwrap_or_default().trim();
            let Some(year) = v["date"].as_str().and_then(|d| d.get(..4)?.parse::<i64>().ok()).filter(|y| *y > 1900) else { continue };
            let format = match v["platform"].as_i64() { Some(1) => "TV", Some(2) => "OVA", Some(3) => "MOVIE", Some(5) => "ONA", _ => "" };
            if tkey(title).chars().count() >= 2 {
                put.execute(params![id, tkey(title), title, year, format]).map_err(err)?;
                works.insert(id);
            }
        }
    }
    cast.retain(|k, _| works.contains(&k.0));
    let (chars, people): (HashSet<i64>, HashSet<i64>) = (cast.keys().map(|x| x.1).collect(), cast.values().flatten().copied().collect());
    let named = |file: &str, want: &HashSet<i64>| -> Result<HashMap<i64, String>> {
        let mut out = HashMap::new();
        for (i, l) in lines(zip, file)?.enumerate() {
            let l = l?;
            if i % 4096 == 0 { halt()?; }
            let id = l.strip_prefix("{\"id\":").and_then(|x| x.split_once(',')?.0.parse::<i64>().ok()).ok_or("匯出的格式不同")?;
            if want.contains(&id) {
                let v: Value = serde_json::from_str(&l).map_err(err)?;
                out.insert(id, v["name"].as_str().unwrap_or_default().trim().to_string());
            }
        }
        Ok(out)
    };
    let (chars, people) = (named("character.jsonlines", &chars)?, named("person.jsonlines", &people)?);
    {
        // 角色與人物的編號各自算，所以一個用負的
        let (mut name, mut role) = (tx.prepare("INSERT INTO name VALUES(?,?)").map_err(err)?, tx.prepare("INSERT INTO role VALUES(?,?,?,?,?,?)").map_err(err)?);
        for (id, n) in chars.iter().map(|(i, n)| (*i, n)).chain(people.iter().map(|(i, n)| (-i, n))) {
            name.execute(params![id, n]).map_err(err)?;
        }
        let mut all: Vec<_> = cast.iter().collect();
        all.sort_unstable();
        for (at, voices) in all {
            let Some(who) = chars.get(&at.1).filter(|n| !n.is_empty()) else { continue };
            let sure = voices.len() == 1 && !dubbed.contains(at);
            // 有的寫「？？？」
            for (v, n) in voices.iter().filter_map(|v| Some((v, people.get(v)?))).filter(|x| !tkey(x.1).is_empty()) {
                role.execute(params![at.0, names::key(who), at.1, -v, names::key(n), sure]).map_err(err)?;
            }
        }
    }
    tx.execute_batch("CREATE INDEX i_work ON work(key); CREATE INDEX i_role ON role(work); CREATE INDEX i_key ON role(key); CREATE INDEX i_voice ON role(vkey);").map_err(err)?;
    tx.pragma_update(None, "user_version", VERSION).map_err(err)?;
    tx.commit().map_err(err)?;
    db.execute_batch("VACUUM").map_err(err)?;
    Ok(works.len())
}

/// 一部作品與它的角色表。聲優空的是分不出來。
#[derive(Clone)]
pub(crate) struct Work {
    pub id: i64,
    pub title: String,
    pub year: i64,
    pub format: String,
    pub cast: Vec<(String, Vec<String>)>,
}

/// 正在做的事：`done`、`total` 是下載了多少；下載完還要整理一下。
#[derive(Default, Clone)]
struct Job {
    on: bool,
    done: u64,
    total: u64,
    error: Option<String>,
}

/// 沒有下載過的時候是空的。
pub struct Offline {
    path: PathBuf,
    db: Mutex<Option<Connection>>,
    job: Mutex<Job>,
    halt: AtomicBool,
    /// 對音樂庫時正在讀 `songs.db`，這時不換檔也不刪
    book: Mutex<()>,
}

/// 只連這幾個網域，轉址也是。
fn allowed(url: &str) -> bool {
    let Ok(u) = url.parse::<Uri>() else { return false };
    let host = u.host().unwrap_or_default();
    u.scheme_str() == Some("https") && u.authority().is_some_and(|a| a.as_str() == host) && ["github.com", "raw.githubusercontent.com", "release-assets.githubusercontent.com", "objects.githubusercontent.com"].contains(&host)
}

impl Offline {
    pub fn new(library: &Path) -> Self {
        let me = Self { path: library.with_file_name("cast.db"), db: Mutex::default(), job: Mutex::default(), halt: AtomicBool::new(false), book: Mutex::default() };
        me.sweep(); // 上次做到一半關掉的
        me.reopen();
        me
    }

    /// 檔案換過或刪掉之後。舊版、壞掉的當成沒有。
    pub fn reopen(&self) {
        let open = || -> rusqlite::Result<Connection> {
            let db = Connection::open_with_flags(&self.path, OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX)?;
            let v: i64 = db.query_row("PRAGMA user_version", [], |r| r.get(0))?;
            db.query_row("SELECT 1 FROM work LIMIT 1", [], |_| Ok(()))?;
            if v == VERSION { Ok(db) } else { Err(rusqlite::Error::InvalidQuery) }
        };
        let new = if self.path.exists() { open().ok() } else { None };
        *lock(&self.db) = new;
    }

    /// 讀的時候才發現檔案壞了或被改過：當成沒有，不要連累整頁。
    fn ask<T: Default>(&self, read: impl FnOnce(&Connection) -> Result<T>) -> T {
        let mut db = lock(&self.db);
        let Some(r) = db.as_ref().map(read) else { return T::default() };
        r.unwrap_or_else(|e| {
            crate::log(&format!("離線的角色資料壞了，不再使用：{e}"));
            *db = None;
            T::default()
        })
    }

    /// 角色表裡有這個名字（比對鍵；角色或聲優）的作品，各自的鍵。
    pub(crate) fn with(&self, who: &str) -> HashSet<String> {
        self.ask(|db| {
            let mut q = db.prepare_cached("SELECT DISTINCT w.key FROM work w WHERE w.id IN (SELECT work FROM role WHERE key=?1 UNION SELECT work FROM role WHERE vkey=?1)").map_err(err)?;
            let r = q.query_map([who], |r| r.get(0)).map_err(err)?.collect::<rusqlite::Result<_>>();
            r.map_err(err)
        })
    }

    /// 叫這個名字的每一部。
    pub(crate) fn works(&self, key: &str) -> Vec<Work> {
        self.ask(|db| {
            let mut q = db.prepare_cached("SELECT id,title,year,format FROM work WHERE key=? ORDER BY year,id").map_err(err)?;
            let mut all: Vec<Work> = q.query_map([key], |r| Ok(Work { id: r.get(0)?, title: r.get(1)?, year: r.get(2)?, format: r.get(3)?, cast: Vec::new() })).map_err(err)?.collect::<rusqlite::Result<_>>().map_err(err)?;
            let mut q = db.prepare_cached("SELECT r.char,c.name,v.name,r.sure FROM role r JOIN name c ON c.id=r.char JOIN name v ON v.id=r.voice WHERE r.work=? ORDER BY r.rowid").map_err(err)?;
            for w in &mut all {
                let mut rows = q.query([w.id]).map_err(err)?;
                let mut last = None;
                while let Some(r) = rows.next().map_err(err)? {
                    let (id, char, voice, sure): (i64, String, String, bool) = r.try_into().map_err(err)?;
                    if last != Some(id) {
                        w.cast.push((char, Vec::new()));
                        last = Some(id);
                    }
                    if let Some(c) = w.cast.last_mut().filter(|_| sure) {
                        c.1.push(voice);
                    }
                }
            }
            Ok(all)
        })
    }

    /// 有幾部動畫、哪一天的資料，以及下載的進度。
    pub fn status(&self) -> Value {
        let have = lock(&self.db).as_ref().and_then(|db| db.query_row("SELECT (SELECT COUNT(*) FROM work),(SELECT v FROM meta WHERE k='at')", [], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, Option<String>>(1)?))).ok());
        let j = lock(&self.job).clone();
        let songs = self.songs().map(|x| x.0);
        json!({"songs": songs, "works": have.as_ref().map(|x| x.0), "at": have.and_then(|x| x.1), "size": std::fs::metadata(&self.path).ok().map(|m| m.len()), "on": j.on, "done": j.done, "total": j.total, "error": j.error})
    }

    fn part(&self, end: &str) -> PathBuf {
        self.path.with_file_name(format!("cast.{end}"))
    }

    fn sweep(&self) {
        for end in ["zip", "new"] {
            let _ = std::fs::remove_file(self.part(end));
        }
        let _ = std::fs::remove_file(self.path.with_file_name("songs.new"));
    }

    /// 片頭曲、片尾曲與插入歌的資料。
    pub(crate) fn book(&self) -> PathBuf {
        self.path.with_file_name("songs.db")
    }

    /// 有幾首、哪一份匯出做的。
    pub(crate) fn songs(&self) -> Option<(i64, String)> {
        songs::about(&self.book())
    }

    /// 拿著的時候不會換檔。
    pub(crate) fn reading(&self) -> std::sync::MutexGuard<'_, ()> {
        lock(&self.book)
    }

    /// 有沒有歌名原本的寫法。
    pub(crate) fn named(&self) -> bool {
        songs::named(&self.book())
    }

    /// 每部動畫有哪些主題歌；沒有下載過的是空的。
    pub(crate) fn known(&self) -> Vec<songs::Known> {
        let _b = lock(&self.book);
        if self.songs().is_none() {
            return Vec::new();
        }
        songs::known(&self.book()).unwrap_or_else(|e| { crate::log(&format!("離線的歌曲資料壞了，不再使用：{e}")); Vec::new() })
    }

    /// 重新對一次音樂庫；回傳有沒有變。
    pub(crate) fn match_songs(&self, on: bool, db: &crate::db::Db, store: &super::store::Store) -> Result<bool> {
        let _b = lock(&self.book);
        let r = songs::refresh(&self.book(), on, db, store)?;
        store.set_meta("songs", &songs::stamp(&self.book(), on, db)?)?;
        Ok(r)
    }

    /// 剛開啟時：和上次對的一樣就不必再對。
    pub(crate) fn matched(&self, on: bool, db: &crate::db::Db, store: &super::store::Store) -> bool {
        songs::stamp(&self.book(), on, db).ok() == store.meta("songs")
    }

    /// 開始下載；已經在做就不再開一個。
    pub(crate) fn begin(&self) -> bool {
        let mut j = lock(&self.job);
        let new = !j.on;
        if new {
            *j = Job { on: true, ..Job::default() };
            self.halt.store(false, Ordering::SeqCst);
        }
        new
    }

    /// 取消下載。
    pub fn halt(&self) {
        self.halt.store(true, Ordering::SeqCst);
    }

    /// 下載最新的一份並換上去；`begin` 之後才叫。原本的在換好之前照用，失敗了也還在。
    pub(crate) fn fetch(&self, web: &dyn Web) -> bool {
        let r = self.get(web);
        self.sweep();
        let mut j = lock(&self.job);
        j.on = false;
        if let Err(e) = &r {
            if e != STOP {
                crate::log(&format!("下載離線的角色資料失敗：{e}"));
                j.error = Some(e.clone());
            }
        }
        r.is_ok()
    }

    fn get(&self, web: &dyn Web) -> Result<()> {
        let stop = || self.halt.load(Ordering::SeqCst);
        let r = web.send(&Request { url: LATEST, body: None, limit: 1 << 16, off: &stop })?;
        let v: Value = if r.status == 200 { serde_json::from_slice(&r.body).map_err(err)? } else { return Err(format!("對方回覆 {}", r.status)) };
        let (url, size) = (v["browser_download_url"].as_str().unwrap_or_default(), v["size"].as_u64().unwrap_or(0));
        let sum = v["digest"].as_str().and_then(|d| d.strip_prefix("sha256:")).unwrap_or_default().to_string();
        if !url.starts_with(FILES) || size == 0 || size > MOST || sum.len() != 64 {
            return Err("看不懂對方的檔案說明".into());
        }
        let have = lock(&self.db).as_ref().and_then(|db| db.query_row("SELECT v FROM meta WHERE k='sum'", [], |r| r.get::<_, String>(0)).ok());
        // 0.9 下載過的只有角色，同一份也要再下載一次才做得出歌曲
        let (cast, book) = (have.as_ref() == Some(&sum), self.songs().is_some_and(|x| x.1 == sum) && songs::named(&self.book()) && matches!(songs::aired(&self.book()), Ok(Some(_))));
        if cast && book {
            return Ok(()); // 已經是最新的
        }
        lock(&self.job).total = size;
        let (zip, new) = (self.part("zip"), self.part("new"));
        let mut url = url.to_string();
        let mut hash = Sha256::new();
        for hop in 0.. {
            if !allowed(&url) || hop > 4 {
                return Err("對方轉到別的地方，沒有下載".into());
            }
            let mut out = File::create(&zip).map_err(err)?;
            hash = Sha256::new();
            let mut n = 0;
            let r = web.pull(&url, &mut |b| {
                n += b.len() as u64;
                if stop() { return Err(STOP.into()); } // 對方沒送來東西時也會來問，`b` 是空的
                if n > size { return Err("下載的檔案和說明的不同".into()); }
                hash.update(b);
                lock(&self.job).done = n;
                out.write_all(b).map_err(err)
            })?;
            match (r.status, r.location) {
                (200, _) => break,
                (301 | 302 | 303 | 307 | 308, Some(to)) => url = to,
                (n, _) => return Err(format!("對方回覆 {n}")),
            }
        }
        if hash.finalize().iter().map(|b| format!("{b:02x}")).collect::<String>() != sum {
            return Err("下載的檔案和說明的不同".into());
        }
        if !cast {
            if build(&zip, &new, &stop)? < 1000 {
                return Err("下載的檔案裡沒有動畫".into());
            }
            let db = Connection::open(&new).map_err(err)?;
            db.execute("INSERT INTO meta VALUES('sum',?),('at',?)", params![sum, v["created_at"].as_str().and_then(|t| t.get(..10))]).map_err(err)?;
            db.close().map_err(|e| err(e.1))?;
            let r = self.swap(&new, &self.path, || *lock(&self.db) = None);
            self.reopen();
            r?;
        }
        let r = if book { Ok(()) } else { self.make_book(&zip, &sum) };
        match r {
            // 角色已經換好了，歌曲做不出來不算整個失敗
            Err(e) if !cast && e != STOP => { crate::log(&format!("整理離線的歌曲資料失敗：{e}")); Ok(()) }
            r => r,
        }
    }

    fn make_book(&self, zip: &Path, sum: &str) -> Result<()> {
        let new = self.path.with_file_name("songs.new");
        let r = songs::build(zip, &new, &|| if self.halt.load(Ordering::SeqCst) { Err(STOP.into()) } else { Ok(()) }).map(drop);
        if r.as_ref().is_err_and(|e| e != STOP) {
            // 這一份做不出來的，記成空的：下次按更新時不必又下載同一份
            songs::blank(&new)?.close().map_err(|e| err(e.1))?;
        }
        if r.as_ref().err().is_none_or(|e| e != STOP) {
            songs::seal(&new, sum)?;
            self.swap(&new, &self.book(), || ())?;
        }
        r
    }

    /// 換上新的檔案。`shut` 關掉自己開著的。
    fn swap(&self, new: &Path, to: &Path, shut: impl Fn()) -> Result<()> {
        let mut tries = 0;
        loop {
            {
                let _b = lock(&self.book);
                // 整理到最後才取消或清掉的，也不換上去
                if self.halt.load(Ordering::SeqCst) {
                    return Err(STOP.into());
                }
                shut(); // Windows 上開著的檔案換不掉，所以先關
                match std::fs::rename(new, to) {
                    // 防毒軟體正在看剛寫好的檔案，或別的程式開著舊的那份時，暫時不能換
                    Err(e) if cfg!(windows) && tries < 25 && matches!(e.raw_os_error(), Some(5 | 32)) => tries += 1,
                    r => return r.map_err(err),
                }
            }
            std::thread::sleep(std::time::Duration::from_millis(200));
        }
    }

    /// 整個刪掉。刪不掉的也不再用。
    pub fn clear(&self) -> Result<()> {
        self.halt();
        let _b = lock(&self.book);
        *lock(&self.db) = None;
        let gone = |p: &Path| std::fs::remove_file(p).or_else(|e| if e.kind() == std::io::ErrorKind::NotFound { Ok(()) } else { Err(err(e)) });
        gone(&self.path).and(gone(&self.book()))
    }
}
