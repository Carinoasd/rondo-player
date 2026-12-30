//! 從別的播放器搬來的播放次數、最愛與標籤。
//!
//! 沒有日期的次數不寫進 `plays`：那張表的每一列都有時間，「最近播放」「某一年的統計」不能用猜的。
//! 同一首歌被匯入好幾次時取最大的，不相加，所以同一份檔案匯入兩次也不會變多。
use crate::library::{self as lib, Result};
use crate::playlist as pl;
use crate::radio::Map;
use rusqlite::{params, Connection, OptionalExtension};
use serde_json::{json, Value};
use std::collections::HashMap;

/// `pl_given` 記這一批新加的最愛（`tag` 是空的）與標籤；`path` 是空的那一列代表標籤本身也是這一批建立的。
/// 時間和最愛、標籤裡的完全相同，之後使用者自己重按的時間不同，復原時就不會動到。
pub const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS pl_heard(id INTEGER PRIMARY KEY, batch INT NOT NULL, path TEXT NOT NULL, n INT NOT NULL, gone REAL);
CREATE TABLE IF NOT EXISTS pl_given(id INTEGER PRIMARY KEY, batch INT NOT NULL, path TEXT NOT NULL, tag INT, at REAL, gone REAL);
CREATE INDEX IF NOT EXISTS pl_heard_path ON pl_heard(path);
CREATE INDEX IF NOT EXISTS pl_given_path ON pl_given(path);
";

/// 每個檔案搬來的次數。
pub const IMPORTED: &str = "SELECT path,MAX(n) n FROM (SELECT batch,path,SUM(n) n FROM pl_heard WHERE gone IS NULL GROUP BY batch,path) GROUP BY path";
/// 這個檔案（`t.path`）的次數：自己播的加上搬來的。
macro_rules! of_track {
    () => {
        "((SELECT COUNT(*) FROM plays p WHERE p.path=t.path)+COALESCE((SELECT SUM(n) FROM pl_heard h WHERE h.path=t.path AND h.gone IS NULL GROUP BY h.batch ORDER BY SUM(n) DESC LIMIT 1),0))"
    };
}
pub(crate) use of_track;

/// 每個檔案的次數 `n` 與最後播放時間 `last`（只有搬來的次數時是空的）。`each` 是自己播的每一次怎麼算。
pub fn counts(each: &str) -> String {
    format!("(SELECT path,SUM(n) n,MAX(last) last FROM (SELECT path,{each} n,MAX(at) last FROM plays GROUP BY path UNION ALL SELECT path,n,NULL FROM ({IMPORTED})) GROUP BY path)")
}

/// 同上，只要次數。不看時間就只讀索引，四萬筆快六倍。
pub fn times(each: &str) -> String {
    format!("(SELECT path,SUM(n) n FROM (SELECT path,{each} n FROM plays GROUP BY path UNION ALL SELECT path,n FROM ({IMPORTED})) GROUP BY path)")
}

/// 每首歌最後播放的時間，不含只有搬來的次數的；最近的在前。在這裡比，不必為了時間照索引跳著讀整張表。
pub fn latest(db: &Connection) -> Result<Vec<(i64, Option<f64>)>> {
    let mut last: HashMap<String, Option<f64>> = HashMap::new();
    let mut q = db.prepare_cached("SELECT path,at FROM plays WHERE path IS NOT NULL").map_err(err)?;
    let mut rows = q.query([]).map_err(err)?;
    while let Some(r) = rows.next().map_err(err)? {
        let (path, at) = (r.get_ref(0).map_err(err)?.as_str().map_err(err)?, r.get(1).map_err(err)?);
        match last.get_mut(path) {
            Some(x) => *x = if at > *x { at } else { *x },
            None => drop(last.insert(path.into(), at)),
        }
    }
    let mut q = db.prepare_cached("SELECT t.id FROM files f JOIN tracks t ON t.id=f.id JOIN albums a ON a.id=t.album_id WHERE f.path=?").map_err(err)?;
    let mut out = Vec::with_capacity(last.len());
    for (path, at) in &last {
        out.extend(q.query_row([path], |r| r.get(0)).optional().map_err(err)?.map(|id: i64| (id, *at)));
    }
    out.sort_by(|a, b| b.1.partial_cmp(&a.1).unwrap_or(std::cmp::Ordering::Equal).then(a.0.cmp(&b.0)));
    Ok(out)
}

