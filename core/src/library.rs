//! 音樂庫：掃描資料夾、建立專輯與人物索引、查詢。
//!
//! files 存每個檔案的原始 tag；albums / tracks / people / credits 全由 files 推導，
//! 所以改進人名解析後只要重建索引，不必重讀音檔。格式與 Python 版共用，不可單方面更改。
use crate::{discs, edit};
pub use crate::index::rebuild;
use crate::renamed::{self, Renamed};
pub use crate::text::dumps;
use regex::Regex;
use rusqlite::types::{Value as Sql, ValueRef};
use rusqlite::{params, params_from_iter, Connection, OptionalExtension};
use serde_json::{json, Map, Value};
use std::collections::hash_map::Entry;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf, MAIN_SEPARATOR};
use std::sync::LazyLock;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

pub type Result<T> = std::result::Result<T, String>;

const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS files(id INTEGER PRIMARY KEY, path TEXT UNIQUE, mtime REAL, size INT, tags TEXT, added REAL);
CREATE TABLE IF NOT EXISTS albums(id INTEGER PRIMARY KEY, key TEXT UNIQUE, title TEXT, artist TEXT, year INT, label TEXT,
  catalog TEXT, folder TEXT, cover TEXT, cover_sig TEXT, added REAL, n INT DEFAULT 0, dur REAL, norm TEXT);
CREATE TABLE IF NOT EXISTS tracks(id INTEGER PRIMARY KEY, album_id INT, title TEXT, artist TEXT, disc INT, no INT, dur REAL,
  rate INT, bits INT, ext TEXT, path TEXT, added REAL, norm TEXT);
CREATE TABLE IF NOT EXISTS people(id INTEGER PRIMARY KEY, key TEXT UNIQUE, name TEXT, is_char INT DEFAULT 0, n INT DEFAULT 0, norm TEXT);
CREATE TABLE IF NOT EXISTS credits(track_id INT, person_id INT, role TEXT, char_id INT, pos INT);
CREATE TABLE IF NOT EXISTS album_artists(album_id INT, person_id INT, char_id INT, pos INT);
CREATE INDEX IF NOT EXISTS t_album ON tracks(album_id);
CREATE INDEX IF NOT EXISTS c_track ON credits(track_id);
DROP INDEX IF EXISTS c_person;
CREATE INDEX IF NOT EXISTS c_who ON credits(person_id, role, track_id);
CREATE INDEX IF NOT EXISTS c_char ON credits(char_id);
CREATE INDEX IF NOT EXISTS aa_album ON album_artists(album_id);
CREATE INDEX IF NOT EXISTS aa_person ON album_artists(person_id);
CREATE TABLE IF NOT EXISTS likes(path TEXT PRIMARY KEY, at REAL);
CREATE TABLE IF NOT EXISTS plays(path TEXT, at REAL);
CREATE INDEX IF NOT EXISTS p_path ON plays(path);
CREATE TABLE IF NOT EXISTS taste(path TEXT PRIMARY KEY, v INT, at REAL);
CREATE TABLE IF NOT EXISTS kv(k TEXT PRIMARY KEY, v TEXT);
";
/// 0.5.0 起音樂庫自己用的表。`lb_gone` 是不見了的檔案（回來時接回原本的編號、加入時間與專輯），
/// `lb_spell` 是每張專輯裡每個人用過的寫法，`lb_rekey` 是還沒套用到外部資料的專輯新舊鍵。
/// `lb_todo` 是改了 `files` 或更正、但索引還沒重做的（`file`、`album`），以及還沒和舊檔案比對過的新檔案（`new`）；
/// 重做時要知道的也在這裡：復原時把幾首放回原處的專輯（`back`）、補讀過標籤的專輯（`read`）、已經復原的更正（`free`）。
/// 掃描到一半關掉程式，下次從這裡接著做。`lb_back` 是接回來的檔案以前在哪張專輯，`lb_moved` 是分批搬家的專輯已經搬了幾首。
/// `lb_cue` 是資料夾裡的整軌怎麼分成歌（見 `cue.rs`）；`sig` 沒變就不必再讀檔。
const EXTRA: &str = "
CREATE TABLE IF NOT EXISTS lb_gone(id INTEGER PRIMARY KEY, path TEXT UNIQUE, mtime REAL, size INT, tags TEXT, added REAL, album TEXT, at REAL);
CREATE INDEX IF NOT EXISTS lb_gone_size ON lb_gone(size);
CREATE INDEX IF NOT EXISTS lb_size ON files(size);
CREATE TABLE IF NOT EXISTS lb_spell(person_id INT, album_id INT, name TEXT, own INT, n INT, at INT, PRIMARY KEY(person_id,album_id,name)) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS lb_spell_album ON lb_spell(album_id);
CREATE TABLE IF NOT EXISTS lb_rekey(old TEXT, new TEXT);
CREATE TABLE IF NOT EXISTS lb_todo(kind TEXT, id INTEGER, PRIMARY KEY(kind,id)) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS lb_back(id INTEGER PRIMARY KEY, key TEXT);
CREATE TABLE IF NOT EXISTS lb_cue(folder TEXT PRIMARY KEY, sig TEXT, val TEXT) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS lb_moved(old TEXT, new TEXT, n INT, PRIMARY KEY(old,new)) WITHOUT ROWID;
";
pub const ROLES: [&str; 4] = ["artist", "composer", "lyricist", "arranger"];

fn err(e: impl std::fmt::Display) -> String {
    e.to_string()
}

pub fn now() -> f64 {
    SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_secs_f64()
}

/// 音樂庫，加上附加的外部資料。
pub fn connect(path: &Path) -> Result<Connection> {
    let db = open(path)?;
    crate::ext::store::attach(&db, path)?;
    Ok(db)
}

/// 資料庫版本，用來判斷要不要先備份，以及拒絕比自己新的。各功能只加新表，合併時才統一加一次。
/// 2、3 是 0.3、0.4；4 是 0.5，5 是 0.6，6 是 0.7。
pub const VERSION: i64 = 6;

/// 上次是哪一版程式開的（kv，內容見 `mark`）。資料版本不變的更新也會重新整理資料，一樣要先留一份。
pub(crate) const APP: &str = "lb_app";

/// 這一版開過的記號。人名還沒照這一版重新整理完時，連同現在的規則一起記：做到一半關掉不算換了一次，中間退回舊版用過才算（舊版會把 `names` 改回它自己的）。
pub(crate) fn mark(db: &Connection) -> Value {
    let app = json!(env!("CARGO_PKG_VERSION"));
    if outdated(db) { json!([app, kv_get(db, "names")]) } else { app }
}

/// 新版第一次開啟舊資料之前，先把兩個資料庫各留一份完整的備份，回傳音樂庫的那份。
pub fn upgrade(path: &Path) -> Result<Option<PathBuf>> {
    // 0 位元組的等於沒有
    if !std::fs::metadata(path).is_ok_and(|m| m.len() > 0) {
        return Ok(None);
    }
    let src = Connection::open(path).map_err(err)?;
    src.busy_timeout(Duration::from_secs(30)).map_err(err)?;
    let old: i64 = src.query_row("PRAGMA user_version", [], |r| r.get(0)).map_err(err)?;
    let mark = mark(&src);
    if old > VERSION || old == VERSION && kv_get(&src, APP).as_ref() == Some(&mark) {
        return Ok(None);
    }
    let dir = path.with_file_name("backups");
    fs::create_dir_all(&dir).map_err(err)?;
    let at = format!("{old}-{:.0}.db", now());
    let part = |name: &str| dir.join(format!("{name}.tmp"));
    // 兩份都寫好才改成正式的名稱：不管停在哪一步，都只會留下固定名稱的暫存檔，不會每次啟動多一份
    copy(&src, &part("library"))?;
    // 手動配對、不要的資料都在這裡。壞掉的稍後會換新的；沒有備份到也不能擋住音樂庫，等到下次就已經是改過的了
    let ext = crate::ext::store::path_for(path);
    if ext.exists() {
        match Connection::open(&ext).map_err(err).and_then(|db| copy(&db, &part("external"))) {
            Ok(()) => fs::rename(part("external"), dir.join(format!("external-{at}"))).map_err(err)?,
            Err(e) => crate::log(&format!("升級前沒有備份到外部資料：{e}")),
        }
    }
    let to = dir.join(format!("library-{at}"));
    fs::rename(part("library"), &to).map_err(err)?;
    src.execute_batch(&format!("CREATE TABLE IF NOT EXISTS kv(k TEXT PRIMARY KEY, v TEXT); PRAGMA user_version={VERSION}")).map_err(err)?;
    kv_set(&src, APP, &mark)?;
    Ok(Some(to))
}

