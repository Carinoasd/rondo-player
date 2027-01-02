//! 在 Rondo 裡更正資料。更正只存在資料庫，音檔不動；每次建立索引時蓋在 tag 上面，
//! 所以重新掃描後還在，拿掉一項就回到 tag 原本的內容。
//!
//! 歌以路徑、專輯與人物以文字鍵對應，都不用編號。檔案搬家時由 `library` 把路徑與專輯的鍵一起改掉。
use crate::{discs, index};
use crate::library::{self as lib, Result};
use crate::names::{self, Credit};
use crate::undo::{self, Log};
use rusqlite::{params, Connection, OptionalExtension};
use serde_json::{json, Map, Value};
use std::collections::{HashMap, HashSet};
use std::path::Path;

pub const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS lb_edit(kind TEXT, key TEXT, field TEXT, value TEXT, at REAL, PRIMARY KEY(kind,key,field)) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS lb_cover(hash TEXT PRIMARY KEY, data BLOB, at REAL);
";

fn err(e: impl std::fmt::Display) -> String {
    e.to_string()
}

pub type Fields = HashMap<String, Value>;

/// 全部的更正，建立索引前一次讀進來。
#[derive(Default)]
pub struct Edits {
    track: HashMap<String, Fields>,
    album: HashMap<String, Fields>,
    person: HashMap<String, Fields>,
}

const WHO: &str = "who:";

impl Edits {
    pub fn load(db: &Connection) -> rusqlite::Result<Self> {
        let mut me = Self::default();
        let mut q = db.prepare_cached("SELECT kind,key,field,value FROM lb_edit")?;
        let mut rows = q.query([])?;
        while let Some(r) = rows.next()? {
            let (kind, key, field, value): (String, String, String, String) = (r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?);
            let map = match kind.as_str() {
                "track" => &mut me.track,
                "album" => &mut me.album,
                "person" => &mut me.person,
                _ => continue,
            };
            if let Ok(v) = serde_json::from_str(&value) {
                map.entry(key).or_default().insert(field, v);
            }
        }
        Ok(me)
    }

    pub fn track(&self, path: &str) -> Option<&Fields> {
        self.track.get(path)
    }

    pub fn album(&self, key: &str) -> Option<&Fields> {
        self.album.get(key)
    }

    pub fn name(&self, key: &str) -> Option<&str> {
        self.person.get(key)?.get("name")?.as_str()
    }

    /// 合併之後算在誰身上：對方的鍵，以及還沒有這個人時要用的名字。
    pub fn target(&self, key: &str) -> Option<(&str, &str)> {
        let mut at = None;
        let mut key = key;
        // 正常不會繞圈；資料庫被改壞時也要停得下來
        for _ in 0..32 {
            let Some(m) = self.person.get(key).and_then(|f| f.get("merge")) else { break };
            let (Some(k), Some(n)) = (m["key"].as_str(), m["name"].as_str()) else { break };
            at = Some((k, n));
            key = k;
        }
        at
    }