fn err(e: impl std::fmt::Display) -> String {
    e.to_string()
}

/// 自己播過的每個檔案：次數，以及最後播放時間。`each` 是那個時間播的一次怎麼算，空的不算。
/// 照寫入的順序讀一遍，在這裡加總；照路徑的索引讀的話，每一筆都要再跳去拿時間，慢好幾倍。
pub(crate) fn own(db: &Connection, each: impl Fn(f64) -> Option<i64>) -> Result<Map<String, (i64, f64)>> {
    let mut q = db.prepare_cached("SELECT path,at FROM plays WHERE path IS NOT NULL").map_err(err)?;
    let mut rows = q.query([]).map_err(err)?;
    let mut out: Map<String, (i64, f64)> = Map::default();
    while let Some(r) = rows.next().map_err(err)? {
        let at = r.get::<_, Option<f64>>(1).map_err(err)?.unwrap_or(f64::NEG_INFINITY);
        let Some(n) = each(at) else { continue };
        let path = r.get_ref(0).map_err(err)?.as_str().map_err(err)?;
        match out.get_mut(path) {
            Some(x) => *x = (x.0 + n, x.1.max(at)),
            None => drop(out.insert(path.into(), (n, at))),
        }
    }
    Ok(out)
}

fn run(db: &Connection, sql: &str, p: impl rusqlite::Params) -> Result<usize> {
    db.prepare_cached(sql).map_err(err)?.execute(p).map_err(err)
}

fn path(db: &Connection, id: i64) -> Result<Option<String>> {
    db.prepare_cached("SELECT path FROM tracks WHERE id=?").map_err(err)?.query_row([id], |r| r.get(0)).optional().map_err(err)
}

/// 照檔案裡的順序，前面的當成比較新。
fn stamp(now: f64, i: usize) -> f64 {
    now - i as f64 * 1e-4
}

/// 清單裡出現幾次，就是聽過幾次。回傳有幾首歌。
pub fn plays(db: &Connection, batch: i64, tracks: &[i64]) -> Result<usize> {
    let (mut n, mut order) = (HashMap::<i64, i64>::new(), Vec::new());
    for t in tracks {
        *n.entry(*t).or_insert_with(|| { order.push(*t); 0 }) += 1;
    }
    let mut done = 0;
    for t in order {
        if let Some(p) = path(db, t)? {
            done += run(db, "INSERT INTO pl_heard(batch,path,n) VALUES(?,?,?)", params![batch, p, n[&t]])?;
        }
    }
    Ok(done)
}

/// 已經是最愛的不動。回傳新加了幾首。
pub fn likes(db: &Connection, batch: i64, tracks: &[i64]) -> Result<usize> {
    let (now, mut done) = (lib::now(), 0);
    for (i, t) in tracks.iter().enumerate() {
        let Some(p) = path(db, *t)? else { continue };
        if run(db, "INSERT OR IGNORE INTO likes(path,at) VALUES(?,?)", params![p, stamp(now, i)])? > 0 {
            done += run(db, "INSERT INTO pl_given(batch,path,at) VALUES(?,?,?)", params![batch, p, stamp(now, i)])?;
        }
    }
    Ok(done)
}

/// 貼上標籤，沒有這個標籤就建立。回傳新貼了幾首。
pub fn tag(db: &Connection, batch: i64, name: &str, tracks: &[i64]) -> Result<usize> {
    let count = || db.query_row("SELECT COUNT(*) FROM pl_tag", [], |r| r.get::<_, i64>(0)).map_err(err);
    let before = count()?;
    let tag = pl::make_tag(db, name)?;
    if count()? > before {
        run(db, "INSERT INTO pl_given(batch,path,tag) VALUES(?,'',?)", params![batch, tag])?;
    }
    let (now, mut done) = (lib::now(), 0);
    for (i, t) in tracks.iter().enumerate() {
        let Some(p) = path(db, *t)? else { continue };
        if stick(db, tag, *t, stamp(now, i))? {
            done += run(db, "INSERT INTO pl_given(batch,path,tag,at) VALUES(?,?,?,?)", params![batch, p, tag, stamp(now, i)])?;
        }
    }
    Ok(done)
}

