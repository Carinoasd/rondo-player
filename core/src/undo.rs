//! 更正整批復原。每次更正前的內容和更正寫在同一筆交易；人物的合併、分開、拆開不在這裡。
//!
//! 和 `lb_edit` 一樣以路徑與文字鍵對應，換位置時由 `sync`、`index`、`tidy` 一起改掉。
use crate::edit::{self, Edits};
use crate::library::{self as lib, Result};
use crate::{export, index};
use rusqlite::{params, Connection, OptionalExtension};
use serde_json::{json, Map, Value};
use std::collections::{HashMap, HashSet};

/// `old`、`new` 是這次更正前後的內容，空的是沒有更正。`home` 只有改了歌的專輯名稱才有：那張專輯當時的更正。
///
/// 改歌的專輯名稱時，另外有幾列是專輯的（`kind` 和那次更正不同，不算在項數裡）：
/// - 欄位是空的：整張一起改名。`home` 有內容（`DUE`）的還沒重新整理，鍵是原本的；搬過去之後鍵是現在的，`old` 有內容的那裡原本是空的。鍵也是空的那一列只說明這次有記，舊版做的沒有。
/// - 有欄位的：和別張併在一起時抄過去的更正，`home` 是原本的鍵。
pub const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS lb_batch(id INTEGER PRIMARY KEY AUTOINCREMENT, kind TEXT NOT NULL, at REAL NOT NULL, n INT NOT NULL);
CREATE TABLE IF NOT EXISTS lb_undo(kind TEXT, key TEXT, field TEXT, batch INT, old TEXT, new TEXT, home TEXT, PRIMARY KEY(kind,key,field,batch)) WITHOUT ROWID;
";
/// 留最近幾次，加起來最多幾筆。最近一次一定留著。
const KEEP: i64 = 100;
const ROWS: i64 = 100_000;
/// 還是那次改的內容，之後沒有再改過；以前的封面也還在。
const OPEN: &str = "((SELECT e.value FROM lb_edit e WHERE e.kind=u.kind AND e.key=u.key AND e.field=u.field) IS u.new
    AND NOT EXISTS(SELECT 1 FROM lb_undo l WHERE l.kind=u.kind AND l.key=u.key AND l.field=u.field AND l.batch>u.batch)
    AND (u.field<>'cover' OR u.old IS NULL OR EXISTS(SELECT 1 FROM lb_cover c WHERE c.hash=trim(u.old,'\"'))))";
/// 算在哪一項：多片套裝的每一片是一起改的，算一項。
const ITEM: &str = "CASE WHEN u.kind='album' THEN COALESCE((SELECT '#'||d.main FROM albums a JOIN lb_disc d ON d.album_id=a.id WHERE a.key=u.key),u.key) ELSE u.key END";

fn err(e: impl std::fmt::Display) -> String {
    e.to_string()
}

/// 整張一起改名、索引還沒跟上的記號。
pub(crate) const DUE: &str = "?";

/// 這個欄位能不能復原。
pub(crate) fn plain(kind: &str, field: &str) -> bool {
    kind != "person" || field == "name"
}

/// 正在做的一次更正。
pub(crate) struct Log {
    id: i64,
    n: i64,
    /// 改了專輯名稱的歌，原本所在的專輯與它現有的更正
    homes: HashMap<i64, Option<String>>,
    /// 專輯名稱改成什麼
    to: Option<String>,
}

impl Log {
    pub fn start(db: &Connection, kind: &str) -> Result<Self> {
        db.execute("INSERT INTO lb_batch(kind,at,n) VALUES(?,?,0)", params![kind, lib::now()]).map_err(err)?;
        Ok(Self { id: db.last_insert_rowid(), n: 0, homes: HashMap::new(), to: None })
    }

    /// 改一欄，並記下原本的內容。
    pub fn put(&mut self, db: &Connection, kind: &str, key: &str, field: &str, v: Option<&Value>) -> Result<()> {
        let old: Option<String> = db.prepare_cached("SELECT value FROM lb_edit WHERE kind=? AND key=? AND field=?").map_err(err)?.query_row([kind, key, field], |r| r.get(0)).optional().map_err(err)?;
        let new = v.map(Value::to_string);
        if old != new {
            let home = if (kind, field) == ("track", "album") {
                self.to = new.clone();
                self.home(db, key)?
            } else {
                None
            };
            self.n += db.prepare_cached("INSERT INTO lb_undo VALUES(?,?,?,?,?,?,?)").map_err(err)?.execute(params![kind, key, field, self.id, old, new, home]).map_err(err)? as i64;
        }
        edit::write(db, kind, key, field, new.as_deref())
    }

