//! 備份與還原。
//!
//! 一份備份是一個 gzip 壓縮的 SQLite 檔：整個 `library.db`，加上 `external.db` 裡不能再抓一次的部分（表名前面加 `bk_`）。
//! 資料表一律從資料庫自己的目錄列舉，別的模組新增的表不必在這裡登記。
//! 還原分兩段：`prepare` 在程式執行中檢查並清理，`apply` 在下次啟動、還沒有人開資料庫時換上去。
use crate::db::lock;
use crate::ext::store::{path_for, Store};
use crate::library::{self as lib, dumps, normpath, Result, MAX_ID};
use crate::player::speaker;
use flate2::{bufread::GzDecoder, write::GzEncoder, Compression};
use rusqlite::backup::{Backup, StepResult};
use rusqlite::types::{Value as Sql, ValueRef};
use rusqlite::{config::DbConfig, params_from_iter, Connection, ErrorCode, OpenFlags, OptionalExtension};
use serde_json::{json, Value};
use std::collections::HashSet;
use std::fs::{self, File};
use std::io::{BufReader, Read, Write};
use std::path::{Path, PathBuf, MAIN_SEPARATOR};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::Mutex;
use std::time::Duration;

pub mod mend;

/// 備份檔的格式；改到舊版讀不懂時才加一。
const FORMAT: i64 = 1;
/// 解壓縮後的上限：五萬首約 200 MB，再大就當作有問題。
const LIMIT: u64 = 4 << 30;
/// 可以重新抓的外部資料。`x_item` 另外只留使用者自己選的。
const SKIP: [&str; 3] = ["x_hint", "x_art", "x_song"];
/// 還原時保留現在的值：已撤銷的手機不能因為還原而復活。
const REMOTE: &str = "remote";
/// 備份放在哪裡也以現在為準：不可信的備份檔不能指定去讀寫哪個位置。
const PLACES: [&str; 3] = ["lb_backup_dir", "lb_backup_second", "lb_backup_mine"];
/// 每次還原的編號。寫在資料庫裡，和資料一起生效，所以看得出「換好了，只是待還原的檔案還沒刪掉」。
const RESTORED: &str = "restored";
/// 還原的是哪一天的備份，使用者還沒按「知道了」。寫在換上去的那一份裡，資料換好了，通知就一定在。
pub(crate) const TOLD: &str = "lb_restored_at";
/// 音樂庫的檔案不見了、找到的那份備份（`{path, at}`），使用者還沒決定要不要還原；`false` 是說過「知道了」。
pub(crate) const LOST: &str = "lb_lost";
/// 沒有趕在升級之前做好的「升級前」備份（建立時間）；0 是還沒做成，下次開啟再試。
pub(crate) const LATE: &str = "lb_late";
/// 用過的最大曲目編號。還原後也不能變小，不然新歌會用到舊編號，佇列、手機裡存的編號就指到別首歌。
const LAST_ID: &str = "lb_last_id";
/// 編號的上限（JavaScript 能準確表示的整數）；備份裡更大的不採用，不然之後會沒有編號可用。
pub const EXT: &str = ".rondo-backup";
const DAY: i64 = 86400;
const BAD: &str = "備份檔已損壞，或不是 Rondo 的備份";
const WRITE: &str = "磁碟寫入失敗";
const NEWER: &str = "這份備份來自較新版的 Rondo，請先更新 Rondo";

/// 備份、準備還原、套用一次只做一件。
static ONE: Mutex<()> = Mutex::new(());

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Auto,
    Manual,
    /// 還原前自動留的
    Before,
    /// 升級前自動留的：沒有壓縮的兩個資料庫檔，還原時才轉成平常的樣子
    Upgrade,
}

impl Kind {
    pub fn name(self) -> &'static str {
        match self {
            Kind::Auto => "auto",
            Kind::Manual => "manual",
            Kind::Before => "before",
            Kind::Upgrade => "upgrade",
        }
    }

    fn from(s: &str) -> Option<Self> {
        [Kind::Auto, Kind::Manual, Kind::Before].into_iter().find(|k| k.name() == s)
    }
}