/// 完整複製成一個檔案。上次沒做完的先清掉；失敗時馬上刪，不能把磁碟占滿。
fn copy(src: &Connection, to: &Path) -> Result<()> {
    let clean = || [to, &to.with_extension("tmp-journal")].into_iter().for_each(|p| drop(fs::remove_file(p)));
    clean();
    let run = || -> rusqlite::Result<()> {
        let mut dst = Connection::open(to)?;
        rusqlite::backup::Backup::new(src, &mut dst)?.run_to_completion(5000, Duration::from_millis(10), None)?;
        dst.query_row("PRAGMA journal_mode=DELETE", [], |_| Ok(())) // 備份只有一個檔案
    };
    // 確實寫進磁碟才算數：之後就要改寫原本的資料了
    run().map_err(err).and_then(|()| fs::OpenOptions::new().write(true).open(to).and_then(|f| f.sync_all()).map_err(err)).inspect_err(|_| clean())
}

/// 只開音樂庫本身：掃描與寫入用，不會鎖住外部資料。
pub fn open(path: &Path) -> Result<Connection> {
    let db = Connection::open(path).map_err(err)?;
    db.busy_timeout(Duration::from_secs(30)).map_err(err)?;
    let made: i64 = db.query_row("PRAGMA user_version", [], |r| r.get(0)).map_err(err)?;
    if made > VERSION {
        // 舊程式不認得新的內容，寫下去會弄壞
        return Err("這份資料是較新版的 Rondo 建立的，請更新 Rondo 後再開啟".into());
    }
    let fresh: bool = db.query_row("SELECT NOT EXISTS(SELECT 1 FROM sqlite_master)", [], |r| r.get(0)).map_err(err)?;
    db.set_prepared_statement_cache_capacity(64);
    db.query_row("PRAGMA journal_mode=WAL", [], |_| Ok(())).map_err(err)?;
    db.execute_batch("PRAGMA synchronous=NORMAL").map_err(err)?;
    for part in [SCHEMA, EXTRA, edit::SCHEMA, crate::undo::SCHEMA, crate::editions::SCHEMA, discs::SCHEMA, crate::mute::SCHEMA, crate::tidy::SCHEMA, crate::playlist::SCHEMA, crate::brought::SCHEMA, crate::romaji::SCHEMA, crate::queue::SCHEMA, crate::update::SCHEMA] {
        db.execute_batch(part).map_err(err)?;
    }
    if fresh {
        db.execute_batch(&format!("PRAGMA user_version={VERSION}")).map_err(err)?;
        kv_set(&db, APP, &mark(&db))?;
    }
    Ok(db)
}

pub fn kv_get(db: &Connection, k: &str) -> Option<Value> {
    let v: String = db.query_row("SELECT v FROM kv WHERE k=?", [k], |r| r.get(0)).optional().ok()??;
    serde_json::from_str(&v).ok()
}

pub fn kv_set(db: &Connection, k: &str, v: &Value) -> Result<()> {
    db.execute("INSERT INTO kv VALUES(?,?) ON CONFLICT(k) DO UPDATE SET v=excluded.v", params![k, dumps(v)]).map_err(err)?;
    Ok(())
}

// ---------- 路徑 ----------

/// 同 `os.path.normpath`：路徑是資料庫的鍵，寫法必須與 Python 版一致。
pub fn normpath(p: &str) -> String {
    let win = cfg!(windows);
    let p = if win { p.replace('/', "\\") } else { p.to_string() };
    let sep = MAIN_SEPARATOR;
    let mut root = String::new();
    let mut rest = p.as_str();
    if win && p.starts_with(r"\\") {
        // \\伺服器\分享\ 整段都是根目錄
        let mut cuts = p[2..].match_indices('\\').map(|x| x.0 + 2);
        let end = cuts.nth(1).unwrap_or(p.len());
        root = p[..end].to_string();
        rest = &p[end..];
    } else if win && p.as_bytes().get(1) == Some(&b':') {
        root = p[..2].to_string();
        rest = &p[2..];
    }
    let absolute = rest.starts_with(sep);
    if absolute {
        root.push(sep);
    }
    let mut parts: Vec<&str> = Vec::new();
    for x in rest.split(sep).filter(|x| !x.is_empty() && *x != ".") {
        if x == ".." && parts.last().is_some_and(|l| *l != "..") {
            parts.pop();
        } else if x != ".." || !absolute {
            parts.push(x);
        }
    }
    let out = root + &parts.join(&sep.to_string());
    if out.is_empty() { ".".into() } else { out }
}

/// 給標準函式庫以外的程式用的寫法。Windows 平常只收 260 個字以內的路徑（含結尾的 0），再長要加上 `\\?\`。
/// 標準函式庫自己會加；mpv 和直接呼叫的系統函式不會。
pub(crate) fn long(p: &str) -> String {
    if cfg!(windows) && p.encode_utf16().count() > 259 { verbatim(p) } else { p.into() }
}

/// 交給 mpv 播的檔案。SACD 的 ISO 由 Rondo 讀好再給，見 `sacd`。
pub(crate) fn playable(p: &str) -> String {
    crate::sacd::url(p).unwrap_or_else(|| long(p))
}

fn verbatim(p: &str) -> String {
    match p.strip_prefix(r"\\") {
        Some(r) if r.starts_with(['?', '.']) => p.into(),
        Some(r) => format!(r"\\?\UNC\{r}"),
        None => format!(r"\\?\{p}"),
    }
}

/// 改成磁碟上實際的大小寫。Windows 和 Mac 不分大小寫，但路徑是資料庫的鍵；使用者換一種打法，不能變成另一個資料夾。
/// 不用 `canonicalize`：它會把連接點與網路磁碟機換成另一條路徑。查不到的部分維持原樣。
pub fn spelled(p: &str) -> String {
    if MAIN_SEPARATOR != '\\' && !cfg!(target_os = "macos") {
        return p.into();
    }
    use unicode_normalization::UnicodeNormalization;
    // Mac 也不分「が」是一個字還是「か」加濁點
    let fold = |s: &str| if cfg!(target_os = "macos") { s.nfc().collect::<String>().to_lowercase() } else { s.to_lowercase() };
    let path = Path::new(p);
    let (Some(up), Some(name)) = (path.parent(), path.file_name()) else {
        return if p.as_bytes().get(1) == Some(&b':') { p[..1].to_uppercase() + &p[1..] } else { p.into() };
    };
    let up = PathBuf::from(spelled(&up.to_string_lossy()));
    let low = fold(&name.to_string_lossy());
    let names: Vec<_> = fs::read_dir(&up).into_iter().flatten().flatten().map(|e| e.file_name()).filter(|n| fold(&n.to_string_lossy()) == low).collect();
    // 開了區分大小寫的資料夾裡可能有兩個，那時照使用者打的
    let real = if names.iter().any(|n| n == name) { name.to_owned() } else { names.into_iter().next().unwrap_or_else(|| name.to_owned()) };
    up.join(real).to_string_lossy().into_owned()
}

pub(crate) fn mtime(m: &fs::Metadata) -> f64 {
    let t = m.modified().unwrap_or(UNIX_EPOCH);
    match t.duration_since(UNIX_EPOCH) {
        Ok(d) => d.as_secs() as f64 + 1e-9 * d.subsec_nanos() as f64,
        Err(e) => -e.duration().as_secs_f64(),
    }
}

