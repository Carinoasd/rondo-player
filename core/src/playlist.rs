//! 播放清單與標籤。
//!
//! 清單記的是「歌」（`pl_song`），不是檔案編號：檔案移走、改名後，掃描時依內容找回；找不到的留著，檔案回來就恢復。
//! 專輯與人物的標籤用它們的鍵。表格都以 `pl_` 開頭，不動原有的表。
use crate::export::{iso, Exported, List};
use crate::discs;
use crate::import::{Books, Hit, Row};
use crate::library::{self as lib, Result};
use crate::rule::{self, Rule};
use crate::text::{norm, strip};
use rusqlite::types::Value as Sql;
use rusqlite::{params, Connection, OptionalExtension, Transaction, TransactionBehavior};
use serde_json::{json, Map, Value};
use std::collections::{HashMap, HashSet};
use std::path::Path;

pub const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS pl_song(id INTEGER PRIMARY KEY, path TEXT UNIQUE, title TEXT, artist TEXT, album TEXT, disc INT, no INT, dur REAL, size INT, at REAL, lost REAL);
CREATE TABLE IF NOT EXISTS pl_not(song INT NOT NULL, path TEXT NOT NULL, PRIMARY KEY(song,path)) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS pl_list(id INTEGER PRIMARY KEY AUTOINCREMENT, name TEXT NOT NULL, rule TEXT, at REAL, changed REAL, gone REAL, batch INT);
CREATE TABLE IF NOT EXISTS pl_item(id INTEGER PRIMARY KEY AUTOINCREMENT, list INT NOT NULL, song INT NOT NULL, pos INT NOT NULL, gone REAL);
CREATE TABLE IF NOT EXISTS pl_tag(id INTEGER PRIMARY KEY AUTOINCREMENT, name TEXT NOT NULL, key TEXT NOT NULL, at REAL, gone REAL);
CREATE TABLE IF NOT EXISTS pl_tagged(tag INT NOT NULL, kind TEXT NOT NULL, key TEXT NOT NULL, name TEXT, at REAL, PRIMARY KEY(tag,kind,key)) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS pl_via(tag INT NOT NULL, key TEXT NOT NULL, src TEXT NOT NULL, PRIMARY KEY(src,tag,key)) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS pl_album(key TEXT NOT NULL, song INT NOT NULL, PRIMARY KEY(key,song)) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS pl_batch(id INTEGER PRIMARY KEY AUTOINCREMENT, at REAL, name TEXT);
CREATE INDEX IF NOT EXISTS pl_item_list ON pl_item(list,gone,pos,id,song);
CREATE INDEX IF NOT EXISTS pl_item_song ON pl_item(song);
CREATE INDEX IF NOT EXISTS pl_tagged_key ON pl_tagged(kind,key);
CREATE INDEX IF NOT EXISTS pl_genre ON files(CASE WHEN json_valid(tags,2) THEN tags->>'$.genre' END);
";

/// 一份清單最多幾首。
pub const MOST: usize = 100_000;
/// 刪掉的東西留多久可以復原。
const KEEP: f64 = 30.0 * 86400.0;
const SEEN: &str = "pl_seen";

fn err(e: impl std::fmt::Display) -> String {
    e.to_string()
}

/// 寫入都先取得寫入權：先讀再寫時，掃描剛好寫完的話會直接失敗，等也沒有用。
pub fn change<T>(db: &Connection, f: impl FnOnce(&Connection) -> Result<T>) -> Result<T> {
    let tx = Transaction::new_unchecked(db, TransactionBehavior::Immediate).map_err(err)?;
    let r = f(&tx)?;
    tx.commit().map_err(err)?;
    Ok(r)
}

fn run(db: &Connection, sql: &str, p: impl rusqlite::Params) -> Result<usize> {
    db.prepare_cached(sql).map_err(err)?.execute(p).map_err(err)
}

fn one<T: rusqlite::types::FromSql>(db: &Connection, sql: &str, p: impl rusqlite::Params) -> Result<Option<T>> {
    db.prepare_cached(sql).map_err(err)?.query_row(p, |r| r.get(0)).optional().map_err(err)
}

fn all<T>(db: &Connection, sql: &str, p: impl rusqlite::Params, f: impl FnMut(&rusqlite::Row) -> rusqlite::Result<T>) -> Result<Vec<T>> {
    let mut q = db.prepare_cached(sql).map_err(err)?;
    let r = q.query_map(p, f).map_err(err)?.collect::<rusqlite::Result<_>>();
    r.map_err(err)
}

fn array(ids: &[i64]) -> String {
    json!(ids).to_string()
}

/// 名稱：去掉前後空白與控制字元，太長就截斷；空的不收。
pub fn name(s: &str) -> Option<String> {
    let s: String = s.chars().map(|c| if c.is_control() { ' ' } else { c }).take(400).collect();
    let s: String = strip(&s).chars().take(200).collect();
    (!s.is_empty()).then_some(s)
}

// ---------- 歌 ----------

const SONG: &str = "INSERT INTO pl_song(path,title,artist,album,disc,no,dur,size,at) SELECT t.path,t.title,t.artist,a.title,t.disc,t.no,t.dur,f.size,?2
    FROM tracks t JOIN albums a ON a.id=t.album_id JOIN files f ON f.id=t.id WHERE t.id=?1 ON CONFLICT(path) DO UPDATE SET path=excluded.path RETURNING id";

/// 曲目對應的歌，沒有就建立；不在音樂庫裡的略過。
pub(crate) fn songs(db: &Connection, tracks: &[i64]) -> Result<Vec<i64>> {
    let now = lib::now();
    let mut known: HashMap<i64, Option<i64>> = HashMap::new();
    let mut out = Vec::with_capacity(tracks.len());
    for t in tracks {
        let s = match known.get(t) {
            Some(s) => *s,
            None => *known.entry(*t).or_insert(one(db, SONG, params![t, now])?),
        };
        out.extend(s);
    }
    Ok(out)
}

/// 匯入時還找不到的歌。以後加入音樂庫就會自動接上。
#[derive(Clone, Debug, Default)]
pub struct Ghost {
    pub path: String,
    pub title: String,
    pub artist: String,
    pub album: String,
    pub disc: Option<i64>,
    pub no: Option<i64>,
    pub dur: Option<f64>,
    /// 使用者說不是的檔案，以後也不接
    pub not: Vec<String>,
}

fn ghost(db: &Connection, g: &Ghost) -> Result<i64> {
    // 別的系統的完整路徑也記，以後靠它找；相對的不記，兩份清單會撞在一起
    let away = g.path.starts_with(['/', '\\']) || g.path.as_bytes().get(1) == Some(&b':');
    let path = if Path::new(&g.path).is_absolute() { Some(lib::normpath(&g.path)) } else { away.then(|| g.path.clone()) };
    // 自己的路徑也被說不是，就不能記，不然馬上又是那個檔案
    let path = path.filter(|p| !g.not.contains(p));
    let old = match &path { Some(p) => one(db, "SELECT id FROM pl_song WHERE path=?", [p])?, None => None };
    let id = if let Some(id) = old { id } else {
        run(db, "INSERT INTO pl_song(path,title,artist,album,disc,no,dur,at,lost) VALUES(?,?,?,?,?,?,?,?,0)", params![path, g.title, g.artist, g.album, g.disc, g.no, g.dur, lib::now()])?;
        db.last_insert_rowid()
    };
    for p in &g.not {
        run(db, "INSERT OR IGNORE INTO pl_not VALUES(?,?)", params![id, p])?;
    }
    Ok(id)
}

// ---------- 清單 ----------

pub enum Add {
    Track(i64),
    Ghost(Ghost),
}