#[derive(Clone, Debug)]
pub struct Info {
    pub path: PathBuf,
    pub size: u64,
    /// 建立時間（UTC 秒）
    pub created: i64,
    pub kind: Kind,
    /// 只有檢查過的才有
    pub detail: Option<Detail>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Detail {
    pub app: String,
    pub created: i64,
    pub tracks: i64,
    pub albums: i64,
    pub likes: i64,
    pub plays: i64,
    /// 沒有還原的音樂資料夾：網路位置，而且現在的設定裡沒有
    pub dropped: Vec<String>,
}

impl Info {
    pub fn json(&self) -> Value {
        json!({"path": self.path.to_string_lossy(), "size": self.size, "created": self.created, "kind": self.kind.name(), "detail": self.detail.as_ref().map(Detail::json)})
    }
}

impl Detail {
    pub fn json(&self) -> Value {
        json!({"app": self.app, "created": self.created, "tracks": self.tracks, "albums": self.albums, "likes": self.likes, "plays": self.plays, "dropped": self.dropped})
    }
}

#[derive(Clone, Debug)]
pub struct Restored {
    pub detail: Detail,
    /// 還原前的資料；接續上次中斷的還原時沒有
    pub before: Option<PathBuf>,
    /// 手動配對也還原了。外部資料庫暫時不能寫時是 false，下次啟動再補
    pub external: bool,
}

fn err(e: impl std::fmt::Display) -> String {
    e.to_string()
}

/// 不可信的檔案出錯時，SQLite 的訊息可能帶有檔案裡的文字，一律換成固定的說法。
fn bad<E>(_: E) -> String {
    BAD.into()
}

fn q(name: &str) -> String {
    format!("\"{}\"", name.replace('"', "\"\""))
}

fn live(data: &Path) -> PathBuf {
    data.join("library.db")
}

fn own(data: &Path) -> PathBuf {
    data.join("backups")
}

fn with(path: &Path, tail: &str) -> PathBuf {
    let mut s = path.as_os_str().to_owned();
    s.push(tail);
    s.into()
}

// ---------- 檔案 ----------

/// 做到一半的檔案；不論怎麼離開都會清掉。
struct Tmp(PathBuf);

impl Tmp {
    fn new(dir: &Path) -> Self {
        static N: AtomicU32 = AtomicU32::new(0);
        Self(dir.join(format!("rondo-{}-{:.0}-{}.tmp", std::process::id(), lib::now() * 1e3, N.fetch_add(1, Ordering::Relaxed))))
    }
}

impl Drop for Tmp {
    fn drop(&mut self) {
        wipe(&self.0);
    }
}

fn wipe(db: &Path) {
    for tail in ["", "-journal", "-wal", "-shm"] {
        let _ = fs::remove_file(with(db, tail));
    }
}

/// 當掉時留下的半成品。留一天，免得刪到另一台電腦正在寫的。
fn sweep(dir: &Path) {
    for f in fs::read_dir(dir).into_iter().flatten().flatten() {
        let name = f.file_name().to_string_lossy().into_owned();
        let old = f.metadata().and_then(|m| m.modified()).ok().and_then(|t| t.elapsed().ok()).is_some_and(|d| d.as_secs() > DAY as u64);
        if old && name.starts_with("rondo-") && [".tmp", ".tmp-journal", ".tmp-wal", ".tmp-shm"].iter().any(|t| name.ends_with(t)) {
            let _ = fs::remove_file(f.path());
        }
    }
}

/// 內容確實寫進磁碟後才換成正式的名字，斷電也不會留下名字正確、內容不完整的檔案。
fn settle(tmp: &Path, to: &Path) -> Result<()> {
    fs::OpenOptions::new().write(true).open(tmp).and_then(|f| f.sync_all()).map_err(err)?;
    fs::rename(tmp, to).map_err(err)?;
    #[cfg(unix)]
    if let Some(d) = to.parent() {
        let _ = File::open(d).and_then(|d| d.sync_all());
    }
    Ok(())
}

/// 西元日期（UTC），用 400 年一輪的公式換算。
fn stamp(t: i64) -> String {
    let (days, s) = (t.div_euclid(DAY) + 719_468, t.rem_euclid(DAY));
    let (era, doe) = (days.div_euclid(146_097), days.rem_euclid(146_097));
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let (d, m) = (doy - (153 * mp + 2) / 5 + 1, if mp < 10 { mp + 3 } else { mp - 9 });
    format!("{:04}{m:02}{d:02}-{:02}{:02}{:02}", yoe + era * 400 + (m <= 2) as i64, s / 3600, s / 60 % 60, s % 60)
}

fn parse(name: &str) -> Option<(i64, Kind)> {
    let rest = name.strip_prefix("rondo-")?.strip_suffix(EXT)?;
    let (at, kind) = (rest.get(..15)?, Kind::from(rest.get(15..)?.strip_prefix('-')?)?);
    let n = |a: usize, b: usize| at.get(a..b).filter(|s| s.bytes().all(|c| c.is_ascii_digit()))?.parse::<i64>().ok();
    let (y, m, d) = (n(0, 4)?, n(4, 6)?, n(6, 8)?);
    let y0 = y - (m <= 2) as i64;
    let (era, yoe) = (y0.div_euclid(400), y0.rem_euclid(400));
    let doy = (153 * (m + if m > 2 { -3 } else { 9 }) + 2) / 5 + d - 1;
    let days = era * 146_097 + yoe * 365 + yoe / 4 - yoe / 100 + doy - 719_468;
    let t = days * DAY + n(9, 11)? * 3600 + n(11, 13)? * 60 + n(13, 15)?;
    // 換算回去要一樣，不存在的日期（例如 0230）才擋得掉
    (stamp(t) == at).then_some((t, kind))
}

/// `<data>/backups` 裡的備份，新的在前。只看檔名，不讀內容。
pub fn list(data: &Path) -> Vec<Info> {
    list_in(&own(data))
}

/// 升級前自動留的（`library-<版本>-<時間>.db`）。分開列，才不會被每日備份的整理刪掉。
pub fn upgrades(data: &Path) -> Vec<Info> {
    let own = own(data);
    let mut out: Vec<Info> = fs::read_dir(&own).into_iter().flatten().flatten().filter_map(|f| {
        let created = early(f.file_name().to_str()?)?;
        let m = f.metadata().ok().filter(|m| m.is_file())?;
        let ext = fs::metadata(partner(&f.path())?).map_or(0, |m| m.len());
        Some(Info { path: f.path(), size: m.len() + ext, created, kind: Kind::Upgrade, detail: None })
    }).collect();
    out.sort_by_key(|x| std::cmp::Reverse(x.created));
    out
}

fn early(name: &str) -> Option<i64> {
    let (v, at) = name.strip_prefix("library-")?.strip_suffix(".db")?.split_once('-')?;
    v.parse::<u32>().ok()?;
    at.parse().ok().filter(|t| *t > 0)
}

/// 同一次升級留下的外部資料。
fn partner(library: &Path) -> Option<PathBuf> {
    Some(library.with_file_name(library.file_name()?.to_str()?.replacen("library-", "external-", 1)))
}

/// 轉成平常的備份，放在暫存位置；原本的檔案不動。只收 Rondo 自己備份資料夾裡的。
fn convert(data: &Path, file: &Path, to: &Path) -> Result<bool> {
    let Some(at) = file.file_name().and_then(|n| early(n.to_str()?)).filter(|_| file.parent() == Some(own(data).as_path())) else { return Ok(false) };
    if !fs::symlink_metadata(file).is_ok_and(|m| m.is_file()) {
        return Err("找不到備份檔".into());
    }
    let ext = partner(file).filter(|p| p.exists());
    snapshot_with(file, ext.as_deref(), to, Kind::Upgrade, at)?;
    // 舊版少的資料表與欄位補上，才和現在的一樣
    let db = lib::open(to).map_err(bad)?;
    db.execute_batch(&format!("PRAGMA user_version={}; UPDATE bk_meta SET v='' WHERE k='app'", lib::VERSION)).map_err(bad)?;
    db.query_row("PRAGMA journal_mode=DELETE", [], |_| Ok(())).map_err(bad)?;
    db.close().map_err(|e| err(e.1))?;
    Ok(true)
}

/// 同上，看指定的資料夾。
pub fn list_in(dir: &Path) -> Vec<Info> {
    let mut out: Vec<Info> = fs::read_dir(dir).into_iter().flatten().flatten().filter_map(|f| {
        let (created, kind) = parse(f.file_name().to_str()?)?;
        let m = f.metadata().ok().filter(|m| m.is_file())?;
        Some(Info { path: f.path(), size: m.len(), created, kind, detail: None })
    }).collect();
    out.sort_by(|a, b| b.created.cmp(&a.created).then_with(|| b.path.cmp(&a.path)));
    out
}

// ---------- 資料庫 ----------

/// 不會建立新檔案，也不接受 `file:` 網址。`guard` 用在內容不可信的檔案。
fn open(path: &Path, write: bool, guard: bool) -> rusqlite::Result<Connection> {
    let mode = if write { OpenFlags::SQLITE_OPEN_READ_WRITE } else { OpenFlags::SQLITE_OPEN_READ_ONLY };
    let db = Connection::open_with_flags(path, mode | OpenFlags::SQLITE_OPEN_NO_MUTEX)?;
    db.busy_timeout(Duration::from_secs(30))?;
    if guard {
        harden(&db)?;
    }
    Ok(db)
}

fn harden(db: &Connection) -> rusqlite::Result<()> {
    db.set_db_config(DbConfig::SQLITE_DBCONFIG_DEFENSIVE, true)?;
    db.set_db_config(DbConfig::SQLITE_DBCONFIG_TRUSTED_SCHEMA, false)?;
    db.set_db_config(DbConfig::SQLITE_DBCONFIG_DQS_DML, false)?;
    db.execute_batch("PRAGMA cell_size_check=ON; PRAGMA mmap_size=0;")
}

fn sound(db: &Connection, how: &str) -> rusqlite::Result<bool> {
    db.query_row(&format!("PRAGMA {how}(1)"), [], |r| r.get::<_, String>(0)).map(|s| s == "ok")
}

fn page_size(db: &Connection) -> rusqlite::Result<i64> {
    db.query_row("PRAGMA page_size", [], |r| r.get(0))
}

fn count(db: &Connection, sql: &str) -> i64 {
    db.query_row(sql, [], |r| r.get(0)).unwrap_or(0)
}

/// 多片套裝算一張，和設定頁的相同；0.8.0 以前的備份沒有那張表。
fn counts(db: &Connection) -> [(&'static str, i64); 4] {
    COUNTS.map(|(k, sql)| (k, count(db, sql) - if k == "albums" { count(db, "SELECT COUNT(*) FROM lb_disc WHERE album_id<>main") } else { 0 }))
}

fn has(db: &Connection, table: &str) -> rusqlite::Result<bool> {
    db.query_row("SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name=?)", [table], |r| r.get(0))
}

/// 設定的原文；`kv_get` 會重新排版，這裡要原樣搬。
fn raw(db: &Connection, table: &str, k: &str) -> Option<String> {
    db.query_row(&format!("SELECT v FROM {table} WHERE k=?"), [k], |r| r.get(0)).optional().ok()??
}

fn copy(from: &Connection, to: &mut Connection, mut at: impl FnMut(i32) -> Result<()>) -> Result<()> {
    let b = Backup::new(from, to).map_err(err)?;
    let mut waits = 0;
    loop {
        at(b.progress().remaining)?;
        match b.step(64).map_err(err)? {
            StepResult::Done => return Ok(()),
            StepResult::More => waits = 0,
            _ if waits < 300 => {
                waits += 1;
                std::thread::sleep(Duration::from_millis(100));
            }
            _ => return Err("資料庫忙線中，請稍後再試".into()),
        }
    }
}

fn columns(db: &Connection, schema: &str, table: &str) -> rusqlite::Result<Vec<(String, String, i64)>> {
    db.prepare("SELECT name,type,pk FROM pragma_table_info(?1,?2)")?.query_map([table, schema], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?.collect()
}

/// 照欄位與主鍵寫出建表指令。不直接用來源的 SQL 文字，因為還原時那是不可信的。
fn create(to: &str, cols: &[(String, String, i64)]) -> String {
    let mut parts: Vec<String> = cols.iter().map(|(n, t, _)| {
        let plain = t.chars().all(|c| c.is_ascii_alphanumeric() || " _(),".contains(c)) && t.matches('(').count() == t.matches(')').count();
        format!("{} {}", q(n), if plain { t } else { "" })
    }).collect();
    let mut pk: Vec<_> = cols.iter().filter(|c| c.2 > 0).collect();
    pk.sort_by_key(|c| c.2);
    if !pk.is_empty() {
        parts.push(format!("PRIMARY KEY({})", pk.iter().map(|c| q(&c.0)).collect::<Vec<_>>().join(",")));
    }
    format!("CREATE TABLE {to}({})", parts.join(","))
}

// ---------- 備份 ----------

/// 備份到指定的資料夾（完整路徑）。程式可以照常使用。
pub fn make(data: &Path, dir: &Path, kind: Kind) -> Result<PathBuf> {
    let _one = lock(&ONE);
    make_at(data, dir, kind, lib::now() as i64)
}

fn make_at(data: &Path, dir: &Path, kind: Kind, mut now: i64) -> Result<PathBuf> {
    let own = own(data);
    fs::create_dir_all(&own).map_err(err)?;
    // 不替使用者建資料夾：隨身碟沒插時，會在別的地方建出一個同名的
    if !dir.is_absolute() || !dir.is_dir() {
        return Err("找不到備份資料夾".into());
    }
    sweep(&own);
    sweep(dir);
    let db = Tmp::new(&own);
    snapshot(&live(data), &db.0, kind, now)?;
    let to = loop {
        let to = dir.join(format!("rondo-{}-{}{EXT}", stamp(now), kind.name()));
        if fs::symlink_metadata(&to).is_err() {
            break to;
        }
        now += 1;
    };
    let gz = Tmp(with(&to, ".tmp"));
    pack(&db.0, &gz.0).map_err(|e| format!("備份寫入失敗：{e}"))?;
    same(&db.0, &gz.0)?;
    settle(&gz.0, &to)?;
    Ok(to)
}

/// 某一刻的完整內容。讀取交易一直開著，備份途中的寫入不會混進來，也不會讓它重頭來過。
fn snapshot(from: &Path, to: &Path, kind: Kind, now: i64) -> Result<()> {
    snapshot_with(from, Some(&path_for(from)), to, kind, now)
}

fn snapshot_with(from: &Path, ext: Option<&Path>, to: &Path, kind: Kind, now: i64) -> Result<()> {
    let mut db = Connection::open(to).map_err(err)?;
    db.execute_batch("PRAGMA synchronous=OFF").map_err(err)?;
    {
        let src = open(from, kind != Kind::Upgrade, false).map_err(err)?;
        src.execute_batch("BEGIN").map_err(err)?;
        count(&src, "SELECT COUNT(*) FROM sqlite_master");
        copy(&src, &mut db, |_| Ok(()))?;
    }
    db.query_row("PRAGMA journal_mode=DELETE", [], |_| Ok(())).map_err(err)?; // 只留一個檔案
    if !sound(&db, "quick_check").unwrap_or(false) {
        return Err("音樂庫的資料庫已損壞，沒有備份".into());
    }
    // 上次還原的外部資料還沒補完時，`bk_` 表比 external.db 新，原樣留著
    if let Some(ext) = ext.filter(|e| e.exists()).filter(|_| !has(&db, "bk_meta").unwrap_or(true)) {
        let take = || -> rusqlite::Result<()> {
            db.execute("ATTACH ? AS ext", [ext.to_str()])?;
            db.execute_batch("BEGIN")?;
            let names: Vec<String> = db.prepare("SELECT name FROM ext.sqlite_master WHERE type='table' AND sql LIKE 'CREATE TABLE %' AND name NOT LIKE 'sqlite\\_%' ESCAPE '\\'")?
                .query_map([], |r| r.get(0))?.collect::<rusqlite::Result<_>>()?;
            for n in names.iter().filter(|n| !SKIP.contains(&n.as_str())) {
                let (cols, to) = (columns(&db, "ext", n)?, q(&format!("bk_{n}")));
                let list = cols.iter().map(|c| q(&c.0)).collect::<Vec<_>>().join(",");
                let only = if n == "x_item" { " WHERE by='user'" } else { "" };
                db.execute_batch(&format!("{}; INSERT INTO {to}({list}) SELECT {list} FROM ext.{}{only}", create(&to, &cols), q(n)))?;
            }
            db.execute_batch("COMMIT; DETACH ext")
        };
        if let Err(e) = take() {
            // 還原前的備份不能被壞掉的外部資料擋住；平常的備份少了手動配對就不算成功
            if !matches!(kind, Kind::Before | Kind::Upgrade) {
                return Err(format!("無法備份外部資料：{e}"));
            }
            crate::log(&if kind == Kind::Upgrade { format!("升級前的備份沒有外部資料：{e}") } else { format!("還原前的備份沒有外部資料：{e}") });
            let _ = db.execute_batch("ROLLBACK");
        }
    }
    db.execute_batch("BEGIN; CREATE TABLE IF NOT EXISTS bk_meta(k TEXT PRIMARY KEY, v TEXT)").map_err(err)?;
    let meta = [("format", FORMAT.to_string()), ("app", env!("CARGO_PKG_VERSION").into()), ("created", now.to_string()), ("kind", kind.name().into())];
    let nums = counts(&db).map(|(k, n)| (k, n.to_string()));
    for (k, v) in meta.into_iter().chain(nums) {
        db.execute("INSERT OR REPLACE INTO bk_meta VALUES(?,?)", [k, &v]).map_err(err)?;
    }
    db.execute_batch("COMMIT").map_err(err)?;
    // 還原不回去的備份，現在就要知道
    if !matches!(kind, Kind::Before | Kind::Upgrade) {
        usable(&db).map_err(|_| "音樂庫的資料庫缺少必要的資料表，沒有備份".to_string())?;
    }
    if !sound(&db, "quick_check").map_err(err)? {
        return Err("備份檢查失敗，請再試一次".into());
    }
    db.close().map_err(|e| err(e.1))
}

const COUNTS: [(&str, &str); 4] = [("tracks", "SELECT COUNT(*) FROM files"), ("albums", "SELECT COUNT(*) FROM albums WHERE n>0"),
    ("likes", "SELECT COUNT(*) FROM likes"), ("plays", "SELECT COUNT(*) FROM plays")];

fn pack(from: &Path, to: &Path) -> std::io::Result<()> {
    let mut gz = GzEncoder::new(File::create(to)?, Compression::new(4));
    std::io::copy(&mut BufReader::with_capacity(1 << 18, File::open(from)?), &mut gz)?;
    gz.finish()?.sync_all()
}

/// 寫好的備份重新讀一次，解開後要和檢查過的資料庫逐位元組相同。
fn same(db: &Path, gz: &Path) -> Result<()> {
    let run = || -> std::io::Result<bool> {
        let mut a = File::open(db)?;
        let mut b = GzDecoder::new(BufReader::new(File::open(gz)?));
        let (mut x, mut y) = (vec![0; 1 << 18], vec![0; 1 << 18]);
        loop {
            let n = b.read(&mut y)?;
            if n == 0 {
                return Ok(a.read(&mut x)? == 0);
            }
            if a.read_exact(&mut x[..n]).is_err() || x[..n] != y[..n] {
                return Ok(false);
            }
        }
    };
    if run().unwrap_or(false) { Ok(()) } else { Err("備份寫入後讀回來不一樣，磁碟可能有問題".into()) }
}

/// 每天一份。不到時間、或音樂庫還是空的就不做。
pub fn daily(data: &Path) -> Result<Option<PathBuf>> {
    daily_at(data, lib::now() as i64)
}

#[doc(hidden)]
pub fn daily_at(data: &Path, now: i64) -> Result<Option<PathBuf>> {
    let _one = lock(&ONE);
    // 時鐘往回調過時會有「未來」的備份，不能因為它就一直不備份
    if list(data).iter().any(|b| b.kind == Kind::Auto && b.created <= now && now - b.created < DAY) || !live(data).exists() {
        return Ok(None);
    }
    {
        let db = open(&live(data), true, false).map_err(err)?;
        let any = "SELECT EXISTS(SELECT 1 FROM files) OR EXISTS(SELECT 1 FROM likes) OR EXISTS(SELECT 1 FROM plays)";
        if !db.query_row(any, [], |r| r.get::<_, bool>(0)).map_err(|e| format!("無法讀取音樂庫：{e}"))? {
            return Ok(None);
        }
    }
    fs::create_dir_all(own(data)).map_err(err)?;
    let made = make_at(data, &own(data), Kind::Auto, now)?;
    rotate(data, now);
    Ok(Some(made))
}

// ---------- 音樂庫的檔案不見了 ----------

/// 沒有檔案、0 位元組，或已經被當成新的打開過、還沒開始用。只是讀不到的不算。
fn blank(live: &Path) -> bool {
    match fs::metadata(live) {
        Err(e) => e.kind() == std::io::ErrorKind::NotFound,
        Ok(m) if m.len() == 0 => true,
        Ok(_) => open(live, true, false).is_ok_and(|db| {
            !db.query_row("SELECT EXISTS(SELECT 1 FROM sqlite_master)", [], |r| r.get(0)).unwrap_or(true)
                || raw(&db, "kv", LOST).is_none() && crate::welcome::first(&db).unwrap_or(false)
        }),
    }
}

/// 開啟資料庫之前呼叫：現在是空的、備份裡卻有資料，就是音樂庫的檔案不見了。回傳最近一份能用的備份。
/// 之後照常使用的話，每日備份幾週就會把舊的全部換掉，所以先把這一份改成手動的：不會被整理，退回舊版也一樣。
pub fn lost(data: &Path) -> Option<Info> {
    let _one = lock(&ONE);
    let (own, early, live) = (list(data), upgrades(data), live(data));
    if own.is_empty() && early.is_empty() || !blank(&live) {
        return None;
    }
    let good = |all: Vec<Info>| all.into_iter().find(|b| match checked(data, &b.path) {
        Ok((_, i)) => i.detail.is_some_and(|d| d.tracks + d.likes + d.plays > 0),
        // 磁碟滿了沒辦法檢查，也要先留著
        Err(e) => e.starts_with(WRITE),
    });
    // 升級前的從不刪，兩種都有時每日的那份仍然要留
    let own = good(own).map(hold);
    let found = [own, good(early)].into_iter().flatten().max_by_key(|b| b.created)?;
    // 只剩 -wal 時，SQLite 會把它當成沒用的刪掉
    if !fs::metadata(&live).is_ok_and(|m| m.len() > 0) && fs::metadata(with(&live, "-wal")).is_ok_and(|m| m.len() > 0) {
        aside(&live).inspect_err(|e| crate::log(e)).ok();
    }
    crate::log(&format!("音樂庫的檔案不見了，留著這份備份：{}", found.path.display()));
    Some(found)
}

/// 改成手動的。
fn hold(mut b: Info) -> Info {
    if matches!(b.kind, Kind::Auto | Kind::Before) {
        let to = (b.created..).map(|t| b.path.with_file_name(format!("rondo-{}-{}{EXT}", stamp(t), Kind::Manual.name()))).find(|p| fs::symlink_metadata(p).is_err());
        match to.map(|to| fs::rename(&b.path, &to).map(|()| to)) {
            Some(Ok(to)) => (b.path, b.kind) = (to, Kind::Manual),
            Some(Err(e)) => crate::log(&format!("無法保留這份備份：{e}")),
            None => {}
        }
    }
    b
}

/// 還沒決定要不要還原的：哪一份、什麼時候的。檔案不在就不必說了。
pub(crate) fn missing(db: &Connection) -> Option<(String, i64)> {
    let v = lib::kv_get(db, LOST)?;
    Some((v["path"].as_str().filter(|p| Path::new(p).is_file())?.into(), v["at"].as_i64()?))
}

/// 留最近 7 份，再加前 4 週各最新的一份。週用固定的分界；照「幾天前」分的話，每天都會換掉前一週的那份，永遠留不到更舊的。
/// 「還原前」留最近 3 份，再加一個月內最早的：連續還原好幾次時，只有第一次的那份是真正原本的資料。手動的從不刪。
fn rotate(data: &Path, now: i64) {
    discard(list(data), now);
}

fn discard(all: Vec<Info>, now: i64) {
    let of = |k: Kind, future: bool| all.iter().filter(move |b| b.kind == k && (b.created > now) == future);
    let mut keep: HashSet<&Path> = of(Kind::Before, false).take(3).chain(of(Kind::Auto, false).take(7)).map(|b| b.path.as_path()).collect();
    keep.extend(of(Kind::Before, false).take_while(|b| now - b.created < 30 * DAY).last().map(|b| b.path.as_path()));
    // 日期在未來的（時鐘調過）另外算，不占名額，也不會越積越多
    keep.extend(of(Kind::Before, true).take(3).chain(of(Kind::Auto, true).take(7)).map(|b| b.path.as_path()));
    let week = |t: i64| t.div_euclid(7 * DAY);
    keep.extend((1..=4).filter_map(|w| of(Kind::Auto, false).find(|b| week(b.created) == week(now) - w)).map(|b| b.path.as_path()));
    for b in all.iter().filter(|b| b.kind != Kind::Manual && !keep.contains(b.path.as_path())) {
        if let Err(e) = fs::remove_file(&b.path) {
            crate::log(&format!("無法刪除舊的備份：{e}"));
        }
    }
}

// ---------- 第二個位置 ----------

/// 把最新的自動備份也放一份到另一個資料夾（例如另一顆硬碟）。已經有了就不做；資料夾不在時回報錯誤，之後再試。
/// `mine` 是以前放過去的檔名：清理時只刪這些，別台電腦或使用者自己放的都不動。
pub fn mirror(data: &Path, dir: &Path, mine: &mut Vec<String>) -> Result<Option<PathBuf>> {
    mirror_with(data, dir, mine, |a, b| fs::copy(a, b).map(drop))
}

#[doc(hidden)]
pub fn mirror_with(data: &Path, dir: &Path, mine: &mut Vec<String>, put: impl FnOnce(&Path, &Path) -> std::io::Result<()>) -> Result<Option<PathBuf>> {
    let _one = lock(&ONE);
    let Some(new) = list(data).into_iter().find(|b| b.kind == Kind::Auto) else { return Ok(None) };
    if !dir.is_absolute() || !dir.is_dir() {
        return Err("找不到第二個備份位置".into());
    }
    let name = new.path.file_name().unwrap_or_default().to_string_lossy().into_owned();
    let to = dir.join(&name);
    if fs::metadata(&to).is_ok_and(|m| m.len() == new.size) {
        return Ok(None);
    }
    sweep(dir);
    let tmp = Tmp::new(dir);
    put(&new.path, &tmp.0).map_err(|e| format!("第二個位置寫入失敗：{e}"))?;
    if fs::read(&new.path).map_err(err)? != fs::read(&tmp.0).map_err(err)? {
        return Err("第二個位置寫入後讀回來不一樣，磁碟可能有問題".into());
    }
    settle(&tmp.0, &to)?;
    mine.retain(|n| *n != name);
    mine.push(name);
    let own: Vec<Info> = list_in(dir).into_iter().filter(|b| b.path.file_name().is_some_and(|n| mine.iter().any(|m| n == m.as_str()))).collect();
    discard(own, lib::now() as i64);
    mine.retain(|n| dir.join(n).exists());
    Ok(Some(to))
}

// ---------- 檢查 ----------

/// 解開到 `to`。檔頭寫的大小先過上限，再只收剛好那麼多，壓縮炸彈寫不滿磁碟。讀到底才會比對 gzip 的 CRC。
fn unpack(file: &Path, to: &Path) -> Result<()> {
    if !fs::metadata(file).is_ok_and(|m| m.is_file()) {
        return Err("找不到備份檔".into());
    }
    let mut gz = GzDecoder::new(BufReader::with_capacity(1 << 18, File::open(file).map_err(|e| format!("無法讀取備份檔：{e}"))?));
    let mut head = [0u8; 100];
    gz.read_exact(&mut head).map_err(bad)?;
    let be = |i: usize| u32::from_be_bytes([head[i], head[i + 1], head[i + 2], head[i + 3]]);
    let page = match u16::from_be_bytes([head[16], head[17]]) {
        1 => 65536,
        n => n as u64,
    };
    let size = page * be(28) as u64;
    // 18、19 是 1 代表不是 WAL 模式；24 和 92 相同時，28 的頁數才算數
    if !head.starts_with(b"SQLite format 3\0") || !page.is_power_of_two() || page < 512 || head[18..20] != [1, 1] || be(24) != be(92) || size == 0 {
        return Err(BAD.into());
    }
    if size > LIMIT {
        return Err("備份檔解開後太大，沒有還原".into());
    }
    let mut out = File::create_new(to).map_err(err)?;
    out.write_all(&head).map_err(err)?;
    let (mut left, mut buf) = (size - 100, vec![0; 1 << 18]);
    while left > 0 {
        let want = buf.len().min(left as usize);
        let n = gz.read(&mut buf[..want]).map_err(bad)?;
        if n == 0 {
            return Err(BAD.into());
        }
        out.write_all(&buf[..n]).map_err(|e| format!("{WRITE}：{e}"))?;
        left -= n as u64;
    }
    let over = gz.read(&mut [0]).map_err(bad)?;
    if over != 0 || gz.into_inner().read(&mut [0]).map_err(bad)? != 0 {
        return Err(BAD.into());
    }
    Ok(())
}

/// 目前程式會用到的寫法都要能編譯：欄位在、唯一鍵也在。
fn usable(db: &Connection) -> rusqlite::Result<()> {
    for sql in ["INSERT INTO files(path,mtime,size,tags,added) VALUES(?,?,?,?,?) ON CONFLICT(path) DO UPDATE SET mtime=excluded.mtime",
                "INSERT INTO likes(path,at) VALUES(?,?) ON CONFLICT(path) DO NOTHING", "INSERT INTO plays(path,at) VALUES(?,?)",
                "INSERT INTO kv(k,v) VALUES(?,?) ON CONFLICT(k) DO UPDATE SET v=excluded.v", "SELECT k,v FROM bk_meta"] {
        db.prepare(sql)?;
    }
    db.query_row("SELECT 1 FROM pragma_table_info('files') WHERE name='id' AND pk=1 AND upper(type)='INTEGER'", [], |_| Ok(()))?;
    if has(db, "bk_x_item")? {
        db.prepare("SELECT kind,key,state,ref,by,due FROM bk_x_item")?;
    }
    Ok(())
}

/// 程式自己的表要有現在會用到的欄位與相同的主鍵；`CREATE TABLE IF NOT EXISTS` 不會修好形狀不對的表。
fn shaped(db: &Connection, data: &Path) -> Result<()> {
    let fresh = Tmp::new(&data.join("restore"));
    let model = lib::open(&fresh.0)?;
    model.execute_batch(crate::zone::SCHEMA).map_err(err)?;
    crate::loudness::init(&model)?;
    let names: Vec<String> = model.prepare("SELECT name FROM main.sqlite_master WHERE type='table' AND name NOT LIKE 'sqlite\\_%' ESCAPE '\\'").map_err(err)?
        .query_map([], |r| r.get(0)).map_err(err)?.collect::<rusqlite::Result<_>>().map_err(err)?;
    for n in names {
        let (want, got) = (columns(&model, "main", &n).map_err(err)?, columns(db, "main", &n).map_err(bad)?);
        let same = |a: &(String, String, i64)| got.iter().any(|b| b.0.eq_ignore_ascii_case(&a.0) && b.2 == a.2);
        if !got.is_empty() && (!want.iter().all(same) || got.iter().filter(|c| c.2 > 0).count() != want.iter().filter(|c| c.2 > 0).count()) {
            return Err(BAD.into());
        }
    }
    Ok(())
}

/// 觸發程序、檢視、虛擬資料表會在一般的查詢裡執行別的東西，所以只接受和目前程式完全相同的。
fn known(data: &Path) -> HashSet<String> {
    let mut out = HashSet::new();
    let mut add = |db: &Connection| -> rusqlite::Result<()> {
        out.extend(db.prepare("SELECT sql FROM sqlite_master WHERE sql IS NOT NULL")?.query_map([], |r| r.get::<_, String>(0))?.flatten());
        Ok(())
    };
    let _ = open(&live(data), true, false).and_then(|db| add(&db));
    // 新電腦還沒有音樂庫，改和剛建立的比
    let fresh = Tmp::new(&data.join("restore"));
    let _ = lib::open(&fresh.0).map(|db| add(&db));
    out
}

fn inspect(db: &Connection, data: &Path, how: &str) -> Result<Detail> {
    let schema: Vec<(String, Option<String>)> = db.prepare("SELECT type,sql FROM sqlite_master").map_err(bad)?
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?))).map_err(bad)?.collect::<rusqlite::Result<_>>().map_err(bad)?;
    // 看 SQL 的開頭，不只看類型：類型欄可以偽造，SQLite 實際執行的是 SQL。它自己存的一定是這幾種寫法
    let plain = |t: &str, sql: &Option<String>| match (t, sql.as_deref()) {
        ("table", Some(s)) => s.starts_with("CREATE TABLE "),
        ("index", Some(s)) => s.starts_with("CREATE INDEX ") || s.starts_with("CREATE UNIQUE INDEX "),
        ("index", None) => true,
        _ => false,
    };
    let odd: Vec<_> = schema.iter().filter(|(t, sql)| !plain(t, sql)).collect();
    if !odd.is_empty() {
        let known = known(data);
        if odd.iter().any(|(_, sql)| !sql.as_ref().is_some_and(|s| known.contains(s))) {
            return Err("備份檔裡有 Rondo 不認得的程式碼，沒有還原".into());
        }
    }
    let format: i64 = raw(db, "bk_meta", "format").and_then(|v| v.parse().ok()).ok_or(BAD)?;
    if format > FORMAT || db.query_row("PRAGMA user_version", [], |r| r.get::<_, i64>(0)).map_err(bad)? > lib::VERSION {
        return Err(NEWER.into());
    }
    if format < 1 || !sound(db, how).map_err(bad)? {
        return Err(BAD.into());
    }
    usable(db).map_err(bad)?;
    shaped(db, data)?;
    Ok(detail(db))
}