    fn who<'a>(&'a self, track: Option<&'a Fields>, name: &'a str) -> Vec<&'a str> {
        let k = names::key(name);
        if let Some(to) = track.and_then(|f| f.get(&format!("{WHO}{k}"))?.as_str()) {
            return vec![to];
        }
        match self.person.get(&k).and_then(|f| f.get("split")?.as_array()) {
            Some(v) => v.iter().filter_map(Value::as_str).collect(),
            None => vec![name],
        }
    }

    /// 沒有改過任何人，不必一個一個去看。
    fn nobody(&self, track: Option<&Fields>) -> bool {
        self.person.is_empty() && !track.is_some_and(|f| f.keys().any(|k| k.starts_with(WHO)))
    }

    /// 把「這首歌裡的這個人其實是別人」與「這個名字其實是好幾個人」套用到一串人名。
    pub fn cast(&self, track: Option<&Fields>, list: Vec<Credit>) -> Vec<Credit> {
        if self.nobody(track) {
            return list;
        }
        let (mut out, mut seen) = (Vec::new(), HashSet::new());
        let id = |n: &str| { let k = names::key(n); self.target(&k).map_or(k.clone(), |t| t.0.to_string()) };
        for c in &list {
            let chars: Vec<Option<&str>> = match c.character.as_deref().filter(|x| !x.is_empty()) {
                Some(x) => self.who(track, x).into_iter().map(Some).collect(),
                None => vec![None],
            };
            for name in self.who(track, &c.name) {
                for ch in &chars {
                    if seen.insert((id(name), ch.map(id))) {
                        out.push(Credit { name: name.into(), character: ch.map(str::to_string) });
                    }
                }
            }
        }
        out
    }

    fn shown(&self, track: Option<&Fields>, name: &str) -> Option<String> {
        let list = self.who(track, name);
        let new: Vec<&str> = list.iter().map(|n| {
            let k = names::key(n);
            let to = self.target(&k);
            self.name(to.map_or(k.as_str(), |t| t.0)).or(to.map(|t| t.1)).unwrap_or(n)
        }).collect();
        (new != [name]).then(|| new.join(", "))
    }

    /// 畫面上的演出者文字也換成更正後的名字。`list` 是從這段文字拆出來的人。
    pub fn text(&self, track: Option<&Fields>, text: String, list: &[Credit]) -> String {
        if self.nobody(track) {
            return text;
        }
        let mut names: Vec<(&str, Option<String>)> = list.iter().flat_map(|c| [Some(c.name.as_str()), c.character.as_deref()]).flatten()
            .filter(|n| !n.is_empty()).map(|n| (n, self.shown(track, n))).collect();
        if names.iter().all(|n| n.1.is_none()) {
            return text;
        }
        // 長的先比，「葵」不會換到「手嶌葵」裡面
        names.sort_by_key(|n| std::cmp::Reverse(n.0.len()));
        let (mut out, mut rest) = (String::new(), text.as_str());
        while let Some(c) = rest.chars().next() {
            let n = match names.iter().find(|n| rest.starts_with(n.0)) {
                Some((old, new)) => { out.push_str(new.as_deref().unwrap_or(old)); old.len() }
                None => { out.push(c); c.len_utf8() }
            };
            rest = &rest[n..];
        }
        out
    }
}

/// 使用者輸入的人名照原樣採用，不再拆。
pub fn credits(v: &Value) -> Vec<Credit> {
    v.as_array().into_iter().flatten().filter_map(|x| Some(Credit { name: x["name"].as_str()?.into(), character: x["char"].as_str().map(str::to_string) })).collect()
}

pub fn joined(list: &[Credit]) -> String {
    list.iter().map(|c| match &c.character {
        Some(ch) => format!("{ch} (CV. {})", c.name),
        None => c.name.clone(),
    }).collect::<Vec<_>>().join(", ")
}

pub(crate) fn people(v: &[Credit]) -> Value {
    v.iter().map(|c| match &c.character {
        Some(ch) => json!({"name": c.name, "char": ch}),
        None => json!({"name": c.name}),
    }).collect()
}

pub fn has(db: &Connection, kind: &str, key: &str, field: &str) -> bool {
    db.prepare_cached("SELECT 1 FROM lb_edit WHERE kind=? AND key=? AND field=?").and_then(|mut q| q.exists([kind, key, field])).unwrap_or(false)
}

// ---------- 修改 ----------

fn text(v: &Value, empty: bool) -> Result<Value> {
    let s = v.as_str().map(crate::text::strip).ok_or("要輸入文字")?;
    if s.is_empty() && !empty {
        return Err("不能是空的".into());
    }
    if s.chars().count() > 500 || s.chars().any(char::is_control) {
        return Err("文字太長，或含有不能用的字元".into());
    }
    Ok(json!(s))
}

/// 專輯的筆記最多幾個字。
const NOTE: usize = 2000;

fn number(v: &Value, top: i64) -> Result<Value> {
    v.as_i64().filter(|n| (0..=top).contains(n)).map(|n| json!(n)).ok_or_else(|| format!("要是 0 到 {top} 的數字"))
}

fn cast(v: &Value) -> Result<Value> {
    let list = v.as_array().filter(|l| l.len() <= 200).ok_or("人名清單不正確")?;
    let mut out = Vec::new();
    for x in list {
        let mut o = json!({"name": text(&x["name"], false)?});
        if x["char"].as_str().is_some_and(|c| !crate::text::strip(c).is_empty()) {
            o["char"] = text(&x["char"], false)?;
        }
        if names::key(o["name"].as_str().unwrap_or_default()).is_empty() {
            return Err("人名不能是空的".into());
        }
        if !out.contains(&o) {
            out.push(o);
        }
    }
    Ok(json!(out))
}