pub fn create(db: &Connection, title: &str, rule: Option<&Rule>, batch: Option<i64>) -> Result<i64> {
    let now = lib::now();
    run(db, "INSERT INTO pl_list(name,rule,at,changed,batch) VALUES(?,?,?,?,?)", params![title, rule.map(|r| r.json().to_string()), now, now, batch])?;
    Ok(db.last_insert_rowid())
}

/// 清單的名稱與條件；刪掉的不算。
pub fn head(db: &Connection, id: i64) -> Result<Option<(String, Option<Rule>)>> {
    let r: Option<(String, Option<String>)> = db.prepare_cached("SELECT name,rule FROM pl_list WHERE id=? AND gone IS NULL").map_err(err)?
        .query_row([id], |r| Ok((r.get(0)?, r.get(1)?))).optional().map_err(err)?;
    r.map(|(n, r)| Ok((n, r.map(|r| Rule::parse(&serde_json::from_str(&r).map_err(err)?)).transpose()?))).transpose()
}

fn touch(db: &Connection, id: i64) -> Result<()> {
    run(db, "UPDATE pl_list SET changed=? WHERE id=?", params![lib::now(), id]).map(drop)
}

pub fn rename(db: &Connection, id: i64, to: &str) -> Result<()> {
    run(db, "UPDATE pl_list SET name=? WHERE id=?", params![to, id]).map(drop)
}

pub fn set_rule(db: &Connection, id: i64, r: &Rule) -> Result<()> {
    run(db, "UPDATE pl_list SET rule=?,changed=? WHERE id=? AND rule IS NOT NULL", params![r.json().to_string(), lib::now(), id]).map(drop)
}

/// 刪除與復原；真正清掉在三十天後。
pub fn delete(db: &Connection, id: i64, on: bool) -> Result<()> {
    run(db, "UPDATE pl_list SET gone=? WHERE id=?", params![on.then(lib::now), id]).map(drop)
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Dup {
    Ask,
    Skip,
    All,
}

#[derive(Debug, PartialEq, Eq)]
pub struct Added {
    pub added: usize,
    pub dups: usize,
}

/// 加到最後面。`Ask` 時只要有一首重複就什麼都不加，由使用者決定。
pub fn add(db: &Connection, list: i64, what: &[Add], dup: Dup) -> Result<Added> {
    let mut new = Vec::with_capacity(what.len());
    let mut run_of = Vec::new();
    for a in what {
        match a {
            Add::Track(t) => run_of.push(*t),
            Add::Ghost(g) => {
                new.extend(songs(db, &std::mem::take(&mut run_of))?);
                new.push(ghost(db, g)?);
            }
        }
    }
    new.extend(songs(db, &run_of)?);
    let have: Vec<i64> = all(db, "SELECT song FROM pl_item WHERE list=? AND gone IS NULL", [list], |r| r.get(0))?;
    let mut seen: HashSet<i64> = have.iter().copied().collect();
    let fresh: Vec<i64> = new.iter().copied().filter(|s| seen.insert(*s)).collect();
    let dups = new.len() - fresh.len();
    let take = match dup {
        Dup::Ask if dups > 0 => return Ok(Added { added: 0, dups }),
        Dup::Skip => fresh,
        _ => new,
    };
    if have.len() + take.len() > MOST {
        return Err(format!("一份清單最多 {MOST} 首"));
    }
    let mut pos: i64 = one(db, "SELECT COALESCE(MAX(pos),0) FROM pl_item WHERE list=?", [list])?.unwrap_or(0);
    let mut q = db.prepare_cached("INSERT INTO pl_item(list,song,pos) VALUES(?,?,?)").map_err(err)?;
    for s in &take {
        pos += 1;
        q.execute([list, *s, pos]).map_err(err)?;
    }
    touch(db, list)?;
    Ok(Added { added: take.len(), dups })
}

/// 拿掉或放回幾個項目；位置還留著，放回去就在原處。
pub fn remove(db: &Connection, list: i64, items: &[i64], on: bool) -> Result<()> {
    run(db, "UPDATE pl_item SET gone=?1 WHERE list=?2 AND (gone IS NULL)=?4 AND id IN (SELECT value FROM json_each(?3))", params![on.then(lib::now), list, array(items), on])?;
    touch(db, list)
}

/// 把幾個項目移到 `before` 前面，沒有指定就移到最後；彼此的順序不變。
pub fn reorder(db: &Connection, list: i64, items: &[i64], before: Option<i64>) -> Result<()> {
    // 拿掉的也一起排，放回來時才會在原本的鄰居旁邊
    let old: Vec<i64> = all(db, "SELECT id FROM pl_item WHERE list=? ORDER BY pos,id", [list], |r| r.get(0))?;
    let go: HashSet<i64> = items.iter().copied().collect();
    let at = before.filter(|b| old.contains(b)).map(|b| old.iter().take_while(|i| **i != b).filter(|i| !go.contains(i)).count());
    let (moved, mut rest): (Vec<i64>, Vec<i64>) = old.iter().partition(|i| go.contains(i));
    let at = match (at, before) {
        (Some(n), _) => n,
        (None, None) => rest.len(),
        (None, Some(_)) => return Err("清單已經變動，請再試一次".into()),
    };
    rest.splice(at..at, moved);
    let mut q = db.prepare_cached("UPDATE pl_item SET pos=?1 WHERE id=?2 AND pos<>?1").map_err(err)?;
    for (n, id) in rest.iter().enumerate() {
        q.execute([n as i64 + 1, *id]).map_err(err)?;
    }
    touch(db, list)
}

/// 依曲目的資料重新排一次，之後就固定不動；找不到的歌留在最後。回傳原本的順序，復原用。
pub fn sort(db: &Connection, list: i64, by: &str, desc: bool) -> Result<Vec<i64>> {
    let old = items(db, list)?;
    let order = rule::sorted(db, &old.iter().map(|i| i.1).filter(|t| *t != 0).collect::<Vec<_>>(), by, desc)?.ok_or("不認得的排法")?;
    let rank: HashMap<i64, usize> = order.into_iter().enumerate().map(|(n, t)| (t, n)).collect();
    let mut new = old.clone();
    new.sort_by_key(|i| rank.get(&i.1).copied().unwrap_or(usize::MAX));
    arrange(db, list, &new.iter().map(|i| i.0).collect::<Vec<_>>())?;
    Ok(old.into_iter().map(|i| i.0).collect())
}

/// 照給的順序排；沒提到的（別處剛加進來的）留在最後。
pub fn arrange(db: &Connection, list: i64, order: &[i64]) -> Result<()> {
    let rank: HashMap<i64, usize> = order.iter().enumerate().map(|(n, i)| (*i, n)).collect();
    let mut all: Vec<i64> = all(db, "SELECT id FROM pl_item WHERE list=? ORDER BY pos,id", [list], |r| r.get(0))?;
    all.sort_by_key(|i| rank.get(i).copied().unwrap_or(usize::MAX));
    let mut q = db.prepare_cached("UPDATE pl_item SET pos=?1 WHERE id=?2 AND pos<>?1").map_err(err)?;
    for (n, id) in all.iter().enumerate() {
        q.execute([n as i64 + 1, *id]).map_err(err)?;
    }
    touch(db, list)
}

/// 重複的歌，一組一組列出來。`same` 是同一個檔案；其他的只是曲名、演出者相同而且長度差不多，可能是不同版本。
pub fn dups(db: &Connection, list: i64) -> Result<Vec<Value>> {
    let rows = all(db, "SELECT i.id,i.song,COALESCE(s.title,''),COALESCE(s.artist,''),COALESCE(s.album,''),COALESCE(s.dur,0.0) FROM pl_item i JOIN pl_song s ON s.id=i.song WHERE i.list=? AND i.gone IS NULL ORDER BY i.pos,i.id", [list],
        |r| Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?, r.get::<_, String>(2)?, r.get::<_, String>(3)?, r.get::<_, String>(4)?, r.get::<_, f64>(5)?)))?;
    let mut by: HashMap<(String, String), Vec<usize>> = HashMap::new();
    for (n, r) in rows.iter().enumerate() {
        // 沒有曲名的只能靠檔案認
        let k = if r.2.is_empty() { (format!("\0{}", r.1), String::new()) } else { (norm(&r.2), norm(&r.3)) };
        by.entry(k).or_default().push(n);
    }
    let mut out: Vec<Vec<usize>> = Vec::new();
    for mut l in by.into_values().filter(|l| l.len() > 1) {
        l.sort_by(|a, b| rows[*a].5.total_cmp(&rows[*b].5));
        let mut run: Vec<usize> = Vec::new();
        for n in l {
            if run.last().is_some_and(|p| rows[n].5 - rows[*p].5 > 3.0) {
                out.push(std::mem::take(&mut run));
            }
            run.push(n);
        }
        out.push(run);
    }
    out.retain(|g| g.len() > 1);
    out.iter_mut().for_each(|g| g.sort_unstable());
    out.sort_unstable();
    Ok(out.into_iter().map(|g| {
        let mut seen = HashSet::new();
        json!({"title": rows[g[0]].2, "artist": rows[g[0]].3, "items": g.iter().map(|n| { let r = &rows[*n]; json!({"item": r.0, "no": n + 1, "album": r.4, "dur": r.5, "same": !seen.insert(r.1)}) }).collect::<Vec<_>>()})
    }).collect())
}

