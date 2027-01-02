//! 外部資料的存放處：`external.db`，和音樂庫分開。
//!
//! 以專輯、人物的文字鍵對應，不用編號，所以重新掃描或重建索引都不會弄丟，也不會寫進 `files`。
use crate::db::lock;
use crate::library::{dumps, now, Result};
use rusqlite::{params, Connection, ErrorCode, OptionalExtension, Row};
use serde_json::Value;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::Duration;

/// 表格名稱都以 x_ 開頭，附加到音樂庫的連線時不會撞名。
pub(crate) fn schema(db: &str) -> String {
    format!("
CREATE TABLE IF NOT EXISTS {db}.x_item(kind TEXT, key TEXT, state TEXT, ref TEXT, by TEXT, data TEXT, options TEXT, at REAL, due REAL, tries INT DEFAULT 0,
  PRIMARY KEY(kind,key));
CREATE INDEX IF NOT EXISTS {db}.x_ref ON x_item(kind,ref);
CREATE TABLE IF NOT EXISTS {db}.x_hint(key TEXT, ref TEXT, src TEXT, PRIMARY KEY(key,ref,src)) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS {db}.x_hint_ref ON x_hint(ref);
CREATE TABLE IF NOT EXISTS {db}.x_art(key TEXT PRIMARY KEY, cover TEXT);
CREATE TABLE IF NOT EXISTS {db}.x_song(path TEXT, title TEXT, artist TEXT, key TEXT, name TEXT, year INT, use INT, whole TEXT);
CREATE TABLE IF NOT EXISTS {db}.x_meta(k TEXT PRIMARY KEY, v TEXT);
")
}

fn err(e: impl std::fmt::Display) -> String {
    e.to_string()
}

pub fn path_for(library: &Path) -> PathBuf {
    library.with_file_name("external.db")
}

/// 讓音樂庫的連線也查得到外部資料。檔案開不了時換成空的，音樂庫照常可用。
pub fn attach(db: &Connection, library: &Path) -> Result<()> {
    let real = path_for(library);
    let file = |p: &str| -> rusqlite::Result<()> {
        db.execute("ATTACH ? AS ext", [p])?;
        db.query_row("PRAGMA ext.journal_mode=WAL", [], |_| Ok(()))?;
        // 每條連線原本會多留 2 MB 的外部資料；留 0.5 MB 時，每一頁要重讀的次數量起來相同
        db.execute_batch(&format!("PRAGMA ext.synchronous=NORMAL; PRAGMA ext.cache_size=-500; {}", schema("ext")))
    };
    if real.to_str().is_some_and(|p| file(p).is_ok()) {
        return Ok(());
    }
    let _ = db.execute_batch("DETACH ext");
    file(":memory:").map_err(err)
}

#[derive(Clone, Debug, Default)]
pub struct Item {
    /// ok 已對應　none 找不到有把握的　off 使用者選擇不要配對　todo 等著做
    pub state: String,
    pub id: String,
    /// tag、release、auto、user
    pub by: String,
    pub data: Value,
    pub options: Value,
    pub due: f64,
    pub tries: i64,
}

impl Item {
    pub fn ok(id: &str, by: &str, data: Value) -> Self {
        Self { state: "ok".into(), id: id.into(), by: by.into(), data, ..Default::default() }
    }

    /// 查過但沒有有把握的；候選留給使用者選。
    pub fn none(data: Value, options: Value) -> Self {
        Self { state: "none".into(), by: "auto".into(), data, options, ..Default::default() }
    }
}

const DAY: f64 = 86400.0;

fn item(r: &Row) -> rusqlite::Result<Item> {
    let text = |i| Ok::<String, rusqlite::Error>(r.get::<_, Option<String>>(i)?.unwrap_or_default());
    let json = |i| Ok::<Value, rusqlite::Error>(serde_json::from_str(&text(i)?).unwrap_or(Value::Null));
    Ok(Item { state: text(0)?, id: text(1)?, by: text(2)?, data: json(3)?, options: json(4)?, due: r.get::<_, Option<f64>>(5)?.unwrap_or(0.0), tries: r.get::<_, Option<i64>>(6)?.unwrap_or(0) })
}

pub fn get(db: &Connection, kind: &str, key: &str) -> Result<Option<Item>> {
    db.prepare_cached("SELECT state,ref,by,data,options,due,tries FROM x_item WHERE kind=? AND key=?").map_err(err)?.query_row([kind, key], item).optional().map_err(err)
}

fn put(db: &Connection, kind: &str, key: &str, new: &Item) -> rusqlite::Result<bool> {
    let days = match new.state.as_str() {
        "ok" => 180.0,
        "none" => 45.0,
        "off" => 36500.0,
        _ => 0.0,
    };
    let due = if new.due > 0.0 { new.due } else { now() + days * DAY };
    let n = db.prepare_cached("INSERT INTO x_item(kind,key,state,ref,by,data,options,at,due,tries) VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,0) ON CONFLICT(kind,key) DO UPDATE SET
        state=excluded.state,ref=excluded.ref,by=excluded.by,data=excluded.data,options=excluded.options,at=excluded.at,due=excluded.due,tries=0
        WHERE by IS NOT 'user' OR excluded.by='user'")?
        .execute(params![kind, key, new.state, new.id, new.by, dumps(&new.data), dumps(&new.options), now(), due])?;
    Ok(n > 0)
}

/// 沒有別的封面時，用從 Bangumi 找到的；使用者自己選過配對的不補。
fn fill(db: &Connection, key: &str) -> rusqlite::Result<()> {
    db.execute("INSERT OR IGNORE INTO x_art SELECT key,json_extract(data,'$.cover') FROM x_item b WHERE kind='bgm:art' AND key=? AND state='ok' AND json_valid(data) AND json_extract(data,'$.cover') IS NOT NULL
        AND NOT EXISTS(SELECT 1 FROM x_item a WHERE a.kind='album' AND a.key=b.key AND a.by='user')", [key]).map(drop)
}

/// 從 Bangumi 來的封面拿掉；封面庫也給同一張的留著。
const DROP_ART: &str = "DELETE FROM x_art WHERE cover=(SELECT json_extract(data,'$.cover') FROM x_item b WHERE b.kind='bgm:art' AND b.key=x_art.key AND json_valid(data))
    AND NOT EXISTS(SELECT 1 FROM x_item a WHERE a.kind='album' AND a.key=x_art.key AND json_valid(a.data) AND json_extract(a.data,'$.art.cover')=x_art.cover)";

pub struct Store {
    db: Mutex<Connection>,
}

/// 以前存下的人物別名裡，混進的作品名拿掉。要做的很少，所以只改有問題的那幾筆。
fn tidy_aliases(db: &Connection) -> rusqlite::Result<()> {
    let mut bad: Vec<(String, String)> = Vec::new();
    let mut q = db.prepare("SELECT key,data FROM x_item WHERE kind='person' AND data LIKE '%\"aliases\"%'")?;
    let mut rows = q.query([])?;
    while let Some(r) = rows.next()? {
        let (key, data): (String, String) = (r.get(0)?, r.get(1)?);
        let Ok(mut v) = serde_json::from_str::<Value>(&data) else { continue };
        let all: Vec<&str> = super::judge::list(&v, "aliases").filter_map(Value::as_str).collect();
        let works = super::judge::work_names(&all);
        if !works.is_empty() {
            let left: Vec<String> = all.iter().filter(|x| !works.contains(**x)).map(|x| x.to_string()).collect();
            v["aliases"] = left.into();
            bad.push((key, v.to_string()));
        }
    }
    bad.iter().try_for_each(|(k, v)| db.execute("UPDATE x_item SET data=? WHERE kind='person' AND key=?", [v, k]).map(drop))
}

/// 規則 4 以前可能配錯、而且看得出來的，再查一次。使用者選過的不動。
fn doubt(db: &Connection) -> rusqlite::Result<()> {
    let mut bad: Vec<(&str, String)> = Vec::new();
    // 照 tag 的編號找到的人，名字卻不同：可能是「A×B」配到 A
    let mut q = db.prepare("SELECT key,data FROM x_item WHERE kind='person' AND state='ok' AND by='tag'")?;
    let mut rows = q.query([])?;
    while let Some(r) = rows.next()? {
        let (key, data): (String, Option<String>) = (r.get(0)?, r.get(1)?);
        let v: Value = serde_json::from_str(&data.unwrap_or_default()).unwrap_or_default();
        if ![&v["name"]].into_iter().chain(super::judge::list(&v, "aliases")).filter_map(Value::as_str).any(|x| crate::names::key(x) == key) {
            bad.push(("person", key));
        }
    }
    // 只知道是同一張、不確定是哪個版本，而且有古典作曲家的專輯：可能是別人的演奏
    let mut q = db.prepare("SELECT DISTINCT h.src,json_extract(p.data,'$.sort') FROM x_hint h JOIN x_item p ON p.kind='person' AND p.key=h.key AND p.ref=h.ref AND p.state='ok'
        JOIN x_item a ON a.kind='album' AND a.key=h.src AND a.state='ok' AND a.by='auto' AND json_valid(a.data) AND json_extract(a.data,'$.edition')=0 WHERE json_valid(p.data)")?;
    let found = q.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, Option<String>>(1)?.unwrap_or_default())))?.collect::<rusqlite::Result<Vec<_>>>()?;
    bad.extend(found.into_iter().filter(|x| super::judge::classic(&x.1)).map(|x| ("album", x.0)));
    // 有點的品番以前從點那裡切斷，同一個廠牌的都算相同
    let mut q = db.prepare("SELECT key FROM x_item WHERE kind='album' AND state='ok' AND by='auto' AND json_valid(data) AND json_extract(data,'$.catalog') GLOB '*[0-9].[0-9][0-9][0-9]*'")?;
    bad.extend(q.query_map([], |r| r.get(0))?.collect::<rusqlite::Result<Vec<String>>>()?.into_iter().map(|k| ("album", k)));
    // 名字裡有「ゲーム」的動畫以前當成遊戲，沒有去找
    let mut q = db.prepare("SELECT key FROM x_item WHERE kind='anime' AND state='none' AND (key LIKE '%ゲーム%' OR key LIKE '%game%')")?;
    bad.extend(q.query_map([], |r| r.get(0))?.collect::<rusqlite::Result<Vec<String>>>()?.into_iter().map(|k| ("anime", k)));
    // 歌詞的演出者只是名字裡剛好有這幾個字；鍵是「歌名|演出者|長度」
    let mut q = db.prepare("SELECT key,json_extract(data,'$.artist') FROM x_item WHERE kind='lyrics' AND state='ok' AND by='auto' AND json_valid(data)")?;
    let found = q.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, Option<String>>(1)?.unwrap_or_default())))?.collect::<rusqlite::Result<Vec<_>>>()?;
    bad.extend(found.into_iter().filter(|(key, who)| {
        let mine = key.split_once('|').and_then(|x| x.1.rsplit_once('|')).map_or("", |x| x.0);
        let names: Vec<String> = crate::names::parse(&[mine], true).into_iter().flat_map(|c| [Some(c.name), c.character]).flatten().map(|n| crate::names::key(&n)).collect();
        let whole = crate::text::norm(who);
        super::judge::alike(mine, who) <= 0.8 && names.iter().any(|n| n.chars().count() >= 2 && whole.contains(n.as_str())) && !names.iter().any(|n| super::judge::alone(n, who))
    }).map(|x| ("lyrics", x.0)));
    bad.iter().try_for_each(|(kind, key)| db.execute("UPDATE x_item SET due=1,tries=0 WHERE kind=? AND key=? AND by IS NOT 'user'", [*kind, key]).map(drop))
}