fn stick(db: &Connection, tag: i64, track: i64, at: f64) -> Result<bool> {
    let Some(song) = pl::songs(db, &[track])?.first().copied() else { return Ok(false) };
    Ok(run(db, "INSERT OR IGNORE INTO pl_tagged VALUES(?,'track',?,'',?)", params![tag, song.to_string(), at])? > 0)
}

/// 復原，或再放回來。回傳動了幾筆。
pub fn undo(db: &Connection, batch: i64, on: bool) -> Result<usize> {
    let gone = on.then(lib::now);
    let mut n = run(db, "UPDATE pl_heard SET gone=?1 WHERE batch=?2 AND (gone IS NULL)=?3", params![gone, batch, on])?;
    let given: Vec<(String, Option<i64>, Option<f64>)> = {
        // 建立標籤的那一列：復原時最後看，放回來時最先
        let mut q = db.prepare(&format!("SELECT path,tag,at FROM pl_given WHERE batch=? AND (gone IS NULL)=? ORDER BY path=''{}", if on { "" } else { " DESC" })).map_err(err)?;
        let r = q.query_map(params![batch, on], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?))).map_err(err)?.collect::<rusqlite::Result<_>>();
        r.map_err(err)?
    };
    for (path, tag, at) in &given {
        match (tag, on) {
            (Some(tag), _) if path.is_empty() => {
                let used: bool = db.query_row("SELECT EXISTS(SELECT 1 FROM pl_tagged WHERE tag=?)", [tag], |r| r.get(0)).map_err(err)?;
                if !on || !used {
                    pl::delete_tag(db, *tag, on)?;
                }
            }
            (Some(tag), true) => drop(run(db, "DELETE FROM pl_tagged WHERE tag=? AND kind='track' AND at=?", params![tag, at])?),
            (Some(tag), false) => {
                let id: Option<i64> = db.prepare_cached("SELECT id FROM files WHERE path=?").map_err(err)?.query_row([path], |r| r.get(0)).optional().map_err(err)?;
                if let (Some(id), Some(at), Some(_)) = (id, at, pl::tag_name(db, *tag)?) {
                    stick(db, *tag, id, *at)?;
                }
            }
            (None, true) => drop(run(db, "DELETE FROM likes WHERE path=? AND at=?", params![path, at])?),
            (None, false) => drop(run(db, "INSERT OR IGNORE INTO likes(path,at) VALUES(?,?)", params![path, at])?),
        }
    }
    n += run(db, "UPDATE pl_given SET gone=?1 WHERE batch=?2 AND (gone IS NULL)=?3", params![gone, batch, on])?;
    Ok(n)
}

/// 清掉復原很久的。
pub fn purge(db: &Connection, old: f64) -> Result<()> {
    run(db, "DELETE FROM pl_heard WHERE gone<?", [old])?;
    run(db, "DELETE FROM pl_given WHERE gone<?", [old]).map(drop)
}