/// Windows 的連接點（掛載成資料夾的磁碟）要跟進去；符號連結與指回上層的連接點不跟，免得繞圈。
#[cfg(windows)]
pub(crate) fn junction(path: &Path, kind: fs::FileType) -> bool {
    use std::os::windows::fs::FileTypeExt;
    use windows_sys::Win32::Storage::FileSystem::{FindClose, FindFirstFileW, WIN32_FIND_DATAW};
    const MOUNT_POINT: u32 = 0xA000_0003;
    if !kind.is_symlink_dir() {
        return false;
    }
    let wide: Vec<u16> = long(&path.to_string_lossy()).encode_utf16().chain([0]).collect();
    // SAFETY: 路徑以 0 結尾；代號有效時才關閉
    let tag = unsafe {
        let mut d: WIN32_FIND_DATAW = std::mem::zeroed();
        let h = FindFirstFileW(wide.as_ptr(), &mut d);
        if h.is_null() || h as isize == -1 {
            return false;
        }
        FindClose(h);
        d.dwReserved0
    };
    let real = |p: &Path| fs::canonicalize(p).ok();
    tag == MOUNT_POINT && real(path).is_some_and(|to| !path.parent().and_then(real).is_some_and(|up| up.starts_with(to)))
}

#[cfg(not(windows))]
pub(crate) fn junction(_: &Path, _: fs::FileType) -> bool {
    false
}

/// `p` 就是 `dir`，或在它底下。
pub(crate) fn within(p: &str, dir: &str) -> bool {
    p.strip_prefix(dir.trim_end_matches(MAIN_SEPARATOR)).is_some_and(|r| r.is_empty() || r.starts_with(MAIN_SEPARATOR))
}

// ---------- 掃描 ----------

