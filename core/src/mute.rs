//! 電台不播的歌、專輯與人物。只管 Rondo 自己挑的歌（電台、佇列播完後接的電台、每日推薦、很久沒聽），使用者自己點來播的不受影響。
//!
//! - 歌沿用「少播」的紀錄（`taste` 的 -1），所以其他版本也一起不選。
//! - 專輯把裡面每一首的路徑記在 `lb_mute`，再看哪幾張有一半以上的歌記著。檔案改名、搬家、由副本接手時，有 `path` 欄的表會一起改
//!   （`sync::follow`，0.8.0 也會），專輯改名、換鍵時不必另外處理。多片套裝看整套、各版本看全部：有一張記著就都不播。
//! - 人物用文字鍵記在 `lb_mute_who`；合併或拆開過的，用的時候才換成現在的人，取消合併就回到原本那位。
use crate::export::{iso, song, Exported};
use crate::library::{self as lib, Result};
use crate::names;
use crate::{discs, edit, editions};
use rusqlite::{params, Connection, OptionalExtension};
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};

pub const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS lb_mute(path TEXT PRIMARY KEY, at REAL) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS lb_mute_who(key TEXT PRIMARY KEY, at REAL) WITHOUT ROWID;
";

fn err(e: impl std::fmt::Display) -> String {
    e.to_string()
}

fn all<T>(db: &Connection, sql: &str, p: impl rusqlite::Params, f: impl FnMut(&rusqlite::Row) -> rusqlite::Result<T>) -> Result<Vec<T>> {
    let mut q = db.prepare_cached(sql).map_err(err)?;
    let r = q.query_map(p, f).map_err(err)?.collect::<rusqlite::Result<_>>();
    r.map_err(err)
}

fn run(db: &Connection, sql: &str, p: impl rusqlite::Params) -> Result<()> {
    db.prepare_cached(sql).map_err(err)?.execute(p).map(drop).map_err(err)
}

const IN: &str = "IN (SELECT value FROM json_each(?1))";

/// 不播，或取消。`kind` 是 track、album、person。已經不在音樂庫裡時是 `false`。
pub fn set(db: &Connection, kind: &str, id: i64, on: bool) -> Result<bool> {
    let sql = match kind {
        "track" => "SELECT path FROM tracks WHERE id=?",
        "album" => "SELECT key FROM albums WHERE id=? AND n>0",
        "person" => "SELECT key FROM people WHERE id=? AND n>0",
        _ => return Ok(false),
    };
    let key: Option<String> = db.prepare_cached(sql).map_err(err)?.query_row([id], |r| r.get(0)).optional().map_err(err)?;
    let Some(key) = key else { return Ok(false) };
    let tx = db.unchecked_transaction().map_err(err)?;
    match (kind, on) {
        ("track", true) => lib::rate(&tx, id, -1)?,
        ("track", false) => {
            lib::rate(&tx, id, 0)?;
            // 從不播的專輯搬出來的那一首；還在裡面的，要取消的是整張
            if strays(&tx, f64::MAX, &albums(&tx, f64::MAX)?)?.iter().any(|x| x.0 == id) {
                run(&tx, "DELETE FROM lb_mute WHERE path=?", [&key])?;
            }
        }
        ("album", _) => {
            let ids = json!(discs::every(&tx, &editions::members(&tx, id)?)?).to_string();
            if on {
                run(&tx, &format!("INSERT INTO lb_mute SELECT path,?2 FROM tracks WHERE album_id {IN} ON CONFLICT(path) DO UPDATE SET at=excluded.at"), params![ids, lib::now()])?;
            } else {
                run(&tx, &format!("DELETE FROM lb_mute WHERE path IN (SELECT path FROM tracks WHERE album_id {IN})"), [ids])?;
            }
        }
        (_, true) => run(&tx, "INSERT OR REPLACE INTO lb_mute_who VALUES(?,?)", params![key, lib::now()])?,
        (_, false) => {
            for (old, at) in all(&tx, "SELECT key,at FROM lb_mute_who", [], |r| Ok((r.get::<_, String>(0)?, r.get::<_, f64>(1)?)))? {
                let now = current(&tx, &old)?;
                if now.contains(&key) {
                    run(&tx, "DELETE FROM lb_mute_who WHERE key=?", [&old])?;
                    // 拆成好幾位的，其他人照舊
                    for k in now.iter().filter(|k| **k != key) {
                        run(&tx, "INSERT OR IGNORE INTO lb_mute_who VALUES(?,?)", params![k, at])?;
                    }
                }
            }
        }
    }
    tx.commit().map_err(err)?;
    Ok(true)
}