/// 數量重新數，不採用檔案自己寫的。
fn detail(db: &Connection) -> Detail {
    let meta = |k: &str| raw(db, "bk_meta", k);
    let n = counts(db).map(|x| x.1);
    let app = meta("app").unwrap_or_default().chars().filter(|c| c.is_ascii_alphanumeric() || ".-+".contains(*c)).take(32).collect();
    Detail { app, created: meta("created").and_then(|v| v.parse().ok()).unwrap_or(0), tracks: n[0], albums: n[1], likes: n[2], plays: n[3],
             dropped: meta("dropped").and_then(|v| serde_json::from_str(&v).ok()).unwrap_or_default() }
}

/// 完整檢查一個不可信的檔案，不改動任何資料。
pub fn check(data: &Path, file: &Path) -> Result<Info> {
    let _one = lock(&ONE);
    checked(data, file).map(|x| x.1)
}

fn checked(data: &Path, file: &Path) -> Result<(Tmp, Info)> {
    let dir = data.join("restore");
    fs::create_dir_all(&dir).map_err(err)?;
    sweep(&dir);
    let tmp = Tmp::new(&dir);
    if !convert(data, file, &tmp.0)? {
        unpack(file, &tmp.0)?;
    }
    let (detail, kind) = {
        let db = open(&tmp.0, false, true).map_err(bad)?;
        (Detail { dropped: Vec::new(), ..inspect(&db, data, "integrity_check")? }, raw(&db, "bk_meta", "kind"))
    };
    let kind = kind.and_then(|k| Kind::from(&k)).unwrap_or(Kind::Manual);
    let size = fs::metadata(file).map_err(err)?.len();
    let kind = if early(&file.file_name().unwrap_or_default().to_string_lossy()).is_some() { Kind::Upgrade } else { kind };
    Ok((tmp, Info { path: file.into(), size, created: detail.created, kind, detail: Some(detail) }))
}