/// 不是一個階段，而是通知：到目前為止讀到的歌已經可以播。
pub const READY: &str = "ready";
pub type Progress<'a> = &'a (dyn Fn(&'static str, usize, usize) + Sync);

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Summary {
    pub added: usize,
    pub removed: usize,
    pub errors: usize,
    pub total: usize,
    /// 讀不到的資料夾；裡面原有的歌都保留
    pub lost: usize,
    pub moved: usize,
    /// 一次少太多，先留著等使用者確認的
    pub held: usize,
    /// `held` 裡的幾首（檔案的路徑）
    pub waiting: Vec<String>,
    /// 重做了幾張封面
    pub covers: usize,
    /// 這次沒能看清楚、晚點要再看的路徑
    pub unsure: Vec<String>,
    /// 掛載成資料夾的磁碟
    pub mounts: Vec<String>,
    /// 先複製、後刪除時，留下的那份改用原本的編號：從哪個變成哪個
    pub ids: HashMap<i64, i64>,
    /// 索引有重做（可能是上次沒做完的）
    pub redone: bool,
}

impl Summary {
    pub fn json(&self) -> Value {
        let mut v = json!({"added": self.added, "removed": self.removed, "errors": self.errors, "total": self.total, "lost": self.lost});
        for (k, n) in [("moved", self.moved), ("held", self.held)] {
            if n > 0 {
                v[k] = json!(n);
            }
        }
        v
    }

    pub fn changed(&self) -> bool {
        self.redone || self.added + self.removed + self.moved + self.covers > 0
    }
}

pub fn scan(db_path: &Path, cache: &Path, roots: &[String], progress: Progress, workers: Option<usize>) -> Result<Summary> {
    crate::sync::scan(db_path, cache, roots, &crate::sync::Options { progress, workers, rebuild: true, ..Default::default() })
}

/// 舊資料可能含有 Python 才寫得出來的 Infinity、NaN；換成很大的數字（之後由 `sane` 濾掉）再讀，讀不懂就當作沒有 tag。
pub(crate) fn load_tags(text: &str) -> Map<String, Value> {
    if let Ok(Value::Object(m)) = serde_json::from_str(text) {
        return m;
    }
    static ODD: LazyLock<Regex> = LazyLock::new(|| Regex::new(r#""(?:[^"\\]|\\.)*"|-?Infinity|NaN"#).expect("內建的規則"));
    let fixed = ODD.replace_all(text, |c: &regex::Captures| if c[0].starts_with('"') { c[0].to_string() } else { "1e300".into() });
    match serde_json::from_str(&fixed) {
        Ok(Value::Object(m)) => m,
        _ => Map::new(),
    }
}

/// 用過的最大曲目編號（kv）。
pub(crate) const LAST_ID: &str = "lb_last_id";

/// 網頁的數字超過這裡就不準了。
pub(crate) const MAX_ID: i64 = 1 << 53;

/// 目前用到幾號。編號一旦給過就不再給別的檔案，佇列、電台、手機記住的編號才不會變成別的歌。
/// Python 版與舊版不記這個值，所以和資料表裡的比較大的為準。
pub(crate) fn last_id(db: &Connection) -> Result<i64> {
    let seen: i64 = db.query_row("SELECT MAX(COALESCE((SELECT MAX(id) FROM files),0),COALESCE((SELECT MAX(id) FROM lb_gone),0))", [], |r| r.get(0)).map_err(err)?;
    Ok(seen.max(kv_get(db, LAST_ID).and_then(|v| v.as_i64()).unwrap_or(0)).min(MAX_ID))
}

/// 0.11 以前修復損壞的資料庫時，可能留下路徑是空的、一串 0 的資料列，之後每次掃描與重建索引都失敗。那不是歌，拿掉。
pub(crate) fn heal(db: &Connection) -> Result<()> {
    for t in ["files", "lb_gone"] {
        let n = db.execute(&format!("DELETE FROM {t} WHERE id IN (SELECT id FROM {t} WHERE path IS NULL OR typeof(path)<>'text' OR path='' OR instr(CAST(path AS BLOB),x'00')>0)"), []).map_err(err)?;
        if n > 0 {
            crate::log(&format!("拿掉讀不懂的資料列：{t} {n}"));
        }
    }
    Ok(())
}

/// 人名拆法的版本。改了拆法就加一，開啟時會重建一次索引。
const NAMES: i64 = 5;

/// 每個人（含角色）有哪些歌。
fn whose(db: &Connection) -> rusqlite::Result<HashMap<String, Vec<i64>>> {
    let mut out: HashMap<String, Vec<i64>> = HashMap::new();
    let mut q = db.prepare("SELECT p.key,c.t FROM (SELECT person_id p,track_id t FROM credits UNION SELECT char_id,track_id FROM credits WHERE char_id IS NOT NULL) c JOIN people p ON p.id=c.p ORDER BY c.t")?;
    let mut rows = q.query([])?;
    while let Some(r) = rows.next()? {
        out.entry(r.get(0)?).or_default().push(r.get(1)?);
    }
    Ok(out)
}

pub fn outdated(db: &Connection) -> bool {
    kv_get(db, "names").and_then(|v| v.as_i64()) != Some(NAMES)
}

/// 以前記成「愛ユキ」的現在是「歌愛ユキ」（見 `names::once`），以及「絢瀬絵里(CV.南條愛乃)]」這種連著別的字的，現在是「南條愛乃」：
/// 使用者放在那個名字上的都跟過去（見 `renamed`）。tag 裡另外真的有那個人時不動。在重建索引之前做；中途關掉，下次再做一遍也一樣。
/// `old` 是 0.8.0 以前的：那時候切壞的名字也要換。
fn follow(db: &mut Connection, old: bool) -> Result<()> {
    let (now, odd) = crate::index::named(db).map_err(err)?;
    let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate).map_err(err)?;
    let keys = |sql: &str| -> Result<HashSet<String>> { tx.prepare(sql).and_then(|mut q| q.query_map([], |r| r.get(0))?.collect()).map_err(err) };
    let (known, people) = (renamed::known(&tx)?, keys("SELECT key FROM people")?);
    let joined = crate::names::JOINED.iter().filter(|x| now.contains_key(&crate::names::key(x.1))).map(|x| Renamed { old: crate::names::key(x.0), name: x.1.into(), sure: true, all: Vec::new() });
    let same = now.values().filter(|_| old).flat_map(|name| crate::names::once(name).into_iter().map(move |old| Renamed { old, name: name.clone(), sure: true, all: Vec::new() }));
    let odd = odd.into_iter().filter(|_| old).map(|(old, (name, all))| Renamed { old, name, sure: false, all });
    let list: Vec<Renamed> = same.chain(odd).chain(joined).filter(|x| (known.contains(&x.old) || people.contains(&x.old)) && !now.contains_key(&x.old)).collect();
    for x in renamed::follow(&tx, &known, &list, &|_| Ok(false))? {
        let new = crate::names::key(&x.name);
        let run = || -> rusqlite::Result<()> {
            let has = |k: &str, what: &str| tx.query_row(&format!("SELECT EXISTS(SELECT 1 FROM x_item WHERE kind='person' AND key=? AND {what})"), [k], |r| r.get::<_, bool>(0));
            if !has(&x.old, "by='user'")? || has(&new, "by='user'")? {
                return Ok(());
            }
            // 配好的不能因為在錯的名字上按過「不要配對」就沒了。連著別人的壞名字，選的也可能是別人，本人已經配好時不換
            let (was, is) = (has(&x.old, "state='ok'")?, has(&new, "state='ok'")?);
            let fits = if x.sure { was || !is } else { was && !is };
            if fits {
                tx.execute("DELETE FROM x_item WHERE kind IN ('person','wiki','char') AND key=?", [&new])?;
                tx.execute("UPDATE x_item SET key=? WHERE kind IN ('person','wiki','char') AND key=?", [&new, &x.old])?;
            }
            Ok(())
        };
        run().map_err(err)?;
    }
    let songs = keys("SELECT key FROM x_item WHERE kind IN ('lyrics','shift') AND by='user'")?;
    if !songs.is_empty() {
        renamed::lyrics(&tx, "1", &|k| songs.contains(k))?;
    }
    tx.commit().map_err(err)
}

/// 拆人名的規則改過時，用已經讀好的 tag 重建索引，不必重讀音檔。`db` 要附加了外部資料。
///
/// 名下歌曲變了的人，自動查到的線上資料是用錯的內容比對出來的，全部重查；使用者選過的不動。
pub fn refresh(db: &mut Connection, roots: &[String]) -> Result<bool> {
    if !outdated(db) {
        return Ok(false);
    }
    heal(db)?;
    let before = whose(db).map_err(err)?;
    let old = kv_get(db, "names").and_then(|v| v.as_i64()).is_none_or(|n| n < 4);
    follow(db, old)?;
    rebuild(db, roots)?;
    let after = whose(db).map_err(err)?;
    let changed: HashSet<&String> = before.keys().chain(after.keys()).filter(|k| before.get(*k) != after.get(*k)).collect();
    let tracks: HashSet<i64> = changed.iter().flat_map(|k| [before.get(*k), after.get(*k)]).flatten().flatten().copied().collect();
    let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate).map_err(err)?;
    let run = || -> rusqlite::Result<()> {
        for k in &changed {
            tx.prepare_cached("DELETE FROM x_item WHERE key=? AND kind IN ('person','wiki','char','bgm:person') AND by IS NOT 'user'
                AND NOT EXISTS(SELECT 1 FROM x_item p WHERE p.kind='person' AND p.key=x_item.key AND p.by='user')")?.execute([k])?;
            tx.prepare_cached("DELETE FROM x_hint WHERE key=?")?.execute([k])?;
        }
        for t in &tracks {
            // 專輯再查一次，重新認出裡面的人
            tx.prepare_cached("UPDATE x_item SET due=1,tries=0 WHERE kind='album' AND state<>'off' AND key=(SELECT a.key FROM albums a JOIN tracks t ON t.album_id=a.id WHERE t.id=?)")?.execute([t])?;
        }
        Ok(())
    };
    run().map_err(err)?;
    // 升級前的備份沒有做成的還沒有記號，下次要再試
    let marked = kv_get(&tx, APP).as_ref() == Some(&mark(&tx));
    kv_set(&tx, "names", &json!(NAMES))?;
    if marked {
        kv_set(&tx, APP, &mark(&tx))?;
    }
    tx.commit().map_err(err)?;
    Ok(true)
}

// ---------- 查詢 ----------

/// 沒有封面的專輯改用外部補的那張。多片套裝裡的，再沒有就用排在最前面的那片的。
macro_rules! cover {
    () => {
        "COALESCE(a.cover,(SELECT x.cover FROM x_art x WHERE x.key=a.key),(SELECT COALESCE(m.cover,x.cover) FROM lb_disc d JOIN lb_disc o ON o.main=d.main JOIN albums m ON m.id=o.album_id
            LEFT JOIN x_art x ON x.key=m.key WHERE d.album_id=a.id AND COALESCE(m.cover,x.cover) IS NOT NULL ORDER BY o.pos LIMIT 1)) cover"
    };
}
/// 多片套裝整套的名稱與演出者。
macro_rules! title {
    () => {
        "COALESCE((SELECT d.title FROM lb_disc d WHERE d.album_id=a.id),a.title) title"
    };
}
macro_rules! artist {
    () => {
        "COALESCE((SELECT COALESCE((SELECT m.artist FROM albums m WHERE m.id=d.artist),'Various Artists') FROM lb_disc d WHERE d.album_id=a.id),a.artist) artist"
    };
}
/// 年份、廠牌：代表整套的那一片沒寫，就用後面的。
macro_rules! any {
    ($of:literal) => {
        concat!("COALESCE(a.", $of, ",(SELECT m.", $of, " FROM lb_disc d JOIN albums m ON m.id=d.album_id WHERE d.main=a.id AND m.", $of, " IS NOT NULL ORDER BY d.pos LIMIT 1)) ", $of)
    };
}
/// 加入的時間：後來才加入的那一片算整套的。
macro_rules! added {
    () => {
        "COALESCE((SELECT MAX(m.added) FROM lb_disc d JOIN albums m ON m.id=d.album_id WHERE d.main=a.id),a.added)"
    };
}
/// 首數或長度；代表整套的那一片算整套的。
macro_rules! total {
    ($of:literal) => {
        concat!("COALESCE((SELECT SUM(m.", $of, ") FROM lb_disc d JOIN albums m ON m.id=d.album_id WHERE d.main=a.id),a.", $of, ") ", $of)
    };
}
pub(crate) use title;
pub(crate) const COVER: &str = cover!();
pub(crate) const TITLE: &str = title!();
pub(crate) const ADDED: &str = added!();
const ALBUM: &str = concat!("a.id,", title!(), ",", artist!(), ",", any!("year"), ",", cover!(), ",", total!("n"), ",", added!(), " added");
/// 別張專輯（多片套裝）裡的一片，清單不另外列。
pub(crate) const INSIDE: &str = "EXISTS(SELECT 1 FROM lb_disc d WHERE d.album_id=a.id AND d.main<>a.id)";
/// 這首歌算在哪張專輯。
pub(crate) const HOME: &str = "COALESCE((SELECT s.main FROM lb_disc s WHERE s.album_id=t.album_id),t.album_id)";
const TRACK: &str = concat!("t.id,t.title,t.artist,COALESCE(s.no,t.disc) disc,t.no,t.dur,t.rate,t.bits,t.ext,COALESCE(s.main,t.album_id) album_id,COALESCE(s.title,a.title) album,", cover!(),
    ",EXISTS(SELECT 1 FROM likes l WHERE l.path=t.path) liked,", crate::brought::of_track!(), " plays");
const FROM: &str = "FROM tracks t JOIN albums a ON a.id=t.album_id";
/// 接在後面：`s` 是這首歌在多片套裝裡的哪一片，其他的專輯沒有。
pub(crate) const DISCS: &str = " LEFT JOIN lb_disc s ON s.album_id=t.album_id";
/// 同一張專輯裡的順序，與好幾張專輯時的順序。
pub(crate) const WITHIN: &str = "COALESCE(s.no,t.disc),t.disc,t.no,t.title";
pub(crate) const ORDER: &str = "a.year DESC,COALESCE(s.title,a.title),COALESCE(s.no,t.disc),t.disc,t.no,t.title";

type Args = Vec<Sql>;

pub fn cell(v: ValueRef) -> Value {
    match v {
        ValueRef::Null => Value::Null,
        ValueRef::Integer(i) => json!(i),
        ValueRef::Real(f) => json!(f),
        ValueRef::Text(b) => json!(String::from_utf8_lossy(b)),
        ValueRef::Blob(_) => Value::Null,
    }
}

/// 每一列轉成以欄位名稱為鍵的 JSON 物件。
pub fn rows(db: &Connection, sql: &str, args: Args) -> Result<Vec<Value>> {
    let mut q = db.prepare_cached(sql).map_err(err)?;
    let names: Vec<String> = q.column_names().map(str::to_string).collect();
    let mut cur = q.query(params_from_iter(args)).map_err(err)?;
    let mut out = Vec::new();
    while let Some(r) = cur.next().map_err(err)? {
        let mut m = Map::new();
        for (i, n) in names.iter().enumerate() {
            m.insert(n.clone(), cell(r.get_ref(i).map_err(err)?));
        }
        out.push(Value::Object(m));
    }
    Ok(out)
}

pub fn ids(db: &Connection, sql: &str, args: Args) -> Result<Vec<i64>> {
    let mut q = db.prepare_cached(sql).map_err(err)?;
    let cur = q.query_map(params_from_iter(args), |r| r.get(0)).map_err(err)?;
    cur.collect::<rusqlite::Result<_>>().map_err(err)
}

/// 不快取的查詢：問號數量每次不同。
pub fn marks(n: usize) -> String {
    vec!["?"; n].join(",")
}

fn args(list: &[i64]) -> Args {
    list.iter().map(|i| Sql::Integer(*i)).collect()
}

fn id_of(v: &Value) -> i64 {
    v["id"].as_i64().unwrap_or_default()
}

fn with_credits(db: &Connection, mut tracks: Vec<Value>) -> Result<Vec<Value>> {
    let list: Vec<i64> = tracks.iter().map(id_of).collect();
    let mut by: HashMap<i64, Vec<Value>> = HashMap::new();
    for part in list.chunks(900) {
        for mut c in rows(db, &format!("SELECT c.track_id,c.role,p.id,p.name,ch.id char_id,ch.name char FROM credits c
                JOIN people p ON p.id=c.person_id LEFT JOIN people ch ON ch.id=c.char_id
                WHERE c.track_id IN ({}) ORDER BY c.track_id,c.pos", marks(part.len())), args(part))? {
            let tid = c.as_object_mut().and_then(|m| m.remove("track_id")).and_then(|x| x.as_i64()).unwrap_or_default();
            by.entry(tid).or_default().push(c);
        }
    }
    for t in &mut tracks {
        t["credits"] = Value::Array(by.get(&id_of(t)).cloned().unwrap_or_default());
    }
    Ok(tracks)
}

/// `ids` 第一首之後，接著同一張專輯的歌共有幾秒。
pub fn album_rest(db: &Connection, ids: &[i64]) -> Result<f64> {
    let mut q = db.prepare_cached(&format!("SELECT {HOME},t.dur FROM tracks t WHERE t.id=?")).map_err(err)?;
    let (mut album, mut sum) = (None, 0.0);
    for (n, id) in ids.iter().enumerate() {
        let Some((a, d)) = q.query_row([id], |r| Ok((r.get::<_, Option<i64>>(0)?, r.get::<_, Option<f64>>(1)?))).optional().map_err(err)? else { break };
        if a.is_none() || (n > 0 && a != album) {
            break;
        }
        album = a;
        if n > 0 {
            sum += d.unwrap_or(0.0);
        }
    }
    Ok(sum)
}

pub fn tracks_by_id(db: &Connection, list: &[i64]) -> Result<Vec<Value>> {
    let mut got: HashMap<i64, Value> = HashMap::new();
    for part in list.chunks(900) {
        for t in rows(db, &format!("SELECT {TRACK} {FROM}{DISCS} WHERE t.id IN ({})", marks(part.len())), args(part))? {
            got.insert(id_of(&t), t);
        }
    }
    with_credits(db, list.iter().filter_map(|i| got.get(i).cloned()).collect())
}

pub fn albums(db: &Connection) -> Result<Vec<Value>> {
    rows(db, &format!("SELECT {ALBUM} FROM albums a WHERE a.n>0 AND NOT {INSIDE} ORDER BY added DESC,title"), vec![])
}

/// 畫面上會用到的每一張封面。
pub fn covers_in_use(db: &Connection) -> Result<Vec<String>> {
    let sql = concat!("SELECT DISTINCT cover FROM (SELECT ", cover!(), " FROM albums a WHERE n>0) WHERE cover IS NOT NULL");
    let mut q = db.prepare_cached(sql).map_err(err)?;
    let r = q.query_map([], |r| r.get(0)).map_err(err)?.collect::<rusqlite::Result<_>>().map_err(err);
    r
}

/// 專輯的演出者一個一個列出來，畫面上才點得進去。形狀和歌曲的 `credits` 相同。
pub fn with_artists(db: &Connection, albums: &mut [Value]) -> Result<()> {
    let many = albums.len() > 900;
    // 多片套裝看代表演出者的那一片，群星沒有
    let sets: HashMap<i64, Option<i64>> = db.prepare_cached("SELECT main,artist FROM lb_disc WHERE album_id=main").map_err(err)?.query_map([], |r| Ok((r.get(0)?, r.get(1)?))).and_then(Iterator::collect).map_err(err)?;
    let from = |a: &Value| sets.get(&id_of(a)).copied().unwrap_or(Some(id_of(a)));
    let ids: Vec<i64> = if many { Vec::new() } else { albums.iter().filter_map(from).collect() };
    let cond = if many { String::new() } else { format!("WHERE album_id IN ({})", marks(ids.len())) };
    let mut q = db.prepare_cached(&format!("SELECT album_id,person_id,char_id FROM album_artists {cond} ORDER BY album_id,pos")).map_err(err)?;
    let list: Vec<(i64, i64, Option<i64>)> = q.query_map(params_from_iter(args(&ids)), |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?))).and_then(Iterator::collect).map_err(err)?;
    // 同一個人常在很多張專輯，名字只查一次
    let mut names: HashMap<i64, String> = HashMap::new();
    let mut find = db.prepare_cached("SELECT name FROM people WHERE id=?").map_err(err)?;
    let mut by: HashMap<i64, Vec<Value>> = HashMap::with_capacity(albums.len());
    for (album, person, char) in list {
        for id in std::iter::once(person).chain(char) {
            if let Entry::Vacant(e) = names.entry(id) {
                if let Some(n) = find.query_row([id], |r| r.get(0)).optional().map_err(err)? {
                    e.insert(n);
                }
            }
        }
        let Some(name) = names.get(&person) else { continue };
        let mut m = Map::new();
        m.insert("id".into(), person.into());
        m.insert("name".into(), name.as_str().into());
        if let Some((c, n)) = char.and_then(|c| Some((c, names.get(&c)?))) {
            m.insert("char_id".into(), c.into());
            m.insert("char".into(), n.as_str().into());
        }
        by.entry(album).or_default().push(Value::Object(m));
    }
    for a in albums {
        a["who"] = Value::Array(from(a).and_then(|id| by.remove(&id)).unwrap_or_default());
    }
    Ok(())
}