    fn home(&mut self, db: &Connection, path: &str) -> Result<Option<String>> {
        let album: Option<i64> = db.prepare_cached("SELECT t.album_id FROM files f JOIN tracks t ON t.id=f.id WHERE f.path=?").map_err(err)?.query_row([path], |r| r.get(0)).optional().map_err(err)?;
        let Some(album) = album else { return Ok(None) };
        if let Some(h) = self.homes.get(&album) {
            return Ok(h.clone());
        }
        let mut q = db.prepare_cached("SELECT e.field,e.value FROM albums a JOIN lb_edit e ON e.kind='album' AND e.key=a.key WHERE a.id=?").map_err(err)?;
        let all: Map<String, Value> = q.query_map([album], |r| Ok((r.get(0)?, Value::String(r.get(1)?)))).map_err(err)?.collect::<rusqlite::Result<_>>().map_err(err)?;
        let h = (!all.is_empty()).then(|| Value::Object(all).to_string());
        self.homes.insert(album, h.clone());
        Ok(h)
    }

    /// 每一首都改成同一個名稱的專輯，之後會整張搬過去（見 `index::rekey`）。現在就記下：
    /// 掃描時接連做的好幾次更正會一起重新整理，到時候看不出是哪一次。
    fn whole(&self, db: &Connection) -> rusqlite::Result<()> {
        if self.homes.is_empty() {
            return Ok(());
        }
        let mut q = db.prepare_cached("INSERT INTO lb_undo SELECT 'album',a.key,'',?1,NULL,NULL,?2 FROM albums a WHERE a.id=?3 AND NOT EXISTS(SELECT 1 FROM tracks t JOIN files f ON f.id=t.id
            WHERE t.album_id=a.id AND (SELECT value FROM lb_edit WHERE kind='track' AND key=f.path AND field='album') IS NOT ?4)")?;
        for id in self.homes.keys() {
            q.execute(params![self.id, DUE, id, self.to])?;
        }
        db.execute("INSERT INTO lb_undo VALUES('album','','',?,NULL,NULL,NULL)", [self.id]).map(drop)
    }

    /// 記好了；沒有真的改到什麼時是 `None`。
    pub fn end(self, db: &Connection) -> Result<Option<i64>> {
        self.whole(db).map_err(err)?;
        db.execute("UPDATE lb_batch SET n=? WHERE id=?", [self.n, self.id]).map_err(err)?;
        let dropped = db.execute("DELETE FROM lb_batch WHERE n=0 OR id NOT IN (SELECT id FROM (SELECT id,ROW_NUMBER() OVER w i,SUM(n) OVER w s FROM lb_batch WHERE n>0 WINDOW w AS (ORDER BY id DESC)) WHERE i=1 OR i<=? AND s<=?)", [KEEP, ROWS]).map_err(err)?;
        if self.n == 0 {
            return Ok(None);
        }
        if dropped > 0 {
            db.execute("DELETE FROM lb_undo WHERE batch NOT IN (SELECT id FROM lb_batch)", []).map_err(err)?;
        }
        Ok(Some(self.id))
    }
}

#[derive(Debug)]
pub struct Undone {
    /// 需要重建索引的專輯
    pub hit: HashSet<i64>,
    /// 復原了幾項
    pub done: usize,
    /// 之後又改過，沒有動的
    pub skipped: usize,
}

/// 前面的更正或復原還沒重新整理（掃描中接連按）時，先整理好那幾張：看索引才知道每一首在哪張、更正掛在哪裡。
fn catch_up(db: &mut Connection, roots: &[String]) -> Result<HashSet<i64>> {
    let todo: HashSet<i64> = lib::ids(db, "SELECT id FROM lb_todo WHERE kind='album'", vec![])?.into_iter().collect();
    if todo.is_empty() { Ok(todo) } else { index::update(db, roots, &HashSet::new(), &todo) }
}