// ---------- 準備還原 ----------

/// 本機的磁碟才行。`\\伺服器\分享`、`\\?\`、`\??\` 這類一打開，Windows 就會把登入資訊送過去。
fn local(p: &str) -> bool {
    let b = p.as_bytes();
    if cfg!(windows) {
        b.len() > 2 && b[0].is_ascii_alphabetic() && b[1] == b':' && matches!(b[2], b'\\' | b'/')
    } else {
        b.first() == Some(&b'/') && !matches!(b.get(1), Some(b'/' | b'\\'))
    }
}

fn folders(v: Option<Value>) -> Vec<String> {
    v.iter().flat_map(|v| v.as_array().into_iter().flatten()).filter_map(Value::as_str).filter(|p| !p.is_empty() && !p.contains('\0')).map(normpath).collect()
}

fn set_raw(db: &Connection, k: &str, v: Option<&str>) -> rusqlite::Result<()> {
    db.execute("DELETE FROM kv WHERE k=?", [k])?;
    if let Some(v) = v {
        db.execute("INSERT INTO kv(k,v) VALUES(?,?)", [k, v])?;
    }
    Ok(())
}

/// WAL 模式的資料庫不能換頁面大小，所以讓還原的那份配合現在的。
fn fit(db: &Connection, live: &Connection) -> rusqlite::Result<()> {
    let want = page_size(live)?;
    if page_size(db)? != want {
        db.execute_batch(&format!("PRAGMA page_size={want}; VACUUM"))?;
    }
    Ok(())
}