pub fn albums_by_id(db: &Connection, list: &[i64]) -> Result<Vec<Value>> {
    let mut out = Vec::new();
    for part in list.chunks(900) {
        out.extend(rows(db, &format!("SELECT {ALBUM} FROM albums a WHERE a.n>0 AND a.id IN ({}) ORDER BY year DESC,title", marks(part.len())), args(part))?);
    }
    with_artists(db, &mut out)?;
    Ok(out)
}

/// 專輯本身的資料，不含曲目。多片套裝裡的任何一片都是整套的，品番是每一片的。
pub(crate) fn head(db: &Connection, ids: &[i64]) -> Result<Option<Value>> {
    let mut a = rows(db, concat!("SELECT a.id,", title!(), ",", artist!(), ",", any!("year"), ",", any!("label"), ",a.catalog,", cover!(), ",", total!("n"), ",", total!("dur"), ",a.folder FROM albums a WHERE a.id=? AND a.n>0"), args(&ids[..1]))?.pop();
    if let Some(a) = a.as_mut().filter(|_| ids.len() > 1) {
        let mut all: Vec<String> = Vec::new();
        for c in rows(db, "SELECT a.catalog c FROM albums a JOIN lb_disc d ON d.album_id=a.id WHERE d.main=? AND a.catalog<>'' ORDER BY d.pos", args(&ids[..1]))? {
            let c = c["c"].as_str().unwrap_or_default().to_string();
            if !all.contains(&c) {
                all.push(c);
            }
        }
        a["catalog"] = json!((!all.is_empty()).then(|| all.join(", ")));
    }
    Ok(a)
}

