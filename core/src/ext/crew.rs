//! 線上製作人員：這個人參與了音樂庫裡的哪些專輯。只認來源的編號，不看名字。
//! 不另外存對照，每次從專輯對到的資料讀，使用者改掉配對時舊名單才會馬上不見。
use super::{credit, judge, local, Ext};
use crate::{browse, discs};
use crate::library::{self as lib, Result};
use rusqlite::{params, Connection, OptionalExtension};
use serde_json::{json, Value};
use std::collections::HashMap;

fn err(e: rusqlite::Error) -> String {
    e.to_string()
}

fn s<'a>(v: &'a Value, k: &str) -> &'a str {
    v[k].as_str().unwrap_or_default()
}

/// 名字，以及每張專輯（年份新的在前）與職務。有兩種寫法時用較多專輯寫的。
fn albums(db: &Connection, id: &str) -> Result<(String, Vec<Value>)> {
    // 先找出提到這個編號的專輯，其他的不必解析
    let mut q = db.prepare_cached("SELECT a.id,x.data FROM x_item x JOIN albums a ON a.key=x.key WHERE x.kind='album' AND x.state='ok' AND a.n>0 AND instr(x.data,?)>0 ORDER BY a.id").map_err(err)?;
    let mut rows = q.query([id]).map_err(err)?;
    let (mut roles, mut names): (HashMap<i64, Vec<String>>, HashMap<String, usize>) = Default::default();
    let homes = discs::homes(db)?;
    while let Some(r) = rows.next().map_err(err)? {
        let (album, data): (i64, String) = r.try_into().map_err(err)?;
        let album = homes.get(&album).copied().unwrap_or(album);
        let data: Value = serde_json::from_str(&data).unwrap_or_default();
        for x in judge::list(&data, "staff").filter(|x| s(x, "ref") == id) {
            let l = roles.entry(album).or_default();
            if l.is_empty() {
                *names.entry(s(x, "name").into()).or_default() += 1;
            }
            if !l.iter().any(|r| r == s(x, "role")) {
                l.push(s(x, "role").into());
            }
        }
    }
    let name = names.into_iter().max_by(|a, b| (a.1, &b.0).cmp(&(b.1, &a.0))).map(|n| n.0).unwrap_or_default();
    let mut list = lib::albums_by_id(db, &roles.keys().copied().collect::<Vec<_>>())?;
    for a in &mut list {
        a["roles"] = json!(a["id"].as_i64().and_then(|i| roles.get(&i)));
    }
    let mut list = Value::Array(list);
    browse::mark(db, &mut list)?;
    let Value::Array(list) = list else { unreachable!() };
    Ok((name, list))
}

/// 音樂庫裡這個人的編號；不確定時沒有。
pub fn sure(db: &Connection, person: i64, key: &str) -> Result<Option<String>> {
    let sure: Option<String> = db.query_row("SELECT ref FROM x_item WHERE kind='person' AND key=? AND state='ok'", [key], |r| r.get(0)).optional().map_err(err)?;
    let id = match sure {
        Some(id) => Some(id),
        None => db.query_row("SELECT min(ref) FROM x_hint WHERE key=?", [key], |r| r.get(0)).map_err(err)?,
    };
    // 和專輯頁連過來的條件一樣
    let Some(id) = id.filter(|i| local::is_mbid(i)) else { return Ok(None) };
    Ok(local::who(db, &id)?.filter(|w| w.0 == person).map(|_| id))
}

/// 這個人在線上資料裡參與、音樂庫的標籤沒有寫的專輯。編號不確定時是空的。
pub fn beyond(db: &Connection, person: i64, key: &str) -> Result<Vec<Value>> {
    let Some(id) = sure(db, person, key)? else { return Ok(Vec::new()) };
    let mut list = albums(db, &id)?.1;
    let mut own = db.prepare_cached("SELECT EXISTS(SELECT 1 FROM credits c JOIN tracks t ON t.id=c.track_id WHERE t.album_id IN (SELECT value FROM json_each(?1)) AND ?2 IN (c.person_id,c.char_id))
        OR EXISTS(SELECT 1 FROM album_artists WHERE album_id IN (SELECT value FROM json_each(?1)) AND ?2 IN (person_id,char_id))").map_err(err)?;
    let mut keep = Vec::new();
    for a in &list {
        let whole = discs::whole(db, a["id"].as_i64().unwrap_or_default())?;
        keep.push(!own.query_row(params![json!(whole).to_string(), person], |r| r.get::<_, bool>(0)).map_err(err)?);
    }
    let mut keep = keep.into_iter();
    list.retain(|_| keep.next() == Some(true));
    Ok(list)
}

impl Ext {
    /// 只讀已經有的資料，不查網路。音樂庫裡有這個人時，`person` 是他的編號。
    pub fn crew_view(&self, id: &str) -> Result<Option<Value>> {
        if !local::is_mbid(id) {
            return Ok(None);
        }
        self.db.read(|db| {
            let (name, list) = albums(db, id)?;
            Ok(Some(json!({"name": name, "person": local::who(db, id)?.map(|w| w.0), "albums": list, "songs": credit::songs_of(db, id)?})))
        })
    }
}