fn highest(db: &Connection) -> i64 {
    // 每一項分開查，沒有的表就當作 0
    let saved = lib::kv_get(db, LAST_ID).and_then(|v| v.as_i64()).unwrap_or(0);
    let max = |t: &str| count(db, &format!("SELECT COALESCE(MAX(id),0) FROM {t} WHERE typeof(id)='integer' AND id<={MAX_ID}"));
    [saved, max("files"), max("lb_gone")].into_iter().filter(|n| *n <= MAX_ID).max().unwrap_or(0)
}

/// 放手機權杖的 `ph_` 表。
fn secrets(db: &Connection) -> rusqlite::Result<Vec<String>> {
    let all: Vec<String> = db.prepare("SELECT name FROM sqlite_master WHERE type='table' AND sql LIKE 'CREATE TABLE %' AND name LIKE 'ph\\_%' ESCAPE '\\'")?
        .query_map([], |r| r.get(0))?.collect::<rusqlite::Result<_>>()?;
    let mut out = Vec::new();
    for n in all {
        if columns(db, "main", &n)?.iter().any(|c| ["token", "hash", "secret"].iter().any(|w| c.0.to_lowercase().contains(w))) {
            out.push(n);
        }
    }
    Ok(out)
}

/// 手機目前的佇列與歌的代號，要和手機自己記的一致。
const PHONE: [&str; 2] = ["ph_zone", "ph_key"];