/// 復原一次更正。跳過的留著，等之後那幾次也復原了，可以再做。
pub fn run(db: &mut Connection, batch: i64, roots: &[String]) -> Result<Undone> {
    // 剛整理的一起回傳：封面還沒做
    let mut hit = catch_up(db, roots)?;
    let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate).map_err(err)?;
    let edits = Edits::load(&tx).map_err(err)?;
    type Row = (String, String, String, Option<String>, Option<String>, bool, String);
    let rows: Vec<Row> = tx.prepare(&format!("SELECT kind,key,field,old,home,{OPEN},{ITEM} FROM lb_undo u WHERE batch=?")).map_err(err)?
        .query_map([batch], |r| r.try_into()).map_err(err)?.collect::<rusqlite::Result<_>>().map_err(err)?;
    if rows.is_empty() {
        return Err("這次更正已經復原，或太久以前了".into());
    }
    let main: Option<String> = tx.query_row("SELECT kind FROM lb_batch WHERE id=?", [batch], |r| r.get(0)).optional().map_err(err)?;
    let (mut done, mut skipped, mut homes, mut lent) = (HashSet::new(), HashSet::new(), Vec::new(), Vec::new());
    // 整張搬到哪裡了（那裡原本是不是空的），以及改過專輯名稱的歌現在在哪些專輯
    let (mut whole, mut from): (HashMap<&str, bool>, HashSet<i64>) = Default::default();
    for (kind, key, field, old, home, open, item) in &rows {
        if main.as_ref().is_some_and(|k| k != kind) {
            if field.is_empty() {
                whole.insert(key, old.is_some());
            } else {
                lent.push(Lent { key: key.clone(), field: field.clone(), from: home.clone(), open: *open });
            }
            continue;
        }
        if !open {
            skipped.insert(item);
            continue;
        }
        done.insert(item);
        edit::write(&tx, kind, key, field, old.as_deref())?;
        tx.prepare_cached("DELETE FROM lb_undo WHERE kind=? AND key=? AND field=? AND batch=?").map_err(err)?.execute(params![kind, key, field, batch]).map_err(err)?;
        match kind.as_str() {
            "track" => {
                // 檔案不在時沒有東西要重做，回來時會照更正建索引
                let at: Option<(i64, i64)> = tx.prepare_cached("SELECT t.id,t.album_id FROM files f JOIN tracks t ON t.id=f.id WHERE f.path=?").map_err(err)?.query_row([key], |r| Ok((r.get(0)?, r.get(1)?))).optional().map_err(err)?;
                hit.extend(at.map(|x| x.1));
                homes.extend(at.zip(home.as_ref()));
                from.extend(at.filter(|_| field == "album").map(|x| x.1));
            }
            "album" => {
                if field == "cover" {
                    tx.execute("UPDATE albums SET cover_sig=NULL WHERE key=?", [key]).map_err(err)?;
                }
                hit.extend(lib::ids(&tx, "SELECT id FROM albums WHERE key=? AND n>0", vec![key.clone().into()])?);
            }
            _ => edit::albums_of(&tx, &edits, key, &mut hit)?,
        }
    }
    // 這些專輯的每一首之後在哪：歌 → 專輯的鍵，以及每一張分到哪些鍵
    let all = if from.is_empty() { Vec::new() } else { index::groups(&tx, &from, roots)? };
    let to: HashMap<i64, &str> = all.iter().map(|x| (x.0, x.2.as_str())).collect();
    let mut split: HashMap<i64, HashSet<&str>> = HashMap::new();
    all.iter().for_each(|x| { split.entry(x.1).or_default().insert(&x.2); });
    // 不是整張搬來的，只是把幾首歌放回去：`index::rekey` 不能當成整張搬家。舊版做的沒有記，照原本的規則
    for id in from.into_iter().filter(|_| whole.contains_key("")) {
        if key_of(&tx, id)?.is_none_or(|k| whole.contains_key(k.as_str())) {
            continue;
        }
        // 要回去的位置連空的專輯都沒有，就沒有「原本那張」：是後來才分出來的，或名稱填得和標籤一樣、當時沒有真的搬。更正要跟著走
        if let Some(place) = split.get(&id).filter(|s| s.len() == 1).and_then(|s| s.iter().next()) {
            if !tx.prepare_cached("SELECT 1 FROM albums WHERE key=?").map_err(err)?.exists([place]).map_err(err)? {
                continue;
            }
        }
        tx.prepare_cached("INSERT OR IGNORE INTO lb_todo VALUES('back',?)").map_err(err)?.execute([id]).map_err(err)?;
    }
    apart(&tx, batch, &homes, &to, &split, &whole)?;
    lent.extend(brought(&tx, batch, &homes, &whole)?);
    // 這次復原的歌原本都沒有專輯的更正時，借來的是別首的，等那幾首復原
    let own: HashSet<i64> = homes.iter().map(|x| x.0.1).collect();
    split.retain(|a, _| own.contains(a));
    hit.extend(unlend(&tx, batch, &lent, &split, skipped.is_empty())?);
    tx.execute("UPDATE lb_batch SET n=(SELECT COUNT(*) FROM lb_undo WHERE batch=?1 AND kind=lb_batch.kind) WHERE id=?1", [batch]).map_err(err)?;
    if tx.execute("DELETE FROM lb_batch WHERE id=? AND n=0", [batch]).map_err(err)? > 0 {
        tx.execute("DELETE FROM lb_undo WHERE batch=?", [batch]).map_err(err)?;
        // 當時移到旁邊的可以放回來了（見 `index::unpark`）
        tx.execute("INSERT OR IGNORE INTO lb_todo VALUES('free',?)", [batch]).map_err(err)?;
    }
    let (done, skipped) = (done.len(), skipped.len());
    edit::finish(tx, &hit)?;
    Ok(Undone { hit, done, skipped })
}