fn check(db: &Connection, kind: &str, field: &str, v: &Value) -> Result<Value> {
    Ok(match (kind, field) {
        ("track", "title" | "album") | ("album", "title") | ("person", "name") => text(v, false)?,
        ("track" | "album", "genre") | ("album", "label" | "catalog") => text(v, true)?,
        ("track" | "album", "year") => number(v, 9999)?,
        ("track", "track" | "disc") => number(v, 9999)?,
        ("track", "artist" | "composer" | "lyricist" | "arranger") | ("album", "artist") => cast(v)?,
        // 自己寫的，可以分行；清空就是拿掉，不存空的
        ("album", "note") => {
            let s = v.as_str().map(|s| crate::text::strip(&s.replace("\r\n", "\n")).to_string()).filter(|s| !s.is_empty()).ok_or("要輸入文字")?;
            if s.chars().count() > NOTE || s.chars().any(|c| c.is_control() && c != '\n') {
                return Err("文字太長，或含有不能用的字元".into());
            }
            json!(s)
        }
        // 某一片的名字
        ("album", f) if discs::part(f).is_some() => text(v, false)?,
        ("album", "cover") => {
            let h = v.as_str().unwrap_or_default();
            let known = db.query_row("SELECT EXISTS(SELECT 1 FROM lb_cover WHERE hash=?)", [h], |r| r.get(0)).map_err(err)?;
            if known { json!(h) } else { return Err("找不到這張封面".into()) }
        }
        ("person", "split") => {
            let list = v.as_array().ok_or("要有兩個以上的人名")?.iter().map(|x| text(x, false)).collect::<Result<Vec<_>>>()?;
            let keys: HashSet<String> = list.iter().filter_map(Value::as_str).map(names::key).filter(|k| !k.is_empty()).collect();
            if keys.len() < 2 || keys.len() != list.len() || keys.len() > 50 {
                return Err("要有兩個以上不同的人名".into());
            }
            json!(list)
        }
        _ => return Err(format!("不能改這個欄位：{field}")),
    })
}

fn key_of(db: &Connection, kind: &str, id: i64) -> Result<String> {
    let sql = match kind {
        "track" => "SELECT path FROM files WHERE id=?",
        "album" => "SELECT key FROM albums WHERE id=?",
        "person" => "SELECT key FROM people WHERE id=?",
        _ => return Err("不認得的種類".into()),
    };
    db.prepare_cached(sql).map_err(err)?.query_row([id], |r| r.get(0)).optional().map_err(err)?.ok_or_else(|| "找不到這一項".into())
}

pub(crate) fn put(db: &Connection, kind: &str, key: &str, field: &str, v: Option<&Value>) -> Result<()> {
    write(db, kind, key, field, v.map(Value::to_string).as_deref())
}

/// 內容已經是存起來的樣子。
pub(crate) fn write(db: &Connection, kind: &str, key: &str, field: &str, v: Option<&str>) -> Result<()> {
    match v {
        Some(v) => db.prepare_cached("INSERT INTO lb_edit VALUES(?,?,?,?,?) ON CONFLICT(kind,key,field) DO UPDATE SET value=excluded.value,at=excluded.at")
            .and_then(|mut q| q.execute(params![kind, key, field, v, lib::now()])),
        None => db.prepare_cached("DELETE FROM lb_edit WHERE kind=? AND key=? AND field=?").and_then(|mut q| q.execute([kind, key, field])),
    }.map(drop).map_err(err)
}