/// 不跟著還原、要以目前資料庫為準的：手機的權杖（撤銷過的不能復活）、佇列與代號，以及用過的最大編號。
fn carry(db: &Connection, now: Option<&Connection>) -> rusqlite::Result<()> {
    for k in PLACES.into_iter().chain([REMOTE, "ph_salt"]) {
        set_raw(db, k, now.and_then(|n| raw(n, "kv", k)).as_deref())?;
    }
    set_raw(db, LAST_ID, Some(&highest(db).max(now.map_or(0, highest)).to_string()))?;
    let mut names = secrets(db)?;
    names.extend(PHONE.map(String::from));
    if let Some(now) = now {
        for n in secrets(now)? {
            if !names.iter().any(|x| x.eq_ignore_ascii_case(&n)) {
                names.push(n);
            }
        }
    }
    for n in names {
        // 表和索引都照目前的重建，不只換內容：兩邊的欄位可能不同
        let made: Vec<String> = match now {
            Some(now) => now.prepare("SELECT sql FROM sqlite_master WHERE tbl_name=? COLLATE NOCASE AND sql IS NOT NULL ORDER BY type<>'table'")?
                .query_map([&n], |r| r.get(0))?.collect::<rusqlite::Result<_>>()?,
            None => Vec::new(),
        };
        let (Some(now), false) = (now, made.is_empty()) else {
            if PHONE.contains(&n.as_str()) {
                db.execute_batch(&format!("DROP TABLE IF EXISTS {n}"))?;
                continue;
            }
            db.execute_batch(&format!("DELETE FROM {}", q(&n)))?;
            continue;
        };
        db.execute_batch(&format!("DROP TABLE IF EXISTS {}; {}", q(&n), made[0]))?;
        let cols: Vec<String> = columns(now, "main", &n)?.iter().map(|c| q(&c.0)).collect();
        let list = cols.join(",");
        let mut add = db.prepare(&format!("INSERT INTO {}({list}) VALUES({})", q(&n), lib::marks(cols.len())))?;
        let mut from = now.prepare(&format!("SELECT {list} FROM {}", q(&n)))?;
        let mut rows = from.query([])?;
        while let Some(r) = rows.next()? {
            add.execute(params_from_iter((0..cols.len()).map(|i| r.get::<_, Sql>(i)).collect::<rusqlite::Result<Vec<_>>>()?))?;
        }
        // 索引與觸發程序最後才建，搬資料時不會觸發
        db.execute_batch(&made[1..].join(";"))?;
        // 自動編號也要接著，撤銷過的手機的編號不能給新的手機
        if let Ok(seq) = now.query_row("SELECT seq FROM sqlite_sequence WHERE name=? COLLATE NOCASE", [&n], |r| r.get::<_, i64>(0)) {
            db.execute("DELETE FROM sqlite_sequence WHERE name=? COLLATE NOCASE", [&n])?;
            db.execute("INSERT INTO sqlite_sequence(name,seq) SELECT name,? FROM sqlite_master WHERE type='table' AND name=? COLLATE NOCASE", (seq, &n))?;
        }
    }
    Ok(())
}

/// 清掉備份裡不能照單全收的設定，回傳音樂資料夾與沒有還原的資料夾。
fn clean(db: &Connection, now: Option<&Connection>) -> rusqlite::Result<(Vec<String>, Vec<String>)> {
    let tx = db.unchecked_transaction()?;
    carry(&tx, now)?;
    let mine = folders(now.and_then(|n| lib::kv_get(n, "folders")));
    let (keep, dropped): (Vec<_>, Vec<_>) = folders(lib::kv_get(&tx, "folders")).into_iter().partition(|p| local(p) || mine.contains(p));
    set_raw(&tx, "folders", Some(&dumps(&json!(keep))))?;
    // 檔案路徑會交給播放器打開，只收音樂資料夾裡面、寫法正規的
    let roots: Vec<String> = keep.iter().map(|r| format!("{}{MAIN_SEPARATOR}", r.trim_end_matches(MAIN_SEPARATOR))).collect();
    let out: Vec<i64> = {
        let mut stmt = tx.prepare("SELECT id,path FROM files")?;
        let mut rows = stmt.query([])?;
        let mut out = Vec::new();
        while let Some(r) = rows.next()? {
            let id: i64 = r.get(0)?;
            let ok = r.get_ref(1)?.as_str().is_ok_and(|p| !p.contains('\0') && normpath(p) == p && (1..=MAX_ID).contains(&id) && roots.iter().any(|o| p.starts_with(o)));
            if !ok {
                out.push(id);
            }
        }
        out
    };
    for id in out {
        tx.prepare_cached("DELETE FROM files WHERE id=?")?.execute([id])?;
    }
    // 索引等一下會整個重建，沒做完的記錄不必留，只有專輯怎麼搬的還要用；太大的編號會讓之後的新檔案沒有號碼可用
    for (t, cond) in [("lb_todo", "kind NOT IN ('back','read','free') OR typeof(id)<>'integer'"), ("lb_back", "1"), ("lb_gone", &format!("typeof(id)<>'integer' OR id NOT BETWEEN 1 AND {MAX_ID}"))] {
        if has(&tx, t)? {
            tx.execute(&format!("DELETE FROM {t} WHERE {cond}"), [])?;
        }
    }
    // mpv 有會寫成檔案的輸出，裝置名稱要再過一次
    let player = match lib::kv_get(&tx, "player") {
        Some(Value::Object(mut m)) => {
            if !m.get("device").and_then(Value::as_str).is_some_and(speaker) {
                m.remove("device");
            }
            m.remove("far"); // 播放機是那台電腦選的，還原後先從電腦出聲
            Some(dumps(&Value::Object(m)))
        }
        _ => None,
    };
    set_raw(&tx, "player", player.as_deref())?;
    tx.execute("INSERT OR REPLACE INTO bk_meta(k,v) VALUES('dropped',?)", [dumps(&json!(dropped))])?;
    tx.commit()?;
    Ok((keep, dropped))
}