/// 改過專輯名稱的歌：（歌, 目前的專輯）與那張專輯當時的更正。
type Homes<'a> = [((i64, i64), &'a String)];

/// 不是使用者填的、從別張專輯帶來的更正。
struct Lent {
    /// 現在的鍵
    key: String,
    field: String,
    /// 原本的鍵
    from: Option<String>,
    /// 之後沒有再改過
    open: bool,
}

fn key_of(db: &Connection, album: i64) -> Result<Option<String>> {
    db.prepare_cached("SELECT key FROM albums WHERE id=?").map_err(err)?.query_row([album], |r| r.get(0)).optional().map_err(err)
}

/// 填成同一個專輯名稱而併在一起的，分開時各自拿回當時的更正；整張改名過去的整張搬回來，`index::rekey` 會帶著走。
fn apart(db: &Connection, batch: i64, homes: &Homes, to: &HashMap<i64, &str>, split: &HashMap<i64, HashSet<&str>>, whole: &HashMap<&str, bool>) -> Result<()> {
    let mut seen = HashSet::new();
    for ((track, album), home) in homes {
        let Some(key) = to.get(track).filter(|k| seen.insert(**k)) else { continue };
        // 那張現在有別的歌：更正多半本來就留著，只補當時跟著這幾首搬走的
        let busy = db.prepare_cached("SELECT 1 FROM albums WHERE key=? AND n>0").map_err(err)?.exists([key]).map_err(err)?;
        if !busy && split[album].len() == 1 {
            continue;
        }
        // 那次更正沒有整張搬的，更正一直留在原本那張，沒有要補的。要去的可能是別張：檔案的標籤改過
        if busy && whole.contains_key("") && !key_of(db, *album)?.is_some_and(|k| whole.contains_key(k.as_str())) {
            continue;
        }
        // 那裡空出來之後被別張整張搬進來，等它搬走才輪得到這張
        let taken: bool = db.prepare_cached("SELECT EXISTS(SELECT 1 FROM lb_undo WHERE kind='album' AND key=?1 AND field='' AND home IS NULL AND old IS NOT NULL AND batch<>?2)").map_err(err)?.query_row(params![key, batch], |r| r.get(0)).map_err(err)?;
        for (field, value) in fields(home) {
            let there: Option<String> = db.prepare_cached("SELECT e.value FROM albums a JOIN lb_edit e ON e.kind='album' AND e.key=a.key AND e.field=?1 WHERE a.id=?2").map_err(err)?
                .query_row(params![field, album], |r| r.get(0)).optional().map_err(err)?;
            let here = there.as_ref() == Some(&value);
            let later: bool = db.prepare_cached("SELECT EXISTS(SELECT 1 FROM lb_undo WHERE kind='album' AND key=?1 AND field=?2 AND batch>?3)").map_err(err)?.query_row(params![key, field, batch], |r| r.get(0)).map_err(err)?;
            // 併過去時那張自己有這一項，或之後又改過的：原本的內容只剩這次的紀錄
            let lost = taken && !here && (there.is_some() || db.prepare_cached("SELECT EXISTS(SELECT 1 FROM albums a JOIN lb_undo u ON u.kind='album' AND u.key=a.key AND u.field=?1 AND u.old=?2 AND u.batch>?3 WHERE a.id=?4)").map_err(err)?
                .query_row(params![field, value, batch, album], |r| r.get(0)).map_err(err)?);
            let put = db.prepare_cached("INSERT OR IGNORE INTO lb_edit SELECT 'album',?1,?2,?3,?4 WHERE NOT ?5 OR ?6 AND NOT ?7").map_err(err)?
                .execute(params![key, field, value, lib::now(), busy, here, later]).map_err(err)?;
            // 放不回去的（那裡現在是別張的、有自己的更正）：先放在旁邊，那張走了再放回來，不能丟掉
            if put == 0 && (here || lost) && !(busy && later) {
                db.prepare_cached("INSERT OR IGNORE INTO lb_edit SELECT 'album',char(2)||'b'||COALESCE((SELECT MAX(batch) FROM lb_undo WHERE kind='album' AND key=?1 AND field='' AND home IS NULL),?5)||'|'||?1,?2,?3,?4
                    WHERE (SELECT value FROM lb_edit WHERE kind='album' AND key=?1 AND field=?2) IS NOT ?3").map_err(err)?.execute(params![key, field, value, lib::now(), batch]).map_err(err)?;
            }
        }
    }
    Ok(())
}

fn fields(home: &str) -> HashMap<String, String> {
    serde_json::from_str(home).unwrap_or_default()
}

/// 整張搬到空的位置時，那裡的更正都是它帶去的；後來有別的歌加進來，分開時也要從那裡拿掉。
fn brought(db: &Connection, batch: i64, homes: &Homes, whole: &HashMap<&str, bool>) -> Result<Vec<Lent>> {
    let (mut out, mut seen) = (Vec::new(), HashSet::new());
    for ((_, album), home) in homes.iter().filter(|x| seen.insert((x.0.1, x.1))) {
        let Some(key) = key_of(db, *album)?.filter(|k| whole.get(k.as_str()) == Some(&true)) else { continue };
        for (field, value) in fields(home) {
            let (same, later): (bool, bool) = db.prepare_cached("SELECT (SELECT value FROM lb_edit WHERE kind='album' AND key=?1 AND field=?2) IS ?3,EXISTS(SELECT 1 FROM lb_undo WHERE kind='album' AND key=?1 AND field=?2 AND batch>?4)").map_err(err)?
                .query_row(params![key, field, value, batch], |r| Ok((r.get(0)?, r.get(1)?))).map_err(err)?;
            if same || later {
                out.push(Lent { key: key.clone(), field, from: None, open: same && !later });
            }
        }
    }
    Ok(out)
}

/// 併在一起時跟著帶過去的專輯更正（見 `index::rekey`）：分開後從那張拿掉。
/// 不是使用者改的，所以不算在項數裡。`all` 是那次更正的每一首都復原了。回傳動過的專輯。
fn unlend(db: &Connection, batch: i64, lent: &[Lent], split: &HashMap<i64, HashSet<&str>>, all: bool) -> Result<HashSet<i64>> {
    let (mut hit, none) = (HashSet::new(), HashSet::new());
    // 已經跟著歌回到原本那張的不用拿
    for Lent { key, field, from, open } in lent.iter().filter(|x| x.from.as_ref() != Some(&x.key)) {
        let album: Option<i64> = db.prepare_cached("SELECT id FROM albums WHERE key=? AND n>0").map_err(err)?.query_row([key], |r| r.get(0)).optional().map_err(err)?;
        let keys = album.and_then(|a| split.get(&a)).unwrap_or(&none);
        match keys.len() {
            // 檔案都不在，分不開也看不出來：直接還給原本那張，回來時才有
            0 if all && *open => {
                db.execute("INSERT OR IGNORE INTO lb_edit SELECT 'album',?1,?2,value,at FROM lb_edit WHERE kind='album' AND key=?3 AND field=?2 AND NOT EXISTS(SELECT 1 FROM lb_undo WHERE kind='album' AND key=?1 AND field=?2 AND batch>?4)", params![from, field, key, batch]).map_err(err)?;
            }
            0 => continue,
            1 if keys.contains(key.as_str()) => continue,
            // 整張搬回去的，`index::rekey` 會帶著走
            _ => {}
        }
        if keys.len() != 1 && *open {
            edit::write(db, "album", key, field, None)?;
            if field == "cover" {
                db.execute("UPDATE albums SET cover_sig=NULL WHERE key=?", [key]).map_err(err)?;
            }
        } else if keys.len() != 1 {
            // 之後使用者自己又改過的不動，但那次復原時也要回到沒有
            db.execute("UPDATE lb_undo SET old=NULL WHERE kind='album' AND key=?1 AND field=?2 AND batch=(SELECT MIN(batch) FROM lb_undo WHERE kind='album' AND key=?1 AND field=?2 AND batch>?3)", params![key, field, batch]).map_err(err)?;
        }
        db.execute("DELETE FROM lb_undo WHERE kind='album' AND key=? AND field=? AND batch=?", params![key, field, batch]).map_err(err)?;
        hit.extend(album);
    }
    Ok(hit)
}

/// 最近幾次還能復原的更正，新的在前。只改一項的帶著名稱。
pub fn recent(db: &Connection) -> Result<Vec<Value>> {
    // `lb_undo` 沒有依次數的索引，所以從它走一遍，不要一次一次找
    let mut out = lib::rows(db, &format!("SELECT b.id,b.at,b.kind,COUNT(DISTINCT {ITEM}) n,group_concat(DISTINCT u.field) fields,MIN(u.key) key
        FROM lb_undo u CROSS JOIN lb_batch b ON b.id=u.batch AND b.kind=u.kind WHERE {OPEN} GROUP BY b.id ORDER BY b.id DESC"), vec![])?;
    for r in &mut out {
        let mut fields: Vec<&str> = r["fields"].as_str().unwrap_or_default().split(',').collect();
        fields.sort_unstable();
        r["fields"] = json!(fields);
        let key = r.as_object_mut().and_then(|m| m.remove("key")).unwrap_or_default();
        if r["n"] == 1 {
            r["name"] = json!(name(db, r["kind"].as_str().unwrap_or_default(), key.as_str().unwrap_or_default())?);
        }
    }
    Ok(out)
}

fn name(db: &Connection, kind: &str, key: &str) -> Result<Option<String>> {
    let sql = match kind {
        "track" => "SELECT t.title FROM files f JOIN tracks t ON t.id=f.id WHERE f.path=?",
        "album" => "SELECT title FROM albums WHERE key=? AND n>0",
        _ => "SELECT name FROM people WHERE key=?",
    };
    db.prepare_cached(sql).map_err(err)?.query_row([key], |r| r.get(0)).optional().map_err(err)
}

/// 匯出用：最近幾次更正，每一項改之前與之後的內容。封面只有代號。
pub fn export(db: &Connection) -> Result<export::Exported> {
    // 還沒用新版開過的資料庫沒有這張表
    if !db.table_exists(None, "lb_undo").map_err(err)? {
        return Ok(export::Exported::Json(json!([])));
    }
    let mut all = lib::rows(db, &format!("SELECT id,kind,{} at FROM lb_batch ORDER BY id DESC", export::iso("at")), vec![])?;
    let mut items: HashMap<i64, Vec<Value>> = HashMap::new();
    for mut r in lib::rows(db, "SELECT batch,key,field,old before,new after FROM lb_undo u WHERE key>=char(3) AND kind=(SELECT kind FROM lb_batch WHERE id=u.batch)", vec![])? {
        for k in ["before", "after"] {
            r[k] = r[k].as_str().and_then(|v| serde_json::from_str(v).ok()).unwrap_or_default();
        }
        let batch = r.as_object_mut().and_then(|m| m.remove("batch")).and_then(|b| b.as_i64()).unwrap_or_default();
        items.entry(batch).or_default().push(r);
    }
    for b in &mut all {
        let id = b.as_object_mut().and_then(|m| m.remove("id")).and_then(|b| b.as_i64()).unwrap_or_default();
        b["changes"] = json!(items.remove(&id).unwrap_or_default());
    }
    Ok(export::Exported::Json(json!(all)))
}