/// 比對規則的版本；改到會多配或少配時加一。
const RULES: &str = "4";

impl Store {
    /// 壞掉的檔案改名留著，手動配對從它和備份找回來；其他的都能再抓。
    pub fn open(library: &Path) -> Result<Self> {
        let path = path_for(library);
        let make = || -> rusqlite::Result<Connection> {
            let db = Connection::open(&path)?;
            db.busy_timeout(Duration::from_secs(30))?;
            db.query_row("PRAGMA journal_mode=WAL", [], |_| Ok(()))?;
            db.execute_batch(&format!("PRAGMA synchronous=NORMAL; {}", schema("main")))?;
            // 音樂庫的清單都會讀 x_art，它壞了整個音樂庫都打不開，所以先檢查。這張表很小，不會拖慢啟動
            let state: String = db.query_row("PRAGMA quick_check(x_art)", [], |r| r.get(0))?;
            if state != "ok" {
                return Err(rusqlite::Error::SqliteFailure(rusqlite::ffi::Error::new(rusqlite::ffi::SQLITE_CORRUPT), Some(state)));
            }
            Ok(db)
        };
        let db = make().or_else(|e| {
            crate::log(&format!("外部資料庫無法開啟：{e}"));
            // 只有真的壞掉才換新的；被別的程式鎖住、磁碟滿了都不能丟掉使用者選過的，這次先放記憶體
            if matches!(e.sqlite_error_code(), Some(ErrorCode::NotADatabase | ErrorCode::DatabaseCorrupt)) {
                crate::backup::mend::external(library)?;
                return make().map_err(err);
            }
            let db = Connection::open_in_memory().map_err(err)?;
            db.execute_batch(&schema("main")).map_err(err)?;
            Ok::<_, String>(db)
        })?;
        let me = Self { db: Mutex::new(db) };
        // 0.3 把對方忙線算成這一筆失敗，會隔很久才再試；沒對上的專輯與人物用新的規則再比一次，作品照新的規則再認一次並補上系列
        let was = me.meta("rules");
        if was.as_deref() != Some(RULES) {
            // 3 到 4 只改了同名的動畫怎麼選，沒配到的專輯與人物不必跟著全部重查，那要好幾個小時
            let what = if was.as_deref() == Some("3") { "kind='anime' AND state='ok'" } else { "state='todo' OR (kind IN ('album','person') AND state='none') OR (kind IN ('anime','work') AND state='ok')" };
            me.with(|db| db.execute(&format!("UPDATE x_item SET due=1,tries=0 WHERE by IS NOT 'user' AND ({what})"), []).map(drop))?;
            // 有壞掉的內容時整理不了，不能因此整個打不開；沒整理到的平常更新時還會再看
            for tidy in [tidy_aliases as fn(&Connection) -> _, doubt] {
                let _ = me.with(tidy).map_err(|e| crate::log(&format!("整理外部資料失敗：{e}")));
            }
            me.set_meta("rules", RULES)?;
        }
        Ok(me)
    }