/// 縮圖不在備份裡。已經不見的，或名稱不像縮圖的，清掉後下次掃描會重做。
pub(crate) fn covers(db: &Connection, dir: &Path) -> rusqlite::Result<()> {
    let mut lost = Vec::new();
    {
        let mut stmt = db.prepare("SELECT id,cover FROM albums WHERE cover IS NOT NULL")?;
        let mut rows = stmt.query([])?;
        while let Some(r) = rows.next()? {
            let ok = match r.get_ref(1)? {
                ValueRef::Text(c) => c.len() == 20 && c.iter().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')) && dir.join(format!("{}_s.jpg", String::from_utf8_lossy(c))).is_file(),
                _ => false,
            };
            if !ok {
                lost.push(r.get::<_, i64>(0)?);
            }
        }
    }
    let tx = db.unchecked_transaction()?;
    for id in lost {
        tx.prepare_cached("UPDATE albums SET cover=NULL,cover_sig=NULL WHERE id=?")?.execute([id])?;
    }
    tx.commit()
}

/// 檢查備份、清理成可以直接換上去的樣子，放在 `<data>/restore/pending.db`；下次啟動時由 `apply` 換上。
/// 有風險的事都在這裡做完，失敗時目前的資料完全沒動過。
pub fn prepare(data: &Path, file: &Path) -> Result<Info> {
    let _one = lock(&ONE);
    let (tmp, mut info) = checked(data, file)?;
    let now = open(&live(data), true, false).ok().filter(|db| has(db, "kv").unwrap_or(false));
    let (roots, dropped) = clean(&open(&tmp.0, true, true).map_err(bad)?, now.as_ref()).map_err(bad)?;
    {
        // 較舊的備份在這裡補上之後才有的資料表
        let mut db = lib::open(&tmp.0).map_err(bad)?;
        harden(&db).and_then(|_| db.execute_batch("PRAGMA synchronous=OFF")).map_err(bad)?;
        // 專輯、歌曲、人物都由 files 重新推導，不採用備份裡寫的
        lib::rebuild(&mut db, &roots).map_err(bad)?;
        covers(&db, &data.join("covers")).map_err(bad)?;
        set_raw(&db, RESTORED, Some(&dumps(&json!(format!("{}-{:.0}", std::process::id(), lib::now() * 1e6))))).map_err(bad)?;
        lib::kv_set(&db, TOLD, &json!(info.created)).map_err(bad)?;
        set_raw(&db, LOST, None).map_err(bad)?;
        // 內容就是從備份來的，換上去之後不必再留一份升級前的
        lib::kv_set(&db, lib::APP, &lib::mark(&db)).map_err(bad)?;
        db.query_row("PRAGMA journal_mode=DELETE", [], |_| Ok(())).map_err(bad)?;
        if let Some(now) = &now {
            fit(&db, now).map_err(err)?;
        }
        info.detail = Some(Detail { dropped, ..inspect(&db, data, "integrity_check")? });
        db.close().map_err(|e| err(e.1))?;
    }
    settle(&tmp.0, &data.join("restore").join("pending.db"))?;
    Ok(info)
}

// ---------- 套用 ----------

/// `apply` 進行到哪裡；測試用它模擬在任何一步失敗。
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Step {
    Check,
    Before,
    /// 還剩幾頁
    Copy(i32),
    Copied,
    External,
    Clean,
}

type At<'a> = &'a mut dyn FnMut(Step) -> Result<()>;

/// 程式啟動時、開啟資料庫之前呼叫。沒有要還原的就立刻返回。
/// 回傳錯誤時，目前的資料和呼叫之前一樣，待還原的檔案已移除，程式可以照常啟動。
pub fn apply(data: &Path) -> Result<Option<Restored>> {
    apply_with(data, &mut |_| Ok(()))
}

#[doc(hidden)]
pub fn apply_with(data: &Path, at: At) -> Result<Option<Restored>> {
    let _one = lock(&ONE);
    let pending = data.join("restore").join("pending.db");
    let mut before = None;
    if pending.exists() {
        let r = swap(data, &pending, at).map_err(|e| if full(&pending) { "磁碟空間不足，沒有還原；清出空間後再還原一次".into() } else { e });
        // 失敗的也移除，不然每次啟動都會再失敗一次；目前沒有資料庫時它可能是唯一完整的一份，留著下次再試
        if r.is_ok() || live(data).exists() {
            wipe(&pending);
            if pending.exists() {
                crate::log("無法刪除待還原的檔案");
            }
        }
        before = r?;
    }
    finish(data, before, at)
}

/// 失敗之後看是不是磁碟滿了：再寫一份這麼大的看看。
fn full(pending: &Path) -> bool {
    let (Some(dir), Ok(m)) = (pending.parent(), fs::metadata(pending)) else { return false };
    let tmp = Tmp::new(dir);
    let run = || -> std::io::Result<()> {
        let (mut f, block) = (File::create(&tmp.0)?, vec![0; 1 << 18]);
        for _ in 0..=m.len() / block.len() as u64 {
            f.write_all(&block)?;
        }
        f.sync_all()
    };
    run().is_err_and(|e| e.kind() == std::io::ErrorKind::StorageFull)
}

enum Health {
    Good(Connection),
    Empty,
    Bad,
}

fn health(path: &Path) -> Result<Health> {
    if !path.exists() {
        return Ok(Health::Empty);
    }
    let run = || -> rusqlite::Result<Health> {
        let db = open(path, true, false)?;
        if !sound(&db, "quick_check")? {
            return Ok(Health::Bad);
        }
        let any = db.query_row("SELECT EXISTS(SELECT 1 FROM sqlite_master)", [], |r| r.get(0))?;
        Ok(if any { Health::Good(db) } else { Health::Empty })
    };
    // 被鎖住、讀取失敗都不算損壞，不能因此把好的資料搬走
    run().or_else(|e| match e.sqlite_error_code() {
        Some(ErrorCode::NotADatabase | ErrorCode::DatabaseCorrupt) => Ok(Health::Bad),
        _ => Err(format!("無法讀取目前的資料庫，沒有還原：{e}")),
    })
}

const PARTS: [&str; 3] = ["", "-wal", "-shm"];

/// 損壞的資料庫搬到旁邊留著，不刪除。
fn aside(db: &Path) -> Result<PathBuf> {
    let to = spare(db);
    shift(db, &to)?;
    Ok(to)
}

/// 還沒有人用的 `.bad-時間`。
fn spare(db: &Path) -> PathBuf {
    let mut t = lib::now() as i64;
    loop {
        let to = with(db, &format!(".bad-{t}"));
        if !PARTS.iter().any(|p| with(&to, p).exists()) {
            return to;
        }
        t += 1;
    }
}

/// 三個檔案一起改名；中途失敗就改回去。
fn shift(from: &Path, to: &Path) -> Result<()> {
    for (i, p) in PARTS.iter().enumerate() {
        if with(from, p).exists() {
            if let Err(e) = fs::rename(with(from, p), with(to, p)) {
                for p in &PARTS[..i] {
                    let _ = fs::rename(with(to, p), with(from, p));
                }
                return Err(format!("無法移開損壞的資料庫：{e}"));
            }
        }
    }
    Ok(())
}