/// 這個人出現在哪些專輯；鍵先換成合併之後的人。
pub(crate) fn albums_of(db: &Connection, edits: &Edits, key: &str, out: &mut HashSet<i64>) -> Result<()> {
    let key = edits.target(key).map_or(key, |t| t.0);
    out.extend(lib::ids(db, "SELECT t.album_id FROM credits c JOIN tracks t ON t.id=c.track_id WHERE c.person_id=(SELECT id FROM people WHERE key=?1)
        UNION SELECT t.album_id FROM credits c JOIN tracks t ON t.id=c.track_id WHERE c.char_id=(SELECT id FROM people WHERE key=?1)
        UNION SELECT album_id FROM album_artists WHERE person_id=(SELECT id FROM people WHERE key=?1)
        UNION SELECT album_id FROM album_artists WHERE char_id=(SELECT id FROM people WHERE key=?1)", vec![key.to_string().into()])?);
    Ok(())
}

/// 一次最多幾項：整批算完才存，中間別的寫入都要等。
const MOST: usize = 20_000;

/// 修改一批項目；值是 null 就還原那一項。全部成功才存。回傳需要重建索引的專輯。
///
/// 人物的 `merge` 是對方的編號；`apart` 是 `{name, albums|tracks}`：這些專輯（歌）裡的這個人其實是另一個同名的人。
pub fn set(db: &mut Connection, kind: &str, ids: &[i64], fields: &Map<String, Value>) -> Result<HashSet<i64>> {
    change(db, kind, ids, fields).map(|x| x.0)
}

/// 同 `set`，另外回傳這是哪一次，用來復原（見 `undo.rs`）；沒有真的改到，或有不能復原的欄位時沒有。
pub fn change(db: &mut Connection, kind: &str, ids: &[i64], fields: &Map<String, Value>) -> Result<(HashSet<i64>, Option<i64>)> {
    if ids.is_empty() || fields.is_empty() {
        return Err("沒有要改的內容".into());
    }
    if ids.len() > MOST {
        return Err(format!("一次最多更正 {MOST} 項，請分批"));
    }
    let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate).map_err(err)?;
    let edits = Edits::load(&tx).map_err(err)?;
    let mut log = Log::start(&tx, kind)?;
    let mut hit = HashSet::new();
    let mut checked = Vec::new();
    for (f, v) in fields {
        checked.push((f.as_str(), v, match (f.as_str(), kind) {
            ("merge" | "apart", "person") => None,
            _ if v.is_null() => None,
            _ => Some(check(&tx, kind, f, v)?),
        }));
    }
    for id in ids {
        let key = key_of(&tx, kind, *id)?;
        match kind {
            "track" => hit.extend(lib::ids(&tx, "SELECT album_id FROM tracks WHERE id=?", vec![(*id).into()])?),
            "album" => { hit.insert(*id); }
            _ => albums_of(&tx, &edits, &key, &mut hit)?,
        }
        for (field, raw, value) in &checked {
            match (kind, *field) {
                ("person", "merge") if !raw.is_null() => merge(&tx, &key, raw)?,
                ("person", "apart") => apart(&tx, &edits, &key, raw, &mut hit)?,
                ("person", "split") => {
                    // 還原時，拆出來的每個人都要重算
                    for part in edits.person.get(&key).and_then(|f| f.get("split")?.as_array()).into_iter().flatten().filter_map(Value::as_str) {
                        albums_of(&tx, &edits, &names::key(part), &mut hit)?;
                    }
                    crate::playlist::parted(&tx, &key)?;
                    for part in value.as_ref().and_then(Value::as_array).into_iter().flatten().filter_map(Value::as_str) {
                        let k = names::key(part);
                        let (k, name) = edits.target(&k).unwrap_or((&k, part));
                        if k != key {
                            crate::playlist::merged(&tx, &key, k, name)?;
                        }
                    }
                    put(&tx, kind, &key, field, value.as_ref())?;
                }
                ("person", "merge") => {
                    crate::playlist::parted(&tx, &key)?;
                    put(&tx, kind, &key, field, None)?;
                }
                _ => log.put(&tx, kind, &key, field, value.as_ref())?,
            }
            if *field == "cover" {
                // 還原之後要重新從檔案取
                tx.execute("UPDATE albums SET cover_sig=NULL WHERE id=?", [id]).map_err(err)?;
            }
        }
    }
    let batch = log.end(&tx)?.filter(|_| fields.keys().all(|f| undo::plain(kind, f)));
    finish(tx, &hit)?;
    Ok((hit, batch))
}

pub(crate) fn finish(tx: rusqlite::Transaction, hit: &HashSet<i64>) -> Result<()> {
    // 還沒重建索引就關掉程式時，下次開啟會接著做
    for id in hit {
        tx.prepare_cached("INSERT OR IGNORE INTO lb_todo VALUES('album',?)").map_err(err)?.execute([id]).map_err(err)?;
    }
    // 換掉的封面留一個月，還能復原的也留著，之後才清
    tx.execute("DELETE FROM lb_cover WHERE at<? AND hash NOT IN (SELECT json_extract(value,'$') FROM lb_edit WHERE field='cover') AND NOT EXISTS(SELECT 1 FROM lb_undo WHERE old='\"'||hash||'\"' OR instr(home,hash))", [lib::now() - 30.0 * 86400.0]).map_err(err)?;
    tx.commit().map_err(err)
}

/// 這個人目前算在誰身上；沒有合併過就是自己。
pub fn current(db: &Connection, key: &str) -> Result<String> {
    let mut at = key.to_string();
    // 同 `Edits::target`：被改壞繞圈時也要停得下來
    for _ in 0..32 {
        let next: Option<Option<String>> = db.prepare_cached("SELECT CASE WHEN json_valid(value) THEN value->>'$.key' END FROM lb_edit WHERE kind='person' AND key=? AND field='merge'").map_err(err)?
            .query_row([&at], |r| r.get(0)).optional().map_err(err)?;
        let Some(Some(k)) = next else { break };
        at = k;
    }
    Ok(at)
}

/// 同 `current`；拆成好幾個人的，回傳拆出來的每一個。
pub fn parts(db: &Connection, key: &str) -> Result<Vec<String>> {
    let split: Option<String> = db.prepare_cached("SELECT value FROM lb_edit WHERE kind='person' AND key=? AND field='split' AND json_valid(value)").map_err(err)?.query_row([key], |r| r.get(0)).optional().map_err(err)?;
    let list: Vec<String> = split.and_then(|s| serde_json::from_str(&s).ok()).unwrap_or_default();
    if list.is_empty() {
        return Ok(vec![current(db, key)?]);
    }
    list.iter().map(|n| current(db, &names::key(n))).collect()
}

fn merge(db: &Connection, key: &str, to: &Value) -> Result<()> {
    let edits = Edits::load(db).map_err(err)?;
    let id = to.as_i64().ok_or("要選擇合併到哪個人")?;
    let (to, name): (String, String) = db.query_row("SELECT key,name FROM people WHERE id=?", [id], |r| Ok((r.get(0)?, r.get(1)?))).optional().map_err(err)?.ok_or("找不到這個人")?;
    if to == key {
        return Err("不能合併到自己".into());
    }
    let (to, name) = match edits.target(&to) {
        // 對方原本併在自己身上：改成反過來
        Some((k, _)) if k == key => {
            crate::playlist::parted(db, &to)?;
            put(db, "person", &to, "merge", None)?;
            (to, name)
        }
        Some((k, n)) => (k.into(), n.into()),
        None => (to, name),
    };
    crate::playlist::parted(db, key)?;
    crate::playlist::merged(db, key, &to, &name)?;
    put(db, "person", key, "merge", Some(&json!({"key": to, "name": name})))
}

/// 演出者是整張專輯的，所以整張都分出去時，專輯也要記一份。
fn apart(db: &Connection, edits: &Edits, key: &str, v: &Value, hit: &mut HashSet<i64>) -> Result<()> {
    let list = |k: &str| v[k].as_array().map(|l| l.iter().filter_map(Value::as_i64).collect::<Vec<_>>()).unwrap_or_default();
    let mut tracks = list("tracks");
    for a in discs::every(db, &list("albums"))? {
        tracks.extend(lib::ids(db, "SELECT id FROM tracks WHERE album_id=?", vec![a.into()])?);
    }
    let name = if v["name"].is_null() { None } else { Some(text(&v["name"], false)?) };
    if tracks.is_empty() || name.as_ref().and_then(Value::as_str).is_some_and(|n| names::key(n) == key || names::key(n).is_empty()) {
        return Err("要選擇歌曲，並取一個不同的名字".into());
    }
    // 併進來的寫法也一起換
    let mut keys = vec![key.to_string()];
    keys.extend(edits.person.keys().filter(|k| edits.target(k).is_some_and(|t| t.0 == key)).cloned());
    let picked: HashSet<i64> = tracks.iter().copied().collect();
    let mut albums = HashSet::new();
    for id in tracks {
        let path = key_of(db, "track", id)?;
        for k in &keys {
            put(db, "track", &path, &format!("{WHO}{k}"), name.as_ref())?;
        }
        albums.extend(lib::ids(db, "SELECT album_id FROM tracks WHERE id=?", vec![id.into()])?);
    }
    for id in &albums {
        if name.is_none() || lib::ids(db, "SELECT id FROM tracks WHERE album_id=?", vec![(*id).into()])?.iter().all(|t| picked.contains(t)) {
            let album = key_of(db, "album", *id)?;
            for k in &keys {
                put(db, "album", &album, &format!("{WHO}{k}"), name.as_ref())?;
            }
        }
    }
    hit.extend(albums);
    Ok(())
}

// ---------- 自己換的封面 ----------

/// 收下一張圖：重新編碼後存進資料庫，備份時才帶得走。回傳封面代號。
pub fn add_cover(db: &Connection, cache: &Path, data: &[u8]) -> Result<String> {
    let hash = crate::tags::outside_image(data, cache).ok_or("這個檔案不是能用的圖片")?;
    let large = std::fs::read(cache.join(format!("{hash}_l.jpg"))).map_err(err)?;
    db.execute("INSERT INTO lb_cover VALUES(?,?,?) ON CONFLICT(hash) DO UPDATE SET at=excluded.at", params![hash, large, lib::now()]).map_err(err)?;
    Ok(hash)
}

/// 縮圖資料夾被清掉或剛還原備份時，把自己換的封面放回去。
pub fn ensure_covers(db: &Connection, cache: &Path) -> Result<()> {
    let mut q = db.prepare("SELECT hash,data FROM lb_cover").map_err(err)?;
    let mut rows = q.query([]).map_err(err)?;
    while let Some(r) = rows.next().map_err(err)? {
        let hash: String = r.get(0).map_err(err)?;
        let named = hash.len() == 20 && hash.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'));
        if named && !cache.join(format!("{hash}_s.jpg")).exists() {
            if let Err(e) = r.get::<_, Vec<u8>>(1).map_err(err).and_then(|d| crate::tags::put_image(&hash, &d, cache)) {
                crate::log(&format!("放回封面失敗：{e}"));
            }
        }
    }
    Ok(())
}

// ---------- 查看 ----------

/// 這張專輯（多片套裝是每一片）的筆記。
pub fn note(db: &Connection, ids: &[i64]) -> Result<Option<String>> {
    db.prepare_cached("SELECT e.value->>'$' FROM json_each(?) j JOIN albums a ON a.id=j.value JOIN lb_edit e ON e.kind='album' AND e.key=a.key AND e.field='note' WHERE json_valid(e.value) ORDER BY j.key LIMIT 1")
        .and_then(|mut q| q.query_row([json!(ids).to_string()], |r| r.get(0)).optional()).map(Option::flatten).map_err(err)
}

/// 全部的筆記：專輯的編號與內容。
pub fn notes(db: &Connection) -> Result<Vec<(i64, String)>> {
    db.prepare_cached("SELECT a.id,e.value->>'$' FROM lb_edit e JOIN albums a ON a.key=e.key AND a.n>0 WHERE e.kind='album' AND e.field='note' AND json_valid(e.value) AND json_type(e.value)='text' ORDER BY e.at DESC,a.id")
        .and_then(|mut q| q.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?.collect()).map_err(err)
}

fn row(f: &str, original: Value, edits: Option<&Fields>) -> Value {
    let new = edits.and_then(|e| e.get(f));
    json!({"field": f, "value": new.unwrap_or(&original), "original": original, "edited": new.is_some()})
}

/// 每一項現在的內容、tag 原本的內容、有沒有改過。
pub fn view(db: &Connection, kind: &str, id: i64, roots: &[String]) -> Result<Option<Value>> {
    let Ok(key) = key_of(db, kind, id) else { return Ok(None) };
    let edits = Edits::load(db).map_err(err)?;
    let tag = |t: &Map<String, Value>, k: &str| t.get(k).cloned().unwrap_or_default();
    Ok(Some(match kind {
        "track" => {
            let raw = index::raw(db, "f.id=?", id, roots)?;
            let Some(x) = raw.first() else { return Ok(None) };
            let e = edits.track(&key);
            let mut out = vec![row("title", json!(x.title), e)];
            out.extend(x.credits.iter().map(|(r, c)| row(r, people(c), e)));
            out.extend(["album", "year", "genre", "disc", "track"].iter().map(|k| row(k, tag(&x.tags, k), e)));
            let who: Vec<Value> = e.into_iter().flatten().filter_map(|(f, v)| Some(json!({"key": f.strip_prefix(WHO)?, "name": v}))).collect();
            json!({"kind": kind, "id": id, "fields": out, "who": who})
        }
        "album" => {
            let raw = index::raw(db, "f.id IN (SELECT id FROM tracks WHERE album_id=?)", id, roots)?;
            if raw.is_empty() {
                return Ok(None);
            }
            let h = index::Head::of(&raw.iter().collect::<Vec<_>>());
            let e = edits.album(&key);
            let genre = raw.iter().map(|x| tag(&x.tags, "genre")).find(|g| !g.is_null()).unwrap_or_default();
            json!({"kind": kind, "id": id, "fields": [row("title", json!(h.title), e), row("artist", people(&h.who), e), row("year", json!(h.year), e),
                row("genre", genre, e), row("label", json!(h.label), e), row("catalog", json!(h.catalog), e), row("cover", Value::Null, e), row("note", Value::Null, e)]})
        }
        _ => {
            let e = edits.person.get(&key);
            let own: Option<String> = db.query_row("SELECT name FROM lb_spell WHERE person_id=? GROUP BY name ORDER BY MAX(own) DESC,SUM(n) DESC,MIN(at) LIMIT 1", [id], |r| r.get(0)).optional().map_err(err)?;
            let shown: String = db.query_row("SELECT name FROM people WHERE id=?", [id], |r| r.get(0)).map_err(err)?;
            // 直接或輾轉併到這個人身上的
            let mut merged = Vec::new();
            for k in edits.person.keys().filter(|k| edits.target(k).is_some_and(|t| t.0 == key)) {
                merged.extend(lib::rows(db, "SELECT id,name FROM people WHERE key=?", vec![k.clone().into()])?);
            }
            merged.sort_by_key(|m| m["id"].as_i64());
            // 從這個人分出去的
            let parts = lib::rows(db, "SELECT json_extract(e.value,'$') name,COUNT(*) n,json_group_array(DISTINCT t.album_id) albums FROM lb_edit e JOIN tracks t ON t.path=e.key
                WHERE e.kind='track' AND e.field=? GROUP BY 1 ORDER BY 1", vec![format!("{WHO}{key}").into()])?;
            json!({"kind": kind, "id": id, "fields": [row("name", json!(own.unwrap_or(shown)), e), row("split", Value::Null, e)], "merged": merged, "apart": parts,
                "into": edits.target(&key).map(|t| t.1)})
        }
    }))
}

/// 全部改過的項目，新的在前。多片套裝的每一片都改成一樣的，只列一次；片名是各片自己的，都列。
pub fn all(db: &Connection, limit: i64, offset: i64) -> Result<Vec<Value>> {
    let mut out = lib::rows(db, "SELECT e.kind,e.field,e.value,e.at,COALESCE(t.id,a.id,p.id) id,COALESCE(t.title,a.title,p.name) name FROM lb_edit e
        LEFT JOIN tracks t ON e.kind='track' AND t.path=e.key LEFT JOIN albums a ON e.kind='album' AND a.key=e.key AND a.n>0 LEFT JOIN people p ON e.kind='person' AND p.key=e.key
        WHERE COALESCE(t.id,a.id,p.id) IS NOT NULL AND e.field NOT IN ('into','sticker') AND NOT EXISTS(SELECT 1 FROM lb_disc d JOIN albums m ON m.id=d.main JOIN lb_edit o ON o.kind='album' AND o.key=m.key AND o.field=e.field AND o.value=e.value
            WHERE e.kind='album' AND e.field NOT LIKE 'part:%' AND d.album_id=a.id AND d.main<>a.id) ORDER BY e.at DESC,e.kind,e.key,e.field LIMIT ? OFFSET ?", vec![limit.into(), offset.into()])?;
    for r in &mut out {
        r["value"] = r["value"].as_str().and_then(|v| serde_json::from_str(v).ok()).unwrap_or_default();
    }
    Ok(out)
}