/// 這個人現在是誰：拆開的是每一位，合併的是對方。
fn current(db: &Connection, key: &str) -> Result<Vec<String>> {
    let split: Option<String> = db.prepare_cached("SELECT value FROM lb_edit WHERE kind='person' AND key=? AND field='split'").map_err(err)?.query_row([key], |r| r.get(0)).optional().map_err(err)?;
    let parts: Option<Vec<String>> = split.and_then(|s| serde_json::from_str(&s).ok());
    parts.map_or_else(|| vec![key.to_string()], |l| l.iter().map(|n| names::key(n)).collect()).iter().map(|k| edit::current(db, k)).collect()
}

/// 不播的專輯 → 什麼時候按的。每一片、每個版本都列；`until` 之後按的不算。
fn albums(db: &Connection, until: f64) -> Result<HashMap<i64, f64>> {
    let own = all(db, "SELECT t.album_id,MAX(m.at) FROM lb_mute m CROSS JOIN files f ON f.path=m.path CROSS JOIN tracks t ON t.id=f.id JOIN albums a ON a.id=t.album_id WHERE m.at<? GROUP BY t.album_id HAVING COUNT(*)*2>a.n",
        [until], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, f64>(1)?)))?;
    if own.is_empty() {
        return Ok(HashMap::new());
    }
    let (homes, hidden) = (discs::homes(db)?, editions::hidden(db)?);
    let top = |id: i64| { let id = homes.get(&id).copied().unwrap_or(id); hidden.get(&id).copied().unwrap_or(id) };
    let mut at: HashMap<i64, f64> = HashMap::new();
    for (id, t) in &own {
        let e = at.entry(top(*id)).or_insert(*t);
        *e = e.max(*t);
    }
    Ok(own.iter().map(|x| &x.0).chain(at.keys()).chain(homes.keys()).chain(hidden.keys()).filter_map(|id| Some((*id, *at.get(&top(*id))?))).collect())
}

/// 記著、但所在的專輯沒有不播的：從那張搬出來的歌。
fn strays(db: &Connection, until: f64, albums: &HashMap<i64, f64>) -> Result<Vec<(i64, f64)>> {
    Ok(all(db, "SELECT t.id,m.at,t.album_id FROM lb_mute m CROSS JOIN files f ON f.path=m.path CROSS JOIN tracks t ON t.id=f.id WHERE m.at<?", [until], |r| Ok((r.get(0)?, r.get(1)?, r.get::<_, i64>(2)?)))?
        .into_iter().filter(|x| !albums.contains_key(&x.2)).map(|x| (x.0, x.1)).collect())
}

/// 不播的人物 → 什麼時候按的。
fn people(db: &Connection, until: f64) -> Result<HashMap<i64, f64>> {
    let mut out: HashMap<i64, f64> = HashMap::new();
    for (key, at) in all(db, "SELECT key,at FROM lb_mute_who WHERE at<?", [until], |r| Ok((r.get::<_, String>(0)?, r.get::<_, f64>(1)?)))? {
        for k in current(db, &key)? {
            let id: Option<i64> = db.prepare_cached("SELECT id FROM people WHERE key=? AND n>0").map_err(err)?.query_row([k], |r| r.get(0)).optional().map_err(err)?;
            if let Some(id) = id {
                let e = out.entry(id).or_insert(at);
                *e = e.max(at);
            }
        }
    }
    Ok(out)
}