/// 「稍後播放」是一份普通的清單，只是聽過的歌會自己離開。被刪掉就重新建立一份，`name` 是那時取的名稱。
pub fn later(db: &Connection, tracks: &[i64], name: &str) -> Result<Added> {
    let old = lib::kv_get(db, LATER).and_then(|v| v.as_i64());
    let id = match old.map(|id| head(db, id)).transpose()?.flatten() {
        Some(_) => old.unwrap_or_default(),
        None => {
            let id = create(db, name, None, None)?;
            lib::kv_set(db, LATER, &json!(id))?;
            id
        }
    };
    add(db, id, &tracks.iter().map(|t| Add::Track(*t)).collect::<Vec<_>>(), Dup::Skip)
}

const LATER: &str = "later";

/// 聽完一首：從「稍後播放」拿掉。真的有拿掉才是 `true`。
pub fn heard(db: &Connection, track: i64) -> Result<bool> {
    one::<String>(db, "SELECT path FROM tracks WHERE id=?", [track])?.map_or(Ok(false), |p| heard_at(db, &p))
}

/// 同上，用檔案的位置；檔案現在不在也可以。
pub fn heard_at(db: &Connection, path: &str) -> Result<bool> {
    let Some(list) = lib::kv_get(db, LATER).and_then(|v| v.as_i64()) else { return Ok(false) };
    Ok(run(db, "UPDATE pl_item SET gone=? WHERE list=? AND gone IS NULL AND song IN (SELECT id FROM pl_song WHERE path=?)", params![lib::now(), list, path])? > 0)
}