/// 把待還原的內容換上去，回傳還原前的資料放在哪裡。
fn swap(data: &Path, pending: &Path, at: At) -> Result<Option<PathBuf>> {
    let live = live(data);
    at(Step::Check)?;
    let from = open(pending, true, true).map_err(bad)?;
    inspect(&from, data, "quick_check").map_err(|_| "待還原的資料已損壞，沒有還原".to_string())?;
    // 0.7 以前準備好、升級後才換上的，也要說
    if raw(&from, "kv", TOLD).is_none() {
        lib::kv_set(&from, TOLD, &json!(detail(&from).created)).map_err(err)?;
    }
    let before = match health(&live)? {
        Health::Good(now) => {
            let id = raw(&from, "kv", RESTORED);
            if id.is_some() && id == raw(&now, "kv", RESTORED) {
                return Ok(None); // 上次已經換好，只差刪掉檔案
            }
            // 準備好之後、重新啟動之前撤銷的手機與新加入的歌也要算
            if has(&now, "kv").map_err(err)? {
                let tx = from.unchecked_transaction().map_err(err)?;
                carry(&tx, Some(&now)).and_then(|_| tx.commit()).map_err(err)?;
            }
            fit(&from, &now).map_err(err)?;
            drop(now);
            at(Step::Before)?;
            fs::create_dir_all(own(data)).map_err(err)?;
            make_at(data, &own(data), Kind::Before, lib::now() as i64).map_err(|e| format!("還原前的備份失敗，沒有還原：{e}"))?
        }
        state => {
            let bad = matches!(state, Health::Bad);
            if bad {
                at(Step::Before)?;
            }
            drop(from);
            // 空的也搬開；只剩 -wal 時免得被當成新資料庫的一部分
            let moved = if PARTS.iter().any(|p| with(&live, p).exists()) { Some(aside(&live)?) } else { None };
            // 待還原的已經完整寫進磁碟，直接改名就好：不必再占一份空間，也沒有做到一半的樣子
            if let Err(e) = at(Step::Copy(1)).and_then(|_| fs::rename(pending, &live).map_err(err)) {
                if let Some(m) = moved {
                    shift(&m, &live)?;
                }
                return Err(format!("還原失敗，資料沒有變動：{e}"));
            }
            at(Step::Copied)?;
            rotate(data, lib::now() as i64);
            return Ok(moved.filter(|_| bad));
        }
    };
    let run = |at: At| -> Result<()> {
        let mut to = Connection::open(&live).map_err(err)?;
        to.busy_timeout(Duration::from_secs(30)).map_err(err)?;
        to.execute_batch("PRAGMA synchronous=FULL").map_err(err)?;
        // 整個複製是目的地的一筆交易：中途失敗、當掉、斷電，都會回到原來的內容
        copy(&from, &mut to, |left| at(Step::Copy(left)))
    };
    run(at).map_err(|e| format!("還原失敗，資料沒有變動：{e}"))?;
    drop(from);
    at(Step::Copied)?;
    rotate(data, lib::now() as i64);
    Ok(Some(before))
}

/// 音樂庫裡還有 `bk_` 表，代表外部資料還沒換完。每一步都能重做，所以中斷幾次都沒關係。
fn finish(data: &Path, before: Option<PathBuf>, at: At) -> Result<Option<Restored>> {
    let live = live(data);
    // 平常啟動時資料庫有問題，照原本的流程處理，不由這裡回報
    let Some(db) = open(&live, true, false).ok().filter(|db| has(db, "bk_meta").unwrap_or(false)) else { return Ok(None) };
    at(Step::External)?;
    let detail = detail(&db);
    // 開一次讓它建好資料表，檔案壞掉時也由它換新的
    let done = Store::open(&live).map(drop).map_err(|e| (e, true)).and_then(|_| external(&db, &live).map_err(|e| {
        let wait = matches!(e.sqlite_error_code(), Some(ErrorCode::DatabaseBusy | ErrorCode::DatabaseLocked | ErrorCode::ReadOnly | ErrorCode::DiskFull | ErrorCode::CannotOpen | ErrorCode::SystemIoFailure));
        (err(e), wait)
    }));
    at(Step::Clean)?;
    let mut again = false;
    if let Err((e, wait)) = &done {
        crate::log(&format!("外部資料還沒還原：{e}"));
        again = *wait;
    }
    if !again {
        let names: Vec<String> = bk(&db).map_err(err)?;
        let sql: String = names.iter().map(|n| format!("DROP TABLE {};", q(n))).collect();
        db.execute_batch(&format!("BEGIN; {sql} COMMIT")).map_err(err)?;
    }
    Ok(Some(Restored { detail, before, external: done.is_ok() }))
}

fn bk(db: &Connection) -> rusqlite::Result<Vec<String>> {
    db.prepare("SELECT name FROM main.sqlite_master WHERE type='table' AND name LIKE 'bk\\_%' ESCAPE '\\'")?.query_map([], |r| r.get(0))?.collect()
}

/// 外部資料庫裡備份過的部分整個換掉；自動抓的留著，那只是快取。
fn external(db: &Connection, live: &Path) -> rusqlite::Result<()> {
    db.execute("ATTACH ? AS ext", [path_for(live).to_str()])?;
    let run = || -> rusqlite::Result<()> {
        let tx = db.unchecked_transaction()?;
        for n in bk(&tx)? {
            // 表名不分大小寫，要用同一種寫法比，不然能繞過下面的條件
            let to = n[3..].to_lowercase();
            if to == "meta" || to.starts_with("sqlite_") || SKIP.contains(&to.as_str()) {
                continue;
            }
            let (from, dest) = (format!("main.{}", q(&n)), format!("ext.{}", q(&to)));
            let have = columns(&tx, "main", &n)?;
            let mut want = columns(&tx, "ext", &to)?;
            if want.is_empty() {
                if !to.starts_with("x_") {
                    continue;
                }
                tx.execute_batch(&create(&dest, &have))?;
                want = have.clone();
            }
            let both: Vec<&str> = have.iter().map(|c| c.0.as_str()).filter(|c| want.iter().any(|w| w.0 == *c)).collect();
            let list = both.iter().map(|c| q(c)).collect::<Vec<_>>().join(",");
            if to != "x_item" {
                // 舊版的備份沒有 Bangumi（0.8 以前）與作詞、作曲、編曲（0.9 以前）的開關，照使用者現在的
                let keep = if to == "x_meta" { " WHERE k NOT IN ('bangumi','credits')" } else { "" };
                tx.execute_batch(&format!("DELETE FROM {dest}{keep}; INSERT OR REPLACE INTO {dest}({list}) SELECT {list} FROM {from}"))?;
                continue;
            }
            // 選的不一樣的專輯，原本抓來的封面和人物線索就不能用了
            let pick = |t: &str| format!("SELECT key,ref,state FROM {t} WHERE kind='album' AND by='user'");
            let (a, b) = (pick(&from), pick(&dest));
            let changed = format!("SELECT key FROM (SELECT * FROM ({a} EXCEPT {b}) UNION ALL SELECT * FROM ({b} EXCEPT {a}))");
            tx.execute_batch(&format!("DELETE FROM ext.x_item WHERE kind='art' AND key IN ({changed}); DELETE FROM ext.x_art WHERE key IN ({changed}); DELETE FROM ext.x_hint WHERE src IN ({changed});"))?;
            // 和現在不同的排進去更新一次，封面與照片才會補回來
            let vals = both.iter().map(|c| if *c == "due" {
                format!("COALESCE((SELECT e.due FROM {dest} e WHERE e.kind=b.kind AND e.key=b.key AND e.by='user' AND e.ref IS b.ref AND e.state IS b.state), CASE WHEN b.state='ok' THEN 1 ELSE b.due END)")
            } else { format!("b.{}", q(c)) }).collect::<Vec<_>>().join(",");
            tx.execute_batch(&format!("INSERT OR REPLACE INTO {dest}({list}) SELECT {vals} FROM {from} b WHERE b.by='user';
                DELETE FROM {dest} WHERE by='user' AND NOT EXISTS(SELECT 1 FROM {from} b WHERE b.kind=x_item.kind AND b.key=x_item.key AND b.by='user')"))?;
        }
        tx.commit()
    };
    let r = run();
    let _ = db.execute_batch("DETACH ext");
    r
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dates() {
        for (t, s) in [(0, "19700101-000000"), (951_782_399, "20000228-235959"), (951_782_400, "20000229-000000"), (1_798_050_645, "20261223-183045"), (4_102_444_800, "21000101-000000")] {
            assert_eq!(stamp(t), s);
            assert_eq!(parse(&format!("rondo-{s}-auto{EXT}")), Some((t, Kind::Auto)));
        }
        for bad in ["rondo-20260230-000000-auto.rondo-backup", "rondo-20260101-250000-auto.rondo-backup", "rondo-20260101-000000-x.rondo-backup", "rondo-+0260101-000000-auto.rondo-backup",
                    "rondo-20260101-000000-auto.rondo-backup.tmp", "library-3-1.db", "rondo-二〇二六年一月一日-auto.rondo-backup"] {
            assert_eq!(parse(bad), None, "{bad}");
        }
    }

    #[test]
    fn network_folders() {
        for p in [r"\\server\share", "//server/share", r"\/server\share", r"\\?\UNC\server\share", r"\\.\pipe\x", r"\??\UNC\server\share", "音樂", "C:音樂", ""] {
            assert!(!local(p), "{p}");
        }
        assert!(local(if cfg!(windows) { r"D:\SONGS" } else { "/音樂" }));
    }
}