/// 電台不選的每一首；`until` 之後按的不算。人物是掛著他名字的每一首（演出、角色、作詞、作曲、編曲），和人物頁列的相同。
pub fn tracks(db: &Connection, until: f64) -> Result<HashSet<i64>> {
    let id = |r: &rusqlite::Row| r.get::<_, i64>(0);
    let mut out: HashSet<i64> = all(db, "SELECT t.id FROM taste s CROSS JOIN files f ON f.path=s.path CROSS JOIN tracks t ON t.id=f.id WHERE s.v<0 AND s.at<?", [until], id)?.into_iter().collect();
    let albums = albums(db, until)?;
    out.extend(strays(db, until, &albums)?.into_iter().map(|x| x.0));
    let list = |m: HashMap<i64, f64>| json!(m.into_keys().collect::<Vec<_>>()).to_string();
    if !albums.is_empty() {
        out.extend(all(db, &format!("SELECT id FROM tracks WHERE album_id {IN}"), [list(albums)], id)?);
    }
    let people = people(db, until)?;
    if !people.is_empty() {
        out.extend(all(db, &format!("SELECT track_id FROM credits WHERE person_id {IN} UNION SELECT track_id FROM credits WHERE char_id {IN}"), [list(people)], id)?);
    }
    Ok(out)
}

/// 設了哪些，新的在前。專輯的 `ids` 是每一片、每個版本：在哪一張上面都要能取消。
pub fn view(db: &Connection) -> Result<Value> {
    let (every, who) = (albums(db, f64::MAX)?, people(db, f64::MAX)?);
    let mut songs: HashMap<i64, f64> = strays(db, f64::MAX, &every)?.into_iter().collect();
    songs.extend(all(db, "SELECT t.id,s.at FROM taste s CROSS JOIN files f ON f.path=s.path CROSS JOIN tracks t ON t.id=f.id WHERE s.v<0", [], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, f64>(1)?)))?);
    let newest = |at: &HashMap<i64, f64>, mut l: Vec<Value>| {
        let of = |x: &Value| x["id"].as_i64().and_then(|i| at.get(&i)).copied().unwrap_or(0.0);
        l.sort_by(|a, b| of(b).total_cmp(&of(a)).then_with(|| a["id"].as_i64().cmp(&b["id"].as_i64())));
        l
    };
    let read = |sql: &str, at: &HashMap<i64, f64>| lib::rows(db, sql, vec![json!(at.keys().collect::<Vec<_>>()).to_string().into()]);
    let songs = newest(&songs, read(&format!("SELECT t.id,t.title name,t.artist by,COALESCE(d.main,t.album_id) album FROM tracks t LEFT JOIN lb_disc d ON d.album_id=t.album_id WHERE t.id {IN}"), &songs)?);
    let mut shown = Vec::new();
    for mut a in newest(&every, lib::albums_by_id(db, &every.keys().copied().collect::<Vec<_>>())?) {
        let id = a["id"].as_i64().unwrap_or_default();
        let unit = editions::members(db, id)?;
        if unit[0] == id {
            shown.push(json!({"id": id, "name": a["title"].take(), "by": a["artist"].take(), "ids": discs::every(db, &unit)?}));
        }
    }
    let people = newest(&who, read(&format!("SELECT id,name FROM people WHERE id {IN}"), &who)?);
    Ok(json!({"songs": songs, "albums": shown, "people": people}))
}

/// 匯出：歌在「多播、少播」裡，這裡是專輯與人物。
pub fn export(db: &Connection) -> Result<Exported> {
    // 還沒用新版開過的資料庫沒有這兩張表
    if !db.table_exists(None, "lb_mute").map_err(err)? {
        return Ok(Exported::Json(json!({"tracks": [], "people": []})));
    }
    let of = |sql: String| all(db, &sql, [], |r| Ok((r.get::<_, String>(0)?, r.get::<_, Option<String>>(1)?, r.get::<_, Option<String>>(2)?)));
    let tracks = of(format!("SELECT path,NULL,{} FROM lb_mute WHERE path>=char(3) ORDER BY path", iso("at")))?.into_iter().map(|(path, _, at)| {
        let mut s = song(db, &path)?;
        s["at"] = json!(at);
        Ok(s)
    }).collect::<Result<Vec<_>>>()?;
    let people: Vec<Value> = of(format!("SELECT m.key,p.name,{} FROM lb_mute_who m LEFT JOIN people p ON p.key=m.key ORDER BY m.at,m.key", iso("m.at")))?.into_iter().map(|(key, name, at)| json!({"key": key, "name": name, "at": at})).collect();
    Ok(Exported::Json(json!({"tracks": tracks, "people": people})))
}