/// 整張專輯的歌，照播放的順序。
pub fn album_ids(db: &Connection, aid: i64) -> Result<Vec<i64>> {
    ids(db, &format!("SELECT t.id FROM tracks t{DISCS} WHERE t.album_id IN (SELECT value FROM json_each(?)) ORDER BY {WITHIN}"), vec![listed(&discs::whole(db, aid)?)])
}

fn listed(ids: &[i64]) -> Sql {
    Sql::Text(json!(ids).to_string())
}

pub fn album(db: &Connection, aid: i64) -> Result<Option<Value>> {
    let ids = discs::whole(db, aid)?;
    let Some(mut a) = head(db, &ids)? else { return Ok(None) };
    // 沒寫過就不帶這一欄，回答和以前一模一樣
    if let Some(jot) = crate::edit::note(db, &ids)? {
        a["jot"] = json!(jot);
    }
    a["artists"] = json!(rows(db, "SELECT p.id,p.name,ch.id char_id,ch.name char FROM album_artists x JOIN people p ON
        p.id=x.person_id LEFT JOIN people ch ON ch.id=x.char_id WHERE x.album_id=IIF(EXISTS(SELECT 1 FROM lb_disc WHERE album_id=?1),(SELECT artist FROM lb_disc WHERE album_id=?1),?1) ORDER BY x.pos", args(&ids[..1]))?);
    a["tracks"] = json!(with_credits(db, rows(db, &format!("SELECT {TRACK} {FROM}{DISCS} WHERE t.album_id IN (SELECT value FROM json_each(?)) ORDER BY {WITHIN}"), vec![listed(&ids)])?)?);
    a["people"] = json!(rows(db, "SELECT p.id,p.name,c.role,COUNT(DISTINCT c.track_id) n FROM credits c JOIN tracks t ON
        t.id=c.track_id JOIN people p ON p.id=c.person_id WHERE t.album_id IN (SELECT value FROM json_each(?)) GROUP BY p.id,c.role ORDER BY n DESC,p.name", vec![listed(&ids)])?);
    Ok(Some(a))
}

/// 每一片自己的品番與封面。只有一片的沒有；那一片的歌寫得不一樣，或每一片都寫同一個的（整套的品番，標題那裡已經有了），品番就不寫。
pub fn each_disc(db: &Connection, aid: i64) -> Result<Option<Value>> {
    let ids = discs::whole(db, aid)?;
    let mut all: BTreeMap<i64, (BTreeSet<String>, Option<String>)> = BTreeMap::new();
    // 使用者更正過的寫在專輯上；同一張裡面分片的，看檔案的標籤
    let sql = concat!("SELECT COALESCE(s.no,t.disc) no,", cover!(), ",CASE WHEN ?2>1 OR EXISTS(SELECT 1 FROM lb_edit e WHERE e.kind='album' AND e.key=a.key AND e.field='catalog') THEN a.catalog
        WHEN json_valid(f.tags) THEN CASE json_type(f.tags,'$.catalog') WHEN 'array' THEN f.tags->>'$.catalog[0]' ELSE f.tags->>'$.catalog' END END catalog
        FROM tracks t JOIN albums a ON a.id=t.album_id LEFT JOIN lb_disc s ON s.album_id=t.album_id LEFT JOIN files f ON f.id=t.id WHERE t.album_id IN (SELECT value FROM json_each(?1)) ORDER BY t.no");
    for r in rows(db, sql, vec![listed(&ids), Sql::Integer(ids.len() as i64)])? {
        let Some(no) = r["no"].as_i64() else { continue };
        let x = all.entry(no).or_default();
        x.0.insert(r["catalog"].as_str().map(str::trim).unwrap_or_default().into());
        x.1 = x.1.take().or_else(|| r["cover"].as_str().map(Into::into));
    }
    if all.len() < 2 {
        return Ok(None);
    }
    let one = |x: &BTreeSet<String>| x.iter().next().filter(|c| x.len() == 1 && !c.is_empty()).cloned();
    let same = all.values().all(|x| x.0 == all.values().next().expect("有兩片以上").0);
    Ok(Some(all.iter().map(|(no, x)| json!({"no": no, "catalog": one(&x.0).filter(|_| !same), "cover": x.1})).collect()))
}

pub fn person(db: &Connection, pid: i64) -> Result<Option<Value>> {
    let Some(mut p) = rows(db, "SELECT id,name,is_char,n FROM people WHERE id=?", args(&[pid]))?.pop() else { return Ok(None) };
    let mut roles = Map::new();
    for r in rows(db, "SELECT role,COUNT(DISTINCT track_id) n FROM credits WHERE person_id=? GROUP BY role", args(&[pid]))? {
        roles.insert(r["role"].as_str().unwrap_or_default().to_string(), r["n"].clone());
    }
    p["roles"] = Value::Object(roles);
    p["characters"] = json!(rows(db, "SELECT ch.id,ch.name,COUNT(DISTINCT c.track_id) n FROM credits c JOIN people ch ON
        ch.id=c.char_id WHERE c.person_id=? GROUP BY ch.id ORDER BY n DESC", args(&[pid]))?);
    p["voices"] = json!(rows(db, "SELECT p.id,p.name,COUNT(DISTINCT c.track_id) n FROM credits c JOIN people p ON
        p.id=c.person_id WHERE c.char_id=? GROUP BY p.id ORDER BY n DESC", args(&[pid]))?);
    const OWN: &str = "SELECT COALESCE(s.main,x.album_id) FROM album_artists x LEFT JOIN lb_disc s ON s.album_id=x.album_id WHERE (x.person_id=? OR x.char_id=?) AND (s.main IS NULL OR s.artist=x.album_id)";
    p["albums"] = json!(rows(db, &format!("SELECT {ALBUM} FROM albums a WHERE a.n>0 AND a.id IN ({OWN}) ORDER BY year DESC,title"), args(&[pid; 2]))?);
    p["appears"] = json!(rows(db, &format!("SELECT {ALBUM},COUNT(DISTINCT t.id) hit FROM credits c JOIN tracks t ON t.id=c.track_id{DISCS}
        JOIN albums a ON a.id=COALESCE(s.main,t.album_id) WHERE (c.person_id=? OR c.char_id=?) AND a.id NOT IN ({OWN}) GROUP BY a.id ORDER BY year DESC,title"), args(&[pid; 4]))?);
    p["with"] = json!(rows(db, "SELECT p.id,p.name,COUNT(DISTINCT x.track_id) n FROM (SELECT DISTINCT track_id FROM credits
        WHERE person_id=? OR char_id=?) m JOIN credits x ON x.track_id=m.track_id JOIN people p ON p.id=x.person_id
        WHERE p.id<>? GROUP BY p.id ORDER BY n DESC,p.name LIMIT 24", args(&[pid; 3]))?);
    Ok(Some(p))
}

fn person_sql(cols: &str, pid: i64, role: Option<&str>, limit: i64, offset: i64) -> (String, Args) {
    let mut a = args(&[pid]);
    let cond = match role.filter(|r| ROLES.contains(r)) {
        Some(r) => {
            a.push(Sql::Text(r.into()));
            "c.person_id=? AND c.role=?"
        }
        None => {
            a.push(Sql::Integer(pid));
            "(c.person_id=? OR c.char_id=?)"
        }
    };
    a.extend(args(&[limit, offset]));
    (format!("SELECT {cols} {FROM}{DISCS} WHERE t.id IN (SELECT track_id FROM credits c WHERE {cond}) ORDER BY {ORDER} LIMIT ? OFFSET ?"), a)
}

pub fn person_tracks(db: &Connection, pid: i64, role: Option<&str>, limit: i64, offset: i64) -> Result<Vec<Value>> {
    let (sql, a) = person_sql(TRACK, pid, role, limit, offset);
    with_credits(db, rows(db, &sql, a)?)
}

pub fn person_track_ids(db: &Connection, pid: i64, role: Option<&str>) -> Result<Vec<i64>> {
    let (sql, a) = person_sql("t.id", pid, role, 1_000_000, 0);
    ids(db, &sql, a)
}

/// 兩個人一起參與的歌，順序和第一個人的清單相同。
pub fn shared_track_ids(db: &Connection, pid: i64, role: Option<&str>, with: i64) -> Result<Vec<i64>> {
    let both: std::collections::HashSet<i64> = ids(db, "SELECT DISTINCT track_id FROM credits WHERE person_id=?", args(&[with]))?.into_iter().collect();
    Ok(person_track_ids(db, pid, role)?.into_iter().filter(|i| both.contains(i)).collect())
}

pub fn people(db: &Connection, role: Option<&str>) -> Result<Vec<Value>> {
    match role {
        Some("char") => rows(db, "SELECT id,name,n FROM people WHERE n>0 AND is_char=1 ORDER BY n DESC,name", vec![]),
        Some(r) if ROLES.contains(&r) => rows(db, "SELECT p.id,p.name,c.n FROM (SELECT person_id,COUNT(DISTINCT track_id) n FROM credits
            WHERE role=? GROUP BY person_id) c JOIN people p ON p.id=c.person_id ORDER BY c.n DESC,p.name", vec![Sql::Text(r.into())]),
        _ => rows(db, "SELECT id,name,n FROM people WHERE n>0 ORDER BY n DESC,name", vec![]),
    }
}

fn tracks_sql(kind: &str) -> String {
    let sql = match kind {
        "liked" => format!("SELECT t.id FROM likes k CROSS JOIN files f ON f.path=k.path JOIN tracks t ON t.id=f.id JOIN albums a ON a.id=t.album_id{DISCS} ORDER BY k.at DESC,t.id"),
        _ => format!("SELECT t.id {FROM} ORDER BY t.title,t.id"),
    };
    sql + " LIMIT ? OFFSET ?"
}

pub fn tracks(db: &Connection, kind: &str, limit: i64, offset: i64) -> Result<Vec<Value>> {
    if kind == "recent" {
        let part: Vec<(i64, Option<f64>)> = crate::brought::latest(db)?.into_iter().skip(offset.max(0) as usize).take(limit.max(0) as usize).collect();
        let mut out = tracks_by_id(db, &part.iter().map(|x| x.0).collect::<Vec<_>>())?;
        out.iter_mut().zip(part).for_each(|(t, x)| t["last"] = json!(x.1));
        return Ok(out);
    }
    // 先排編號，只取要的那幾首的內容
    tracks_by_id(db, &ids(db, &tracks_sql(kind), args(&[limit, offset]))?)
}

pub fn track_ids(db: &Connection, kind: &str) -> Result<Vec<i64>> {
    match kind {
        "all" => by_title(db).map_err(err),
        "recent" => Ok(crate::brought::latest(db)?.into_iter().map(|x| x.0).collect()),
        _ => ids(db, &tracks_sql(kind), args(&[1_000_000, 0])),
    }
}

/// 和 `ORDER BY t.title,t.id` 相同。五萬首讓 SQLite 排，要兩倍以上的時間。
fn by_title(db: &Connection) -> rusqlite::Result<Vec<i64>> {
    let mut q = db.prepare_cached(&format!("SELECT t.id,t.title {FROM}"))?;
    let (mut text, mut all) = (Vec::new(), Vec::new());
    let mut rows = q.query([])?;
    while let Some(r) = rows.next()? {
        // 沒有歌名的排最前面；歌名接在同一塊，不必一首配一次記憶體
        let at = r.get_ref(1)?.as_bytes_or_null()?.map(|t| { let from = text.len(); text.extend_from_slice(t); from..text.len() });
        all.push((at, r.get::<_, i64>(0)?));
    }
    let title = |x: &(Option<std::ops::Range<usize>>, i64)| x.0.clone().map(|r| &text[r]);
    all.sort_unstable_by(|a, b| title(a).cmp(&title(b)).then(a.1.cmp(&b.1)));
    Ok(all.into_iter().map(|x| x.1).collect())
}

/// 整個音樂庫，不管順序：要打亂的不必先照歌名排。
pub fn every_id(db: &Connection) -> Result<Vec<i64>> {
    ids(db, &format!("SELECT t.id {FROM}"), vec![])
}

/// 曲目、最愛、最近播放，加上篩選與排序。畫面和播放都用這一個，順序才會相同。`sort` 空的是這一頁原本的順序。
/// 每個詞都要出現在歌名、專輯、或任何一個參與的人裡。
pub fn picked_ids(db: &Connection, kind: &str, q: &str, sort: &str, desc: bool) -> Result<Option<Vec<i64>>> {
    let whole = !matches!(kind, "liked" | "recent");
    let mut hits: Option<std::collections::HashSet<i64>> = None;
    for w in q.split(crate::text::is_space).map(crate::text::norm).filter(|w| !w.is_empty()).take(8) {
        let like = format!("%{}%", w.replace('\\', r"\\").replace('%', r"\%").replace('_', r"\_"));
        let hit: std::collections::HashSet<i64> = ids(db, r"SELECT id FROM tracks WHERE norm LIKE ?1 ESCAPE '\' OR album_id IN (SELECT id FROM albums WHERE norm LIKE ?1 ESCAPE '\')
            UNION SELECT c.track_id FROM people p CROSS JOIN credits c ON c.person_id=p.id WHERE p.norm LIKE ?1 ESCAPE '\' UNION SELECT c.track_id FROM people p CROSS JOIN credits c ON c.char_id=p.id WHERE p.norm LIKE ?1 ESCAPE '\'", vec![Sql::Text(like)])?.into_iter().collect();
        hits = Some(match hits {
            Some(old) => old.into_iter().filter(|i| hit.contains(i)).collect(),
            None => hit,
        });
    }
    // 整個音樂庫先挑再排；排序最後看編號，挑出來時的先後沒有關係
    let list: Option<Vec<i64>> = if whole {
        hits.map(|h| h.into_iter().collect())
    } else {
        let mut all = track_ids(db, kind)?;
        all.retain(|i| hits.as_ref().is_none_or(|h| h.contains(i)));
        Some(all)
    };
    match (sort.is_empty(), list) {
        (true, None) => track_ids(db, kind).map(Some),
        (true, Some(l)) if whole => ids(db, &format!("SELECT t.id {FROM} WHERE t.id IN (SELECT value FROM json_each(?)) ORDER BY t.title,t.id"), vec![listed(&l)]).map(Some),
        (true, l) => Ok(l),
        (false, l) => crate::rule::arranged(db, l.as_deref(), sort, desc),
    }
}

pub fn like(db: &Connection, tid: i64, on: bool) -> Result<()> {
    let sql = if on { "INSERT OR IGNORE INTO likes SELECT path,?2 FROM tracks WHERE id=?1" } else { "DELETE FROM likes WHERE path=(SELECT path FROM tracks WHERE id=?1) AND ?2" };
    db.execute(sql, params![tid, now()]).map_err(err)?;
    Ok(())
}

/// 電台與推薦用：`v` 是 1 多播這類、-1 不播這首（專輯與人物在 `mute.rs`）、0 取消。
pub fn rate(db: &Connection, tid: i64, v: i64) -> Result<()> {
    let sql = if v == 0 { "DELETE FROM taste WHERE path=(SELECT path FROM tracks WHERE id=?1) AND ?2=0 AND ?3" } else { "INSERT INTO taste SELECT path,?2,?3 FROM tracks WHERE id=?1 ON CONFLICT(path) DO UPDATE SET v=excluded.v,at=excluded.at" };
    db.execute(sql, params![tid, v.signum(), now()]).map_err(err)?;
    Ok(())
}

/// 說過多播與不播的歌。
pub fn rated(db: &Connection) -> Result<Vec<(i64, i64)>> {
    let mut q = db.prepare_cached("SELECT t.id,k.v FROM taste k CROSS JOIN files f ON f.path=k.path JOIN tracks t ON t.id=f.id ORDER BY k.at,t.id").map_err(err)?;
    let r = q.query_map([], |r| Ok((r.get(0)?, r.get(1)?))).map_err(err)?.collect::<rusqlite::Result<_>>();
    r.map_err(err)
}

pub fn played(db: &Connection, tid: i64, at: f64) -> Result<()> {
    db.execute("INSERT INTO plays SELECT path,? FROM tracks WHERE id=?", params![at, tid]).map_err(err)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 自己排的和 SQLite 排的完全相同：同名的、沒有歌名的、空的、大小寫與各種文字。
    #[test]
    fn whole_library_is_in_title_order() {
        let dir = tempfile::tempdir().unwrap();
        let db = connect(&dir.path().join("library.db")).unwrap();
        db.execute("INSERT INTO albums(id,key,title,n) VALUES(1,'k','甲',1)", []).unwrap();
        for (i, t) in [Some("夢"), None, Some("b"), Some("B"), Some(""), Some("夢"), None, Some("ああ"), Some("𠮷"), Some("ﾊ"), Some("b "), Some("é")].into_iter().enumerate() {
            db.execute("INSERT INTO tracks(id,album_id,title) VALUES(?,?,?)", params![100 - i as i64, 1 + i64::from(i == 11), t]).unwrap();
        }
        let mut all = ids(&db, &format!("SELECT t.id {FROM} ORDER BY t.title,t.id"), vec![]).unwrap();
        assert_eq!((all.len(), track_ids(&db, "all").unwrap()), (11, all.clone()), "不在任何一張專輯的不算");
        let mut every = every_id(&db).unwrap();
        all.sort_unstable();
        every.sort_unstable();
        assert_eq!(every, all);
    }

    /// 更新後第一次開啟：固定團名合回一個人，最愛、播放紀錄、選過的配對都在，拆錯時查到的資料不留。
    #[test]
    fn new_name_rules_rebuild_once_and_keep_choices() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("library.db");
        let mut db = connect(&path).unwrap();
        for (i, (artist, album)) in [("22/7", "甲"), ("7", "乙"), ("別人", "丙")].into_iter().enumerate() {
            let t = json!({"ok": true, "title": "歌", "album": album, "artist": [artist], "track": 1, "dur": 200});
            db.execute("INSERT INTO files(path,mtime,size,tags,added) VALUES(?,1,1,?,1)", params![format!("/{i}.flac"), t.to_string()]).unwrap();
        }
        rebuild(&mut db, &[]).unwrap();
        // 做成舊版的樣子：「22/7」拆成「22」和「7」
        db.execute_batch("INSERT INTO people(key,name,n) VALUES('22','22',1);
            INSERT INTO credits SELECT track_id,(SELECT id FROM people WHERE key='7'),'artist',NULL,1 FROM credits WHERE person_id=(SELECT id FROM people WHERE key='22/7');
            UPDATE credits SET person_id=(SELECT id FROM people WHERE key='22') WHERE person_id=(SELECT id FROM people WHERE key='22/7');
            INSERT INTO likes VALUES('/0.flac',5); INSERT INTO plays VALUES('/0.flac',6);
            INSERT INTO x_hint VALUES('7','x','甲'),('別人','y','丙');").unwrap();
        let album: String = db.query_row("SELECT a.key FROM albums a WHERE title='甲'", [], |r| r.get(0)).unwrap();
        for (kind, key, by) in [("person", "22", "auto"), ("person", "7", "auto"), ("wiki", "7", "auto"), ("person", "別人", "auto"), ("person", "22/7", "user"), ("wiki", "22/7", "auto"), ("album", &album, "user")] {
            db.execute("INSERT INTO x_item(kind,key,state,ref,by,due) VALUES(?,?,'ok','r',?,9e9)", params![kind, key, by]).unwrap();
        }
        assert!(refresh(&mut db, &[]).unwrap());
        let list = |sql: &str| -> Vec<String> { db.prepare(sql).unwrap().query_map([], |r| r.get(0)).unwrap().collect::<rusqlite::Result<_>>().unwrap() };
        assert_eq!(list("SELECT p.key||':'||p.n FROM people p WHERE n>0 ORDER BY p.key"), ["22/7:1", "7:1", "別人:1"]);
        assert_eq!(list("SELECT kind||' '||key FROM x_item WHERE kind<>'album' ORDER BY 1"), ["person 22/7", "person 別人", "wiki 22/7"]);
        assert_eq!(list("SELECT key FROM x_hint"), ["別人"]);
        assert_eq!(list("SELECT by||ref||CAST(due AS INT) FROM x_item WHERE kind='album'"), ["userr1"]);
        assert_eq!(list("SELECT path FROM likes UNION ALL SELECT path FROM plays"), ["/0.flac", "/0.flac"]);
        assert!(!refresh(&mut db, &[]).unwrap(), "只做一次");
    }

    #[test]
    fn reads_python_only_numbers() {
        let mut t = load_tags(r#"{"title": "Infinity \"NaN\"", "dur": Infinity, "rate": 1180591620717411303424, "x": -Infinity}"#);
        assert_eq!(t["title"], json!("Infinity \"NaN\""));
        crate::tags::sane(&mut t);
        assert_eq!((&t["dur"], &t["rate"]), (&json!(0), &json!(0)));
        assert!(load_tags("壞掉").is_empty());
    }

    #[test]
    fn long_paths_for_other_programs() {
        assert_eq!(verbatim(r"D:\音樂\a.flac"), r"\\?\D:\音樂\a.flac");
        assert_eq!(verbatim(r"\\nas\音樂\a.flac"), r"\\?\UNC\nas\音樂\a.flac");
        assert_eq!(verbatim(r"\\?\D:\a"), r"\\?\D:\a");
        let p = |n: usize| format!(r"D:\{}", "長".repeat(n - 3));
        assert_eq!((long(&p(259)), long(&p(260)).len() - p(260).len()), (p(259), if cfg!(windows) { 4 } else { 0 }));
    }

    #[cfg(windows)]
    #[test]
    fn windows_paths() {
        assert_eq!(normpath("D:/音樂//a/../b/"), r"D:\音樂\b");
        assert_eq!(normpath(r"D:\"), r"D:\");
        assert_eq!(normpath(r"\\伺服器\分享\a\.\b\"), r"\\伺服器\分享\a\b");
    }

    #[cfg(unix)]
    #[test]
    fn unix_paths() {
        assert_eq!(normpath("/音樂//a/../b/"), "/音樂/b");
        assert_eq!(normpath("/.."), "/");
    }
}