/// 每個項目：編號、曲目編號（找不到是 0）、歌的編號。
fn items(db: &Connection, list: i64) -> Result<Vec<(i64, i64, i64)>> {
    all(db, "SELECT i.id,COALESCE(t.id,0),i.song FROM pl_item i JOIN pl_song s ON s.id=i.song LEFT JOIN files f ON f.path=s.path LEFT JOIN tracks t ON t.id=f.id
        WHERE i.list=? AND i.gone IS NULL ORDER BY i.pos,i.id", [list], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
}

/// 可以播的曲目，依清單的順序；清單不存在時沒有。
pub fn tracks(db: &Connection, id: i64) -> Result<Option<Vec<i64>>> {
    Ok(match head(db, id)? {
        None => None,
        Some((_, Some(r))) => Some(rule::run(db, &r, id)?),
        Some(_) => Some(items(db, id)?.into_iter().map(|i| i.1).filter(|t| *t != 0).collect()),
    })
}

/// 從某個項目開始播時，它在 `tracks` 裡的位置；同一首歌在清單裡出現兩次時不會放錯。
pub fn place(db: &Connection, list: i64, item: i64) -> Result<Option<usize>> {
    Ok(items(db, list)?.iter().filter(|i| i.1 != 0).position(|i| i.0 == item))
}

const COVER: &str = "COALESCE(a.cover,(SELECT x.cover FROM x_art x WHERE x.key=a.key))";

fn lengths(db: &Connection, tracks: &[i64]) -> Result<f64> {
    Ok(one(db, "SELECT COALESCE(SUM(t.dur),0.0) FROM json_each(?) j JOIN tracks t ON t.id=j.value", [array(tracks)])?.unwrap_or(0.0))
}

fn covers(db: &Connection, tracks: &[i64]) -> Result<Vec<String>> {
    let mut seen = HashSet::new();
    let mut c: Vec<String> = all(db, &format!("SELECT {COVER} FROM json_each(?) j JOIN tracks t ON t.id=j.value JOIN albums a ON a.id=t.album_id ORDER BY j.key"),
        [array(&tracks[..tracks.len().min(60)])], |r| r.get::<_, Option<String>>(0))?.into_iter().flatten().filter(|c| seen.insert(c.clone())).collect();
    c.truncate(4);
    Ok(c)
}

/// 清單最前面 40 首的封面，湊滿四張就不必再往下看。
fn first_covers(db: &Connection, list: i64) -> Result<Vec<String>> {
    let mut q = db.prepare_cached(&format!("SELECT {COVER} FROM pl_item i CROSS JOIN pl_song s ON s.id=i.song CROSS JOIN files f ON f.path=s.path LEFT JOIN tracks t ON t.id=f.id LEFT JOIN albums a ON a.id=t.album_id
        WHERE i.list=? AND i.gone IS NULL ORDER BY i.pos,i.id LIMIT 40")).map_err(err)?;
    let (mut rows, mut out) = (q.query([list]).map_err(err)?, Vec::<String>::new());
    while let Some(r) = rows.next().map_err(err)?.filter(|_| out.len() < 4) {
        out.extend(r.get::<_, Option<String>>(0).map_err(err)?.filter(|c| !out.contains(c)));
    }
    Ok(out)
}

/// 找不到的歌還記得的資料；不含路徑，手機也看得到這份。
fn lost(db: &Connection, songs: &[i64]) -> Result<HashMap<i64, Value>> {
    all(db, "SELECT s.id,s.title,s.artist,s.album,s.dur FROM json_each(?) j JOIN pl_song s ON s.id=j.value", [array(songs)], |r| {
        let text = |i| Ok::<_, rusqlite::Error>(r.get::<_, Option<String>>(i)?.unwrap_or_default());
        Ok((r.get(0)?, json!({"title": text(1)?, "artist": text(2)?, "album": text(3)?, "dur": r.get::<_, Option<f64>>(4)?})))
    }).map(|v| v.into_iter().collect())
}

/// 一份清單的全部內容。`ids` 裡找不到的歌是 0，資料放在 `lost`，以位置為鍵。
pub fn view(db: &Connection, id: i64) -> Result<Option<Value>> {
    let Some((name, rule)) = head(db, id)? else { return Ok(None) };
    let mut out = json!({"id": id, "name": name, "smart": rule.is_some()});
    let ids = if let Some(r) = &rule {
        out["rule"] = r.shown(db)?;
        rule::run(db, r, id)?
    } else {
        let list = items(db, id)?;
        let info = lost(db, &list.iter().filter(|i| i.1 == 0).map(|i| i.2).collect::<Vec<_>>())?;
        let gone: Map<String, Value> = list.iter().enumerate().filter(|(_, i)| i.1 == 0).map(|(n, i)| (n.to_string(), info.get(&i.2).cloned().unwrap_or_default())).collect();
        out["items"] = json!(list.iter().map(|i| i.0).collect::<Vec<_>>());
        out["lost"] = Value::Object(gone);
        list.into_iter().map(|i| i.1).collect()
    };
    let have: Vec<i64> = ids.iter().copied().filter(|t| *t != 0).collect();
    out["dur"] = json!(lengths(db, &have)?);
    out["covers"] = json!(covers(db, &have)?);
    out["ids"] = json!(ids);
    Ok(Some(out))
}

/// 還沒存的條件會選到哪些歌。
pub fn preview(db: &Connection, r: &Rule) -> Result<Value> {
    let ids = rule::run(db, r, 0)?;
    Ok(json!({"dur": lengths(db, &ids)?, "ids": ids}))
}

/// 所有清單。智慧清單的內容要打開才算，這裡不列首數。
pub fn lists(db: &Connection) -> Result<Vec<Value>> {
    let count: HashMap<i64, i64> = all(db, "SELECT list,COUNT(*) FROM pl_item WHERE gone IS NULL GROUP BY list", [], |r| Ok((r.get(0)?, r.get(1)?)))?.into_iter().collect();
    let rows = all(db, "SELECT id,name,rule IS NOT NULL,changed FROM pl_list WHERE gone IS NULL ORDER BY name COLLATE NOCASE,id", [],
        |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?, r.get::<_, bool>(2)?, r.get::<_, f64>(3)?)))?;
    rows.into_iter().map(|(id, name, smart, changed)| {
        let covers = if smart { vec![] } else { first_covers(db, id)? };
        Ok(json!({"id": id, "name": name, "smart": smart, "changed": changed, "covers": covers, "n": if smart { Value::Null } else { json!(count.get(&id).copied().unwrap_or(0)) }}))
    }).collect()
}

/// 三十天內刪掉的清單與標籤，還可以拿回來。
pub fn trash(db: &Connection) -> Result<Vec<Value>> {
    lib::rows(db, "SELECT id,name,rule IS NOT NULL smart,gone,0 tag FROM pl_list WHERE gone IS NOT NULL UNION ALL SELECT id,name,0,gone,1 FROM pl_tag WHERE gone IS NOT NULL ORDER BY gone DESC", vec![])
}

/// M3U8：UTF-8、完整路徑。找不到的歌也寫進去，檔案回來就能用。
pub fn m3u(db: &Connection, id: i64) -> Result<Option<(String, String)>> {
    let Some((name, _)) = head(db, id)? else { return Ok(None) };
    let line = |s: &str| s.chars().map(|c| if c.is_control() { ' ' } else { c }).collect::<String>();
    let mut out = format!("#EXTM3U\n#PLAYLIST:{}\n", line(&name));
    let mut put = |path: &str, title: &str, artist: &str, dur: Option<f64>| {
        // 檔名裡有換行時，一行寫不下，也不能讓它多出一行
        if !path.is_empty() && !path.contains(['\n', '\r']) {
            let who = if artist.is_empty() { String::new() } else { format!("{} - ", line(artist)) };
            // 整軌裡的一首：音檔加起訖時間
            let mut cut = String::new();
            if let Ok(Some((from, to))) = crate::cue::of(db, path) {
                cut = format!("#EXTVLCOPT:start-time={from:.3}\n");
                cut += &to.map(|t| format!("#EXTVLCOPT:stop-time={t:.3}\n")).unwrap_or_default();
            }
            out += &format!("#EXTINF:{:.0},{who}{}\n{cut}{}\n", dur.unwrap_or(-1.0), line(title), crate::cue::real(path));
        }
    };
    let row = |r: &rusqlite::Row| Ok((r.get::<_, Option<String>>(0)?.unwrap_or_default(), r.get::<_, Option<String>>(1)?.unwrap_or_default(), r.get::<_, Option<String>>(2)?.unwrap_or_default(), r.get::<_, Option<f64>>(3)?));
    let smart = one::<Option<String>>(db, "SELECT rule FROM pl_list WHERE id=?", [id])?.flatten().is_some();
    let rows = if smart {
        all(db, "SELECT t.path,t.title,t.artist,t.dur FROM json_each(?) j JOIN tracks t ON t.id=j.value ORDER BY j.key", [array(&tracks(db, id)?.unwrap_or_default())], row)?
    } else {
        all(db, "SELECT s.path,s.title,s.artist,s.dur FROM pl_item i JOIN pl_song s ON s.id=i.song WHERE i.list=? AND i.gone IS NULL ORDER BY i.pos,i.id", [id], row)?
    };
    rows.iter().for_each(|(p, t, a, d)| put(p, t, a, *d));
    Ok(Some((name, out)))
}

// ---------- 匯入的紀錄 ----------

pub fn batch(db: &Connection, title: &str) -> Result<i64> {
    run(db, "INSERT INTO pl_batch(at,name) VALUES(?,?)", params![lib::now(), title])?;
    Ok(db.last_insert_rowid())
}

/// 整批復原：那次匯入建立的清單、加上的最愛、次數與標籤一起拿掉；反過來也可以一起放回來。
pub fn undo(db: &Connection, id: i64, on: bool) -> Result<usize> {
    Ok(run(db, "UPDATE pl_list SET gone=?1 WHERE batch=?2 AND (gone IS NULL)=?3", params![on.then(lib::now), id, on])? + crate::brought::undo(db, id, on)?)
}

pub fn batches(db: &Connection) -> Result<Vec<Value>> {
    lib::rows(db, "SELECT * FROM (SELECT b.id,b.name,b.at,(SELECT COUNT(*) FROM pl_list l WHERE l.batch=b.id AND l.gone IS NULL) lists,(SELECT COUNT(*) FROM pl_heard h WHERE h.batch=b.id AND h.gone IS NULL) plays,
        (SELECT COUNT(*) FROM pl_given g WHERE g.batch=b.id AND g.gone IS NULL AND g.tag IS NULL) likes,(SELECT COUNT(*) FROM pl_given g WHERE g.batch=b.id AND g.gone IS NULL AND g.tag IS NOT NULL) tagged FROM pl_batch b) WHERE lists+plays+likes+tagged>0 ORDER BY id DESC LIMIT 20", vec![])
}

// ---------- 標籤 ----------

pub const KINDS: [&str; 3] = ["track", "album", "person"];

/// 同名的標籤（不分大小寫、全形半形）是同一個；剛刪掉的同名標籤不會復活。
pub fn make_tag(db: &Connection, title: &str) -> Result<i64> {
    let k = norm(title);
    if let Some(id) = one(db, "SELECT id FROM pl_tag WHERE key=? AND gone IS NULL", [&k])? {
        return Ok(id);
    }
    run(db, "INSERT INTO pl_tag(name,key,at) VALUES(?,?,?)", params![title, k, lib::now()])?;
    Ok(db.last_insert_rowid())
}

pub fn rename_tag(db: &Connection, id: i64, to: &str) -> Result<()> {
    let k = norm(to);
    if one::<i64>(db, "SELECT id FROM pl_tag WHERE key=? AND id<>? AND gone IS NULL", params![k, id])?.is_some() {
        return Err("已經有同名的標籤".into());
    }
    run(db, "UPDATE pl_tag SET name=?,key=? WHERE id=?", params![to, k, id]).map(drop)
}

pub fn delete_tag(db: &Connection, id: i64, on: bool) -> Result<()> {
    if !on && one::<i64>(db, "SELECT o.id FROM pl_tag t JOIN pl_tag o ON o.key=t.key AND o.id<>t.id AND o.gone IS NULL WHERE t.id=?", [id])?.is_some() {
        return Err("已經有同名的標籤".into());
    }
    run(db, "UPDATE pl_tag SET gone=? WHERE id=?", params![on.then(lib::now), id]).map(drop)
}

pub fn tag_name(db: &Connection, id: i64) -> Result<Option<String>> {
    one(db, "SELECT name FROM pl_tag WHERE id=? AND gone IS NULL", [id])
}

/// 編號換成存得住的鍵與顯示用的名稱。
fn key(db: &Connection, kind: &str, id: i64) -> Result<Option<(String, String)>> {
    let sql = match kind {
        "album" => "SELECT key,title FROM albums WHERE id=? AND n>0",
        "person" => "SELECT key,name FROM people WHERE id=? AND n>0",
        _ => return Ok(songs(db, &[id])?.first().map(|s| (s.to_string(), String::new()))),
    };
    db.prepare_cached(sql).map_err(err)?.query_row([id], |r| Ok((r.get(0)?, r.get(1)?))).optional().map_err(err)
}

pub fn set_tag(db: &Connection, tag: i64, kind: &str, ids: &[i64], on: bool) -> Result<()> {
    // 多片套裝的每一片都貼，之後拆開也還在
    let every = if kind == "album" { discs::every(db, ids)? } else { ids.to_vec() };
    for id in &every {
        let Some((k, name)) = key(db, kind, *id)? else { continue };
        if kind == "person" {
            // 自己貼的或撕掉的，之後就和合併無關
            run(db, "DELETE FROM pl_via WHERE tag=? AND key=?", params![tag, k])?;
        }
        if on {
            run(db, "INSERT OR IGNORE INTO pl_tagged VALUES(?,?,?,?,?)", params![tag, kind, k, name, lib::now()])?;
            if kind == "album" {
                sample(db, &k, *id)?;
            }
        } else {
            run(db, "DELETE FROM pl_tagged WHERE tag=? AND kind=? AND key=?", params![tag, kind, k])?;
        }
    }
    Ok(())
}

/// 專輯的鍵含有資料夾，搬家就變了；記住裡面幾首歌，之後跟著歌找。
fn sample(db: &Connection, key: &str, album: i64) -> Result<()> {
    let some: Vec<i64> = all(db, "SELECT id FROM tracks WHERE album_id=? ORDER BY disc,no,title LIMIT 5", [album], |r| r.get(0))?;
    for s in songs(db, &some)? {
        run(db, "INSERT OR IGNORE INTO pl_album VALUES(?,?)", params![key, s])?;
    }
    Ok(())
}

/// 所有標籤；給了對象時，另外標出它有哪些。
pub fn tags(db: &Connection, on: Option<(&str, i64)>) -> Result<Vec<Value>> {
    let mut list = lib::rows(db, "SELECT t.id,t.name,COALESCE(SUM(k.kind='track'),0) tracks,COUNT(DISTINCT CASE WHEN k.kind='album' THEN COALESCE((SELECT s.main FROM albums a JOIN lb_disc s ON s.album_id=a.id WHERE a.key=k.key),k.key) END) albums,COALESCE(SUM(k.kind='person' AND NOT EXISTS(SELECT 1 FROM lb_edit e WHERE e.kind='person' AND e.key=k.key AND e.field='merge')),0) people
        FROM pl_tag t LEFT JOIN pl_tagged k ON k.tag=t.id WHERE t.gone IS NULL GROUP BY t.id ORDER BY t.name COLLATE NOCASE", vec![])?;
    if let Some((kind, id)) = on {
        let k: Vec<String> = match kind {
            "track" => one::<i64>(db, "SELECT s.id FROM pl_song s JOIN tracks t ON t.path=s.path WHERE t.id=?", [id])?.map(|s| s.to_string()).into_iter().collect(),
            "album" => discs::whole(db, id)?.into_iter().filter_map(|i| key(db, kind, i).transpose()).map(|k| Ok(k?.0)).collect::<Result<_>>()?,
            _ => key(db, kind, id)?.map(|k| k.0).into_iter().collect(),
        };
        let has: HashSet<i64> = all(db, "SELECT tag FROM pl_tagged WHERE kind=? AND key IN (SELECT value FROM json_each(?))", params![kind, json!(k).to_string()], |r| r.get(0))?.into_iter().collect();
        for t in &mut list {
            t["on"] = json!(t["id"].as_i64().is_some_and(|i| has.contains(&i)));
        }
    }
    Ok(list)
}

/// 標籤底下的曲目：直接標的、專輯標的、人物標的。
pub const TAGGED: &str = "SELECT f.id FROM pl_tagged k JOIN pl_song s ON s.id=CAST(k.key AS INT) JOIN files f ON f.path=s.path WHERE k.tag=?1 AND k.kind='track'
    UNION SELECT t.id FROM pl_tagged k JOIN albums a ON a.key=k.key JOIN tracks t ON t.album_id=a.id WHERE k.tag=?1 AND k.kind='album'
    UNION SELECT c.track_id FROM pl_tagged k JOIN people p ON p.key=k.key JOIN credits c ON c.person_id=p.id WHERE k.tag=?1 AND k.kind='person'
    UNION SELECT c.track_id FROM pl_tagged k JOIN people p ON p.key=k.key JOIN credits c ON c.char_id=p.id WHERE k.tag=?1 AND k.kind='person'";

pub fn tag_tracks(db: &Connection, tag: i64) -> Result<Option<Vec<i64>>> {
    if tag_name(db, tag)?.is_none() {
        return Ok(None);
    }
    all(db, &format!("SELECT t.id FROM tracks t JOIN albums a ON a.id=t.album_id{} WHERE t.id IN ({TAGGED}) ORDER BY {}", lib::DISCS, lib::ORDER), [tag], |r| r.get(0)).map(Some)
}

pub fn tag_view(db: &Connection, tag: i64) -> Result<Option<Value>> {
    let Some(name) = tag_name(db, tag)? else { return Ok(None) };
    let own: Vec<(i64, i64)> = all(db, "SELECT s.id,COALESCE(t.id,0) FROM pl_tagged k JOIN pl_song s ON s.id=CAST(k.key AS INT) LEFT JOIN files f ON f.path=s.path LEFT JOIN tracks t ON t.id=f.id
        WHERE k.tag=? AND k.kind='track' ORDER BY k.at DESC,s.id", [tag], |r| Ok((r.get(0)?, r.get(1)?)))?;
    let info = lost(db, &own.iter().filter(|s| s.1 == 0).map(|s| s.0).collect::<Vec<_>>())?;
    let gone: Map<String, Value> = own.iter().enumerate().filter(|(_, s)| s.1 == 0).map(|(n, s)| (n.to_string(), info.get(&s.0).cloned().unwrap_or_default())).collect();
    let albums: Vec<i64> = all(db, "SELECT DISTINCT COALESCE(s.main,a.id) FROM pl_tagged k JOIN albums a ON a.key=k.key LEFT JOIN lb_disc s ON s.album_id=a.id WHERE k.tag=? AND k.kind='album' AND a.n>0", [tag], |r| r.get(0))?;
    Ok(Some(json!({"id": tag, "name": name, "ids": own.iter().map(|s| s.1).collect::<Vec<_>>(), "lost": gone, "n": tag_tracks(db, tag)?.map_or(0, |t| t.len()),
        "albums": lib::albums_by_id(db, &albums)?,
        "people": lib::rows(db, "SELECT p.id,p.name,p.n FROM pl_tagged k JOIN people p ON p.key=k.key WHERE k.tag=? AND k.kind='person' AND p.n>0 ORDER BY p.n DESC,p.name", vec![Sql::Integer(tag)])?,
        // 專輯與人物也可能暫時不在
        "gone": lib::rows(db, "SELECT k.kind,k.name FROM pl_tagged k WHERE k.tag=? AND ((k.kind='album' AND NOT EXISTS(SELECT 1 FROM albums a WHERE a.key=k.key AND a.n>0))
            OR (k.kind='person' AND NOT EXISTS(SELECT 1 FROM people p WHERE p.key=k.key AND p.n>0) AND NOT EXISTS(SELECT 1 FROM lb_edit e WHERE e.kind='person' AND e.key=k.key AND e.field='merge')))", vec![Sql::Integer(tag)])?})))
}

// ---------- 掃描之後：把移動過的檔案接回來 ----------

#[derive(Clone, Debug)]
struct Song {
    id: i64,
    path: String,
    title: String,
    artist: String,
    album: String,
    disc: Option<i64>,
    no: Option<i64>,
    dur: Option<f64>,
    size: Option<i64>,
    /// 歌：最後一次確定還在的時間；檔案：加入音樂庫的時間
    at: f64,
}

impl Song {
    fn read(r: &rusqlite::Row) -> rusqlite::Result<Self> {
        let text = |i| Ok::<_, rusqlite::Error>(r.get::<_, Option<String>>(i)?.unwrap_or_default());
        Ok(Self { id: r.get(0)?, path: text(1)?, title: text(2)?, artist: text(3)?, album: text(4)?, disc: r.get(5)?, no: r.get(6)?, dur: r.get(7)?, size: r.get(8)?, at: r.get::<_, Option<f64>>(9)?.unwrap_or(0.0) })
    }

    fn file(&self) -> &str {
        self.path.rsplit(['/', '\\']).next().unwrap_or_default()
    }

    /// 內容沒有變過的同一個檔案。
    fn same(&self, o: &Self) -> bool {
        self.size.is_some() && self.size == o.size && self.dur == o.dur && self.title == o.title && self.artist == o.artist && self.album == o.album && (self.disc, self.no) == (o.disc, o.no)
    }

    fn near(&self, o: &Self, by: f64) -> bool {
        matches!((self.dur, o.dur), (Some(a), Some(b)) if a > 0.0 && (a - b).abs() <= by)
    }
}

/// 剛好一個才算；兩個以上分不出是哪一個。
fn only<'a>(mut i: impl Iterator<Item = &'a Song>) -> Option<&'a Song> {
    let first = i.next();
    first.filter(|_| i.next().is_none())
}

/// 找出這首歌現在的檔案。改過標籤或檔名的，要是這次才出現的檔案、而且只有一個對得上，否則寧可標成找不到。
fn seek<'a>(s: &Song, files: &'a Files) -> Option<(&'a Song, bool)> {
    let titled = files.title.get(&norm(&s.title)).into_iter().flatten().map(|i| &files.all[*i]);
    let same: Vec<&Song> = titled.clone().filter(|f| s.same(f)).collect();
    if let Some(f) = same.iter().find(|f| f.file() == s.file()).or(same.iter().find(|f| f.at > s.at)).or(same.first()) {
        return Some((f, true));
    }
    let new = |f: &&Song| f.at > s.at;
    let named: Vec<&Song> = titled.filter(new).filter(|f| norm(&f.artist) == norm(&s.artist) && s.near(f, 0.05)).collect();
    let pick = only(named.iter().copied()).or_else(|| only(named.iter().copied().filter(|f| f.album == s.album))).or_else(|| only(named.iter().copied().filter(|f| f.file() == s.file())));
    let sized = || files.size.get(&s.size.unwrap_or(-1)).into_iter().flatten().map(|i| &files.all[*i]).filter(new).filter(|f| s.near(f, 0.0));
    let filed = || files.name.get(s.file()).into_iter().flatten().map(|i| &files.all[*i]).filter(new).filter(|f| s.near(f, 0.05));
    pick.or_else(|| only(filed())).or_else(|| only(sized())).map(|f| (f, false))
}

struct Files {
    all: Vec<Song>,
    title: HashMap<String, Vec<usize>>,
    name: HashMap<String, Vec<usize>>,
    size: HashMap<i64, Vec<usize>>,
}

impl Files {
    fn load(db: &Connection) -> Result<Self> {
        let list = all(db, "SELECT t.id,t.path,t.title,t.artist,a.title,t.disc,t.no,t.dur,f.size,f.added FROM tracks t JOIN albums a ON a.id=t.album_id JOIN files f ON f.id=t.id ORDER BY t.id", [], Song::read)?;
        let mut x = Self { all: vec![], title: HashMap::new(), name: HashMap::new(), size: HashMap::new() };
        for (i, f) in list.iter().enumerate() {
            x.title.entry(norm(&f.title)).or_default().push(i);
            x.name.entry(f.file().into()).or_default().push(i);
            x.size.entry(f.size.unwrap_or(-1)).or_default().push(i);
        }
        x.all = list;
        Ok(x)
    }
}

/// 匯入時還沒有的歌（沒有大小）：和匯入的預覽用同一套比對，確定的才接。
fn arrived(db: &Connection, missing: &[Song]) -> Result<Vec<(i64, String)>> {
    let mut out = Vec::new();
    if missing.iter().all(|s| s.size.is_some()) {
        return Ok(out);
    }
    let mut books = Books::brief(db)?;
    books.alone = true;
    let mut not: HashMap<i64, Vec<i64>> = HashMap::new();
    for (song, file) in all(db, "SELECT n.song,f.id FROM pl_not n JOIN files f ON f.path=n.path", [], |r| Ok((r.get(0)?, r.get(1)?)))? {
        not.entry(song).or_default().push(file);
    }
    for s in missing.iter().filter(|s| s.size.is_none()) {
        let row = Row { path: s.path.clone(), title: s.title.clone(), artist: s.artist.clone(), album: s.album.clone(), disc: s.disc, no: s.no, dur: s.dur, not: not.remove(&s.id).unwrap_or_default(), ..Row::default() };
        if let Hit::Sure(id) = books.find(&row) {
            out.extend(one(db, "SELECT path FROM files WHERE id=?", [id])?.map(|p| (s.id, p)));
        }
    }
    Ok(out)
}

const COLS: &str = "s.id,s.path,s.title,s.artist,s.album,s.disc,s.no,s.dur,s.size";

/// 每次掃描完呼叫。清單很多時也只讀需要的部分；沒有東西不見就不必載入整個音樂庫。
pub fn relink(db: &Connection) -> Result<usize> {
    change(db, |db| {
        let seen = lib::kv_get(db, SEEN).and_then(|v| v.as_f64()).unwrap_or(0.0);
        purge(db)?;
        let missing = all(db, &format!("SELECT {COLS},COALESCE(s.lost,MAX(s.at,?)) FROM pl_song s WHERE NOT EXISTS(SELECT 1 FROM files f JOIN tracks t ON t.id=f.id WHERE f.path=s.path)"), [seen], Song::read)?;
        // 檔名還在、內容卻換成另一首：多半是整批改名時互換了
        let odd = all(db, &format!("SELECT {COLS},0 FROM pl_song s JOIN files f ON f.path=s.path JOIN tracks t ON t.id=f.id WHERE s.size IS NOT NULL AND s.size<>f.size AND s.title<>t.title AND ABS(COALESCE(s.dur,0)-COALESCE(t.dur,0))>0.05"), [], Song::read)?;
        let mut moves = arrived(db, &missing)?;
        let gone: Vec<&Song> = missing.iter().filter(|s| s.size.is_some()).collect();
        if !gone.is_empty() || !odd.is_empty() {
            let files = Files::load(db)?;
            let mut found: Vec<(&Song, &Song, bool)> = gone.into_iter().filter_map(|s| seek(s, &files).map(|(f, sure)| (s, f, sure))).collect();
            // 兩首歌都只能指到同一個檔案時，分不出是誰的
            let mut claims: HashMap<i64, usize> = HashMap::new();
            found.iter().filter(|x| !x.2).for_each(|x| *claims.entry(x.1.id).or_default() += 1);
            found.retain(|x| x.2 || claims[&x.1.id] == 1);
            let (back, stuck): (Vec<_>, Vec<_>) = odd.iter().map(|s| (s, seek(s, &files).filter(|x| x.1))).partition(|x| x.1.is_some());
            found.extend(back.into_iter().filter_map(|(s, f)| f.map(|(f, _)| (s, f, true))));
            // 位置被別首歌搬進來占走、自己又不在別處：這首是真的不見了，不能變成搬進來的那首
            let taken: HashSet<&str> = found.iter().map(|x| x.1.path.as_str()).chain(moves.iter().map(|m| m.1.as_str())).collect();
            for (s, _) in stuck.iter().filter(|x| taken.contains(x.0.path.as_str())) {
                run(db, "UPDATE pl_song SET path=NULL,lost=MAX(at,?) WHERE id=?", params![seen, s.id])?;
            }
            moves.extend(found.into_iter().map(|(s, f, _)| (s.id, f.path.clone())));
        }
        // 先全部讓開再放到新位置，互換的才不會撞在一起
        for (id, _) in &moves {
            run(db, "UPDATE pl_song SET path=NULL WHERE id=?", [id])?;
        }
        for (id, path) in &moves {
            match one::<i64>(db, "SELECT id FROM pl_song WHERE path=?", [path])? {
                None => run(db, "UPDATE pl_song SET path=? WHERE id=?", params![path, id]).map(drop)?,
                Some(to) => join(db, *id, to)?,
            }
        }
        run(db, "UPDATE pl_song SET lost=MAX(at,?) WHERE lost IS NULL AND NOT EXISTS(SELECT 1 FROM files f JOIN tracks t ON t.id=f.id WHERE f.path=pl_song.path)", [seen])?;
        // 還在的更新一次資料，之後才認得出來
        run(db, "UPDATE pl_song SET title=n.title,artist=n.artist,album=n.album,disc=n.disc,no=n.no,dur=n.dur,size=n.size,lost=NULL
            FROM (SELECT t.path,t.title,t.artist,a.title album,t.disc,t.no,t.dur,f.size FROM pl_song p JOIN files f ON f.path=p.path JOIN tracks t ON t.id=f.id JOIN albums a ON a.id=t.album_id) n
            WHERE pl_song.path=n.path AND (pl_song.title,pl_song.artist,pl_song.album,pl_song.disc,pl_song.no,pl_song.dur,pl_song.size,pl_song.lost) IS NOT (n.title,n.artist,n.album,n.disc,n.no,n.dur,n.size,NULL)", [])?;
        albums(db)?;
        lib::kv_set(db, SEEN, &json!(lib::now()))?;
        Ok(moves.len())
    })
}

/// 兩首其實是同一個檔案：清單與標籤都改成記 `to`。
pub(crate) fn join(db: &Connection, id: i64, to: i64) -> Result<()> {
    run(db, "UPDATE pl_item SET song=? WHERE song=?", [to, id])?;
    run(db, "UPDATE OR IGNORE pl_tagged SET key=? WHERE kind='track' AND key=?", [to.to_string(), id.to_string()])?;
    run(db, "DELETE FROM pl_tagged WHERE kind='track' AND key=?", [id.to_string()])?;
    run(db, "UPDATE OR IGNORE pl_album SET song=? WHERE song=?", [to, id])?;
    run(db, "DELETE FROM pl_album WHERE song=?", [id])?;
    run(db, "DELETE FROM pl_not WHERE song=?", [id])?;
    run(db, "DELETE FROM pl_song WHERE id=?", [id]).map(drop)
}

/// 專輯搬家或改名：跟著記下來的那幾首歌，多數在哪一張就是哪一張。
fn albums(db: &Connection) -> Result<()> {
    // 記下來的歌一首都不在了，那個位置就是換成另一張同名的專輯
    let gone: Vec<String> = all(db, "SELECT DISTINCT k.key FROM pl_tagged k WHERE k.kind='album' AND NOT EXISTS(SELECT 1 FROM albums a WHERE a.key=k.key AND a.n>0
        AND (NOT EXISTS(SELECT 1 FROM pl_album WHERE key=k.key) OR EXISTS(SELECT 1 FROM pl_album x JOIN pl_song s ON s.id=x.song JOIN files f ON f.path=s.path JOIN tracks t ON t.id=f.id WHERE x.key=k.key AND t.album_id=a.id)))", [], |r| r.get(0))?;
    let mut moves = Vec::new();
    for old in gone {
        let to: Option<(String, i64)> = db.prepare_cached("SELECT a.key,a.id FROM pl_album x JOIN pl_song s ON s.id=x.song JOIN files f ON f.path=s.path JOIN tracks t ON t.id=f.id JOIN albums a ON a.id=t.album_id
            WHERE x.key=? GROUP BY a.id HAVING COUNT(*)*2>(SELECT COUNT(*) FROM pl_album WHERE key=?1) ORDER BY COUNT(*) DESC").map_err(err)?.query_row([&old], |r| Ok((r.get(0)?, r.get(1)?))).optional().map_err(err)?;
        let Some((new, id)) = to else { continue };
        moves.push((old, new, id));
    }
    // 會互換位置，所以先全部放到旁邊
    for (old, new, _) in &moves {
        run(db, "UPDATE OR IGNORE pl_tagged SET key=char(1)||? WHERE kind='album' AND key=?", [new, old])?;
        run(db, "DELETE FROM pl_tagged WHERE kind='album' AND key=?", [old])?;
        run(db, "DELETE FROM pl_album WHERE key=?", [old])?;
    }
    for (_, new, id) in &moves {
        run(db, "UPDATE OR IGNORE pl_tagged SET key=?1 WHERE kind='album' AND key=char(1)||?1", [new])?;
        run(db, "DELETE FROM pl_tagged WHERE kind='album' AND key=char(1)||?", [new])?;
        sample(db, new, *id)?;
    }
    // 拆開之後剛換到這張的（見 `index::rekey`），還沒有記住裡面的歌
    for (key, id) in all(db, "SELECT DISTINCT a.key,a.id FROM pl_tagged k JOIN albums a ON a.key=k.key AND a.n>0 WHERE k.kind='album' AND NOT EXISTS(SELECT 1 FROM pl_album WHERE key=k.key)", [], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)))? {
        sample(db, &key, id)?;
    }
    run(db, "UPDATE pl_tagged SET name=(SELECT title FROM albums a WHERE a.key=pl_tagged.key) WHERE kind='album' AND EXISTS(SELECT 1 FROM albums a WHERE a.key=pl_tagged.key AND a.n>0 AND a.title IS NOT pl_tagged.name)", []).map(drop)
}

/// 一個人合併到別人，或拆成好幾個人：標籤也貼到對方身上，並記住是這樣來的。原本的留著，取消時就還在。
pub fn merged(db: &Connection, from: &str, to: &str, name: &str) -> Result<()> {
    run(db, "INSERT OR IGNORE INTO pl_via SELECT k.tag,?1,?2 FROM pl_tagged k WHERE k.kind='person' AND k.key=?2
        AND (NOT EXISTS(SELECT 1 FROM pl_tagged o WHERE o.tag=k.tag AND o.kind='person' AND o.key=?1) OR EXISTS(SELECT 1 FROM pl_via v WHERE v.tag=k.tag AND v.key=?1))", [to, from])?;
    run(db, "INSERT OR IGNORE INTO pl_tagged SELECT tag,kind,?1,?2,at FROM pl_tagged WHERE kind='person' AND key=?3", [to, name, from]).map(drop)
}

/// 取消合併或拆開：因為 `from` 才貼到別人身上的標籤撕下來，那個人又合併到別處的也一起。
pub fn parted(db: &Connection, from: &str) -> Result<()> {
    let mut left: Vec<(i64, String)> = all(db, "DELETE FROM pl_via WHERE src=? RETURNING tag,key", [from], |r| Ok((r.get(0)?, r.get(1)?)))?;
    while let Some((tag, key)) = left.pop() {
        if one::<i64>(db, "SELECT 1 FROM pl_via WHERE tag=? AND key=?", params![tag, key])?.is_some() {
            continue;
        }
        run(db, "DELETE FROM pl_tagged WHERE tag=? AND kind='person' AND key=?", params![tag, key])?;
        left.extend(all(db, "DELETE FROM pl_via WHERE src=? AND tag=? RETURNING tag,key", params![key, tag], |r| Ok((r.get(0)?, r.get(1)?)))?);
    }
    Ok(())
}

/// 匯出：一般的清單，歌照順序，找不到檔案的也留著。
pub fn export_lists(db: &Connection) -> Result<Exported> {
    let lists = all(db, &format!("SELECT id,name,{} FROM pl_list WHERE gone IS NULL AND rule IS NULL ORDER BY name COLLATE NOCASE,id", iso("changed")), [], |r| Ok((r.get::<_, i64>(0)?, r.get(1)?, r.get::<_, Option<String>>(2)?)))?;
    let list = |(id, name, changed)| -> Result<List> {
        let songs = all(db, "SELECT s.path,s.title,s.artist,s.album,s.disc,s.no,s.dur,(SELECT NULLIF(json_group_array(path),'[]') FROM pl_not WHERE song=s.id AND path>=char(3)) FROM pl_item i JOIN pl_song s ON s.id=i.song WHERE i.list=? AND i.gone IS NULL ORDER BY i.pos,i.id", [id], |r| {
            let mut s = song(r)?;
            if let Some(not) = r.get::<_, Option<String>>(7)? {
                s.1["rejected"] = serde_json::from_str(&not).unwrap_or_default();
            }
            Ok(s)
        })?;
        Ok(List { name, songs, info: json!({"changed": changed}) })
    };
    Ok(Exported::Lists(lists.into_iter().map(list).collect::<Result<_>>()?))
}

/// 路徑，以及檔案不在音樂庫時還記得的資料。
fn song(r: &rusqlite::Row) -> rusqlite::Result<(String, Value)> {
    let text = |i: usize| r.get::<_, Option<String>>(i);
    Ok((text(0)?.unwrap_or_default(), json!({"title": text(1)?, "artist": text(2)?, "album": text(3)?, "disc": r.get::<_, Option<i64>>(4)?, "track": r.get::<_, Option<i64>>(5)?, "duration": r.get::<_, Option<f64>>(6)?})))
}

pub fn export_smart(db: &Connection) -> Result<Exported> {
    let rows = all(db, "SELECT name,rule FROM pl_list WHERE gone IS NULL AND rule IS NOT NULL ORDER BY name COLLATE NOCASE,id", [], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?;
    Ok(Exported::Json(rows.into_iter().map(|(name, rule)| {
        let mut rule: Value = serde_json::from_str(&rule).unwrap_or_default();
        // 標籤的編號換一台電腦就沒有意義，改寫成名稱
        for c in rule["rules"].as_array_mut().into_iter().flatten().filter(|c| c["f"] == "tag") {
            c["v"] = json!(c["v"].as_i64().and_then(|id| tag_name(db, id).ok().flatten()));
        }
        json!({"name": name, "rule": rule})
    }).collect()))
}

pub fn export_tags(db: &Connection) -> Result<Exported> {
    let mut out = Vec::new();
    for (id, name) in all(db, "SELECT id,name FROM pl_tag WHERE gone IS NULL ORDER BY name COLLATE NOCASE,id", [], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?)))? {
        let songs = all(db, "SELECT s.path,s.title,s.artist,s.album,s.disc,s.no,s.dur FROM pl_tagged k JOIN pl_song s ON s.id=CAST(k.key AS INT) WHERE k.tag=? AND k.kind='track' ORDER BY k.at,s.id", [id], song)?;
        let tracks: Vec<Value> = songs.into_iter().map(|(path, mut v)| { v["path"] = json!((!path.is_empty()).then_some(path)); v }).collect();
        let of = |sql: &str| lib::rows(db, sql, vec![id.into()]);
        out.push(json!({"name": name, "tracks": tracks,
            "albums": of("SELECT k.key,COALESCE(a.title,k.name) title,a.artist,a.folder FROM pl_tagged k LEFT JOIN albums a ON a.key=k.key WHERE k.tag=? AND k.kind='album' ORDER BY k.at,k.key")?,
            "people": of("SELECT k.key,COALESCE(p.name,k.name) name FROM pl_tagged k LEFT JOIN people p ON p.key=k.key WHERE k.tag=? AND k.kind='person' ORDER BY k.at,k.key")?}));
    }
    Ok(Exported::Json(json!(out)))
}

/// 清掉放太久的已刪除項目，以及沒有人用到的歌。
fn purge(db: &Connection) -> Result<()> {
    let old = lib::now() - KEEP;
    run(db, "DELETE FROM pl_list WHERE gone<?", [old])?;
    run(db, "DELETE FROM pl_item WHERE gone<? OR list NOT IN (SELECT id FROM pl_list)", [old])?;
    run(db, "DELETE FROM pl_tag WHERE gone<?", [old])?;
    run(db, "DELETE FROM pl_tagged WHERE tag NOT IN (SELECT id FROM pl_tag)", [])?;
    run(db, "DELETE FROM pl_via WHERE tag NOT IN (SELECT id FROM pl_tag)", [])?;
    run(db, "DELETE FROM pl_album WHERE key NOT IN (SELECT key FROM pl_tagged WHERE kind='album')", [])?;
    crate::brought::purge(db, old)?;
    run(db, "DELETE FROM pl_batch WHERE id NOT IN (SELECT batch FROM pl_list WHERE batch IS NOT NULL UNION SELECT batch FROM pl_heard UNION SELECT batch FROM pl_given)", [])?;
    run(db, "DELETE FROM pl_song WHERE NOT EXISTS(SELECT 1 FROM pl_item i WHERE i.song=pl_song.id) AND NOT EXISTS(SELECT 1 FROM pl_album x WHERE x.song=pl_song.id)
        AND id NOT IN (SELECT CAST(key AS INT) FROM pl_tagged WHERE kind='track')", [])?;
    // 退回舊版用過的話，舊版會把說不是的又接回去。使用者在那裡又把它放進別的地方的不動：用的是同一筆，會一起斷掉
    run(db, "UPDATE pl_song SET path=NULL,size=NULL,lost=0 WHERE id IN (SELECT s.id FROM pl_not n JOIN pl_song s ON s.id=n.song AND s.path=n.path)
        AND (SELECT COUNT(*) FROM pl_item WHERE song=pl_song.id)=1 AND NOT EXISTS(SELECT 1 FROM pl_album WHERE song=pl_song.id) AND id NOT IN (SELECT CAST(key AS INT) FROM pl_tagged WHERE kind='track')", [])?;
    // 接上之後就用不到了；歌的編號會重複使用，不能留給下一首
    run(db, "DELETE FROM pl_not WHERE song NOT IN (SELECT id FROM pl_song WHERE size IS NULL)", []).map(drop)
}