    pub fn with<T>(&self, f: impl FnOnce(&Connection) -> rusqlite::Result<T>) -> Result<T> {
        f(&lock(&self.db)).map_err(err)
    }

    /// 這個人唱的、沒找到的歌詞排進去再查一次；歌詞的鍵是「歌名|演出者|長度」。
    pub(crate) fn retry_lyrics(&self, person: &str) -> Result<()> {
        self.with(|db| db.prepare_cached("UPDATE x_item SET due=1 WHERE kind='lyrics' AND state='none' AND by IS NOT 'user' AND instr(key,'|'||?||'|')>0")?.execute([person]).map(drop))
    }

    pub fn get(&self, kind: &str, key: &str) -> Option<Item> {
        get(&lock(&self.db), kind, key).ok().flatten()
    }

    /// 存一筆結果。使用者選過的只有使用者自己（或同一筆的更新）能改。
    pub fn put(&self, kind: &str, key: &str, new: &Item) -> Result<bool> {
        self.with(|db| put(db, kind, key, new))
    }

    /// 這次沒查成，已有的資料留著；越試隔越久。`busy` 是對方忙線，很快就值得再試。
    pub fn later(&self, kind: &str, key: &str, busy: bool) -> Result<()> {
        let step = if busy { 120.0 } else { 3600.0 };
        self.with(|db| {
            db.execute("INSERT INTO x_item(kind,key,state,due,tries) VALUES(?1,?2,'todo',?3,1) ON CONFLICT(kind,key) DO UPDATE SET
                tries=COALESCE(tries,0)+1, due=?3+?4*MIN(1<<MIN(COALESCE(tries,0),10),720)", params![kind, key, now() + step / 2.0, step])?;
            Ok(())
        })
    }

    /// 還沒有的話排進去等著做；已經在試的不重算次數。
    pub fn want(&self, kind: &str, key: &str) -> Result<()> {
        self.with(|db| db.execute("INSERT OR IGNORE INTO x_item(kind,key,state,due,tries) VALUES(?,?,'todo',1,0)", [kind, key]).map(drop))
    }

    pub fn forget(&self, kind: &str, key: &str) -> Result<()> {
        self.with(|db| db.execute("DELETE FROM x_item WHERE kind=? AND key=?", [kind, key]).map(drop))
    }

    pub fn set_art(&self, key: &str, cover: Option<&str>) -> Result<()> {
        self.with(|db| match cover {
            Some(c) => db.execute("INSERT INTO x_art VALUES(?,?) ON CONFLICT(key) DO UPDATE SET cover=excluded.cover", [key, c]).map(drop),
            None => db.execute("DELETE FROM x_art WHERE key=?", [key]).map(drop),
        })?;
        self.fill_art(key)
    }

    pub fn fill_art(&self, key: &str) -> Result<()> {
        self.with(|db| fill(db, key))
    }

    /// 存 Bangumi 的封面，原本從它來的換下來。
    pub fn put_jacket(&self, key: &str, new: &Item) -> Result<bool> {
        self.with(|db| {
            let tx = rusqlite::Transaction::new_unchecked(db, rusqlite::TransactionBehavior::Immediate)?;
            tx.execute(&format!("{DROP_ART} AND key=?"), [key])?;
            let stored = put(&tx, "bgm:art", key, new)?;
            fill(&tx, key)?;
            tx.commit()?;
            Ok(stored)
        })
    }

    /// 清掉所有從 Bangumi 來的資料。圖檔的清單（`bgm:file`）留著，刪掉檔案之後才拿掉。
    pub fn wipe_bangumi(&self) -> Result<()> {
        self.with(|db| {
            let tx = rusqlite::Transaction::new_unchecked(db, rusqlite::TransactionBehavior::Immediate)?;
            tx.execute(DROP_ART, [])?;
            tx.execute("DELETE FROM x_item WHERE kind IN ('bgm:work','bgm:person','bgm:art')", [])?;
            tx.commit()
        })
    }

    /// 從 Bangumi 存下的圖檔裡，已經沒有專輯在用的。
    pub fn spare_jackets(&self) -> Result<Vec<String>> {
        self.with(|db| db.prepare_cached("SELECT key FROM x_item WHERE kind='bgm:file' AND key NOT IN (SELECT json_extract(data,'$.cover') FROM x_item WHERE kind='bgm:art' AND json_valid(data) AND json_extract(data,'$.cover') IS NOT NULL)")?.query_map([], |r| r.get(0))?.collect())
    }

    /// 某張專輯對應到的發行裡，這些人各是誰。
    pub fn set_hints(&self, src: &str, list: &[(String, String)]) -> Result<()> {
        let db = lock(&self.db);
        let run = || -> rusqlite::Result<()> {
            // 先讀後寫，理由同 `zone::plays`
            let tx = rusqlite::Transaction::new_unchecked(&db, rusqlite::TransactionBehavior::Immediate)?;
            let mut fresh = Vec::new();
            for (key, id) in list {
                if !tx.query_row("SELECT EXISTS(SELECT 1 FROM x_hint WHERE key=? AND ref=?)", [key, id], |r| r.get(0))? {
                    fresh.push(key);
                }
            }
            tx.execute("DELETE FROM x_hint WHERE src=?", [src])?;
            for (key, id) in list {
                tx.execute("INSERT OR IGNORE INTO x_hint VALUES(?,?,?)", [key, id, src])?;
            }
            // 只靠名字查不到的人，現在有了新線索，再查一次
            for key in fresh {
                tx.execute("UPDATE x_item SET due=0 WHERE kind='person' AND key=? AND state='none'", [key])?;
            }
            tx.commit()
        };
        run().map_err(err)
    }

    /// 從已對應的專輯得知的編號；不同專輯說法不一時當作不知道。
    pub fn hint(&self, key: &str) -> Option<String> {
        self.with(|db| {
            let mut q = db.prepare_cached("SELECT ref FROM x_hint WHERE key=? GROUP BY ref LIMIT 2")?;
            let all: Vec<String> = q.query_map([key], |r| r.get(0))?.collect::<rusqlite::Result<_>>()?;
            Ok((all.len() == 1).then(|| all[0].clone()))
        }).ok().flatten()
    }

    pub fn meta(&self, k: &str) -> Option<String> {
        self.with(|db| db.query_row("SELECT v FROM x_meta WHERE k=?", [k], |r| r.get(0)).optional()).ok().flatten()
    }

    pub fn set_meta(&self, k: &str, v: &str) -> Result<()> {
        self.with(|db| db.execute("INSERT INTO x_meta VALUES(?,?) ON CONFLICT(k) DO UPDATE SET v=excluded.v", [k, v]).map(drop))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn it(state: &str, id: &str, by: &str) -> Item {
        Item { state: state.into(), id: id.into(), by: by.into(), data: json!({"x": 1}), ..Default::default() }
    }

    #[test]
    fn user_choice_is_never_overwritten() {
        let tmp = tempfile::tempdir().unwrap();
        let s = Store::open(&tmp.path().join("library.db")).unwrap();
        assert!(s.put("album", "a", &it("ok", "1", "auto")).unwrap());
        assert!(s.put("album", "a", &it("ok", "2", "auto")).unwrap());
        assert!(s.put("album", "a", &it("off", "", "user")).unwrap());
        assert!(!s.put("album", "a", &it("ok", "3", "auto")).unwrap());
        assert_eq!(s.get("album", "a").unwrap().state, "off");
        assert!(s.put("album", "a", &it("ok", "4", "user")).unwrap());
        s.later("album", "a", false).unwrap(); // 更新失敗也不會動到選擇
        let x = s.get("album", "a").unwrap();
        assert_eq!((x.state.as_str(), x.id.as_str(), x.by.as_str(), x.tries), ("ok", "4", "user", 1));
    }

    #[test]
    fn hints_need_agreement() {
        let tmp = tempfile::tempdir().unwrap();
        let s = Store::open(&tmp.path().join("library.db")).unwrap();
        let h = |k: &str, r: &str| vec![(k.to_string(), r.to_string())];
        s.set_hints("甲", &h("p", "1")).unwrap();
        s.set_hints("乙", &h("p", "1")).unwrap();
        assert_eq!(s.hint("p").as_deref(), Some("1"));
        s.set_hints("乙", &h("p", "2")).unwrap();
        assert_eq!(s.hint("p"), None);
    }

    #[test]
    fn broken_file_does_not_block_the_library() {
        let tmp = tempfile::tempdir().unwrap();
        let lib = tmp.path().join("library.db");
        std::fs::write(path_for(&lib), "不是資料庫".repeat(500)).unwrap();
        let db = crate::library::connect(&lib).unwrap();
        assert!(crate::library::albums(&db).unwrap().is_empty());
        drop(db);
        Store::open(&lib).unwrap().set_meta("a", "b").unwrap();
        assert!(std::fs::read_dir(tmp.path()).unwrap().flatten().any(|f| f.file_name().to_string_lossy().starts_with("external.db.bad")));
    }

    /// 音樂庫那邊正在寫入時，線索要排隊等，不是立刻失敗。
    #[test]
    fn hints_wait_for_other_writers() {
        use std::sync::atomic::{AtomicBool, Ordering};
        let tmp = tempfile::tempdir().unwrap();
        let lib = tmp.path().join("library.db");
        let (store, stop) = (Store::open(&lib).unwrap(), AtomicBool::new(false));
        let bad = std::thread::scope(|s| {
            s.spawn(|| {
                let db = crate::library::connect(&lib).unwrap();
                while !stop.load(Ordering::SeqCst) {
                    db.execute("INSERT OR REPLACE INTO x_art VALUES('a','b')", []).unwrap();
                }
            });
            let list: Vec<(String, String)> = (0..300).map(|i| (format!("人{i}"), "p".into())).collect();
            let bad: Vec<String> = (0..60).filter_map(|i| store.set_hints(&format!("專輯{i}"), &list).err()).collect();
            stop.store(true, Ordering::SeqCst);
            bad
        });
        assert!(bad.is_empty(), "{} 次失敗：{}", bad.len(), bad[0]);
    }
}