/// 匯出用：搬來的次數。
pub fn export(db: &Connection) -> Result<crate::export::Exported> {
    // 還沒用新版開過的資料庫沒有這張表
    let has: bool = db.query_row("SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE name='pl_heard')", [], |r| r.get(0)).map_err(err)?;
    let rows = if has { lib::rows(db, &format!("SELECT path,n plays FROM ({IMPORTED}) WHERE path>=char(3) ORDER BY path"), vec![])? } else { Vec::<Value>::new() };
    Ok(crate::export::Exported::Json(json!(rows)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;

    fn dump(db: &Connection) -> BTreeMap<&'static str, Vec<Value>> {
        ["likes", "plays", "pl_tagged"].into_iter().map(|t| (t, lib::rows(db, &format!("SELECT * FROM {t} ORDER BY 1,2,3"), vec![]).unwrap_or_else(|_| lib::rows(db, &format!("SELECT * FROM {t} ORDER BY 1,2"), vec![]).unwrap()))).collect()
    }

    #[test]
    fn brings_in_and_takes_back() {
        let tmp = tempfile::tempdir().unwrap();
        let mut db = lib::connect(&tmp.path().join("library.db")).unwrap();
        for i in 0..6 {
            db.execute("INSERT INTO files(path,mtime,size,tags,added) VALUES(?,1,1,?,1)", params![format!("/{i}.flac"), json!({"ok": true, "title": format!("曲{i}"), "artist": ["人"], "album": "盤", "track": i + 1}).to_string()]).unwrap();
        }
        lib::rebuild(&mut db, &[]).unwrap();
        db.execute_batch("INSERT INTO likes VALUES('/0.flac',5); INSERT INTO plays VALUES('/0.flac',6),('/0.flac',7)").unwrap();
        let id = |i: usize| db.query_row("SELECT id FROM tracks WHERE path=?", [format!("/{i}.flac")], |r| r.get::<_, i64>(0)).unwrap();
        let n = |i: usize| db.query_row(concat!("SELECT ", of_track!(), " FROM tracks t WHERE t.path=?"), [format!("/{i}.flac")], |r| r.get::<_, i64>(0)).unwrap();
        let own = dump(&db);
        let many = |list: &[(usize, usize)]| -> Vec<i64> { list.iter().flat_map(|(i, n)| vec![id(*i); *n]).collect() };
        let one = pl::batch(&db, "一").unwrap();
        assert_eq!(plays(&db, one, &many(&[(0, 80), (1, 3)])).unwrap(), 2);
        assert_eq!((n(0), n(1), n(2)), (82, 3, 0));
        // 同一份再匯入一次不變；不同的取較大的
        let two = pl::batch(&db, "二").unwrap();
        plays(&db, two, &many(&[(0, 80), (1, 5)])).unwrap();
        assert_eq!((n(0), n(1)), (82, 5));
        let all: HashMap<String, (i64, Option<f64>)> = db.prepare(&format!("SELECT path,n,last FROM {}", counts("COUNT(*)"))).unwrap().query_map([], |r| Ok((r.get(0)?, (r.get(1)?, r.get(2)?)))).unwrap().map(|r| r.unwrap()).collect();
        assert_eq!(all, HashMap::from([("/0.flac".into(), (82, Some(7.0))), ("/1.flac".into(), (5, None))]));

        // 沒有日期：智慧清單的「最近」和「超過」都不算，推薦當成聽過
        let rule = |op: &str| crate::rule::run(&db, &crate::rule::Rule::parse(&json!({"all": true, "rules": [{"f": "played", "op": op, "v": 1}], "sort": "title"})).unwrap(), 0).unwrap();
        assert_eq!((rule("in"), rule("out").len(), rule("out").contains(&id(1))), (vec![], 5, false));
        let taste = crate::radio::Taste::load(&db).unwrap();
        assert_eq!((taste.plays[&id(0)], taste.plays[&id(1)], taste.plays.len()), ((82, 7.0), (5, 0.0), 2));

        assert_eq!(likes(&db, one, &many(&[(0, 1), (1, 1), (2, 1), (3, 1)])).unwrap(), 3);
        assert_eq!(tag(&db, one, "Roon", &many(&[(1, 1), (2, 1)])).unwrap(), 2);
        // 之後自己重新按過的要留下
        db.execute_batch("DELETE FROM likes WHERE path='/3.flac'; INSERT INTO likes VALUES('/3.flac',9)").unwrap();
        for _ in 0..2 {
            undo(&db, one, true).unwrap();
            undo(&db, two, true).unwrap();
            assert_eq!((n(0), n(1)), (2, 0));
            let mut now = dump(&db);
            now.get_mut("likes").unwrap().retain(|r| r["path"] != "/3.flac");
            assert_eq!(now, own);
            assert!(pl::tags(&db, None).unwrap().is_empty());
            undo(&db, one, false).unwrap();
            assert_eq!((n(0), n(1)), (82, 3));
            assert_eq!(db.query_row("SELECT COUNT(*) FROM likes", [], |r| r.get::<_, i64>(0)).unwrap(), 4);
            assert_eq!(pl::tags(&db, None).unwrap().len(), 1);
            undo(&db, two, false).unwrap();
        }
    }
}
