//! 從音樂庫取出比對需要的內容。只有名稱、曲長、編號會被送出去，路徑不會離開這裡。
use super::judge::{self, tkey, Album, Person};
use super::net::Fail;
use crate::edit::has;
use crate::library::{self as lib, load_tags, Result};
use crate::names;
use rusqlite::{params, Connection, OptionalExtension};
use serde_json::Value;
use std::collections::{BTreeMap, HashSet};

fn err(e: impl std::fmt::Display) -> String {
    e.to_string()
}

fn texts(db: &Connection, sql: &str, id: i64) -> rusqlite::Result<Vec<String>> {
    db.prepare_cached(sql)?.query_map([id], |r| Ok(r.get::<_, Option<String>>(0)?.unwrap_or_default()))?.collect()
}

fn mbid(v: Option<&Value>) -> Option<String> {
    let s = v?.as_str()?.trim().to_ascii_lowercase();
    is_mbid(&s).then_some(s)
}

pub fn is_mbid(s: &str) -> bool {
    s.len() == 36 && s.bytes().enumerate().all(|(i, b)| if matches!(i, 8 | 13 | 18 | 23) { b == b'-' } else { b.is_ascii_hexdigit() })
}

/// 全部一致時才採用。
fn agreed(mut list: impl Iterator<Item = Option<String>>) -> Option<String> {
    let first = list.next()??;
    list.all(|x| x.as_deref() == Some(&first)).then_some(first)
}

/// tag 裡真的有寫這一項。沒有寫的時候，畫面上的名稱是檔名或資料夾名，不能送出去。
fn written(tags: &str, k: &str) -> bool {
    load_tags(tags).get(k).and_then(Value::as_str).is_some_and(|x| !x.trim().is_empty())
}

pub fn album_key(db: &Connection, id: i64) -> Result<Option<String>> {
    db.query_row("SELECT key FROM albums WHERE id=? AND n>0", [id], |r| r.get(0)).optional().map_err(err)
}

pub fn person_key(db: &Connection, id: i64) -> Result<Option<(String, bool)>> {
    db.query_row("SELECT key,is_char FROM people WHERE id=? AND n>0", [id], |r| Ok((r.get(0)?, r.get(1)?))).optional().map_err(err)
}

pub fn album(db: &Connection, key: &str) -> Result<Option<Album>> {
    type Head = (i64, String, String, Option<i64>, Option<String>, bool);
    let head: Option<Head> = db.query_row("SELECT id,title,artist,year,catalog,cover IS NOT NULL FROM albums WHERE key=? AND n>0", [key],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?))).optional().map_err(err)?;
    let Some((id, title, artist, year, catalog, cover)) = head else { return Ok(None) };
    let mut q = db.prepare_cached("SELECT t.title,COALESCE(t.dur,0),f.tags,t.disc,COALESCE(t.no,0) FROM tracks t JOIN files f ON f.id=t.id WHERE t.album_id=? ORDER BY t.disc,t.no,t.title").map_err(err)?;
    let rows: Vec<(String, f64, String, Option<i64>, i64)> = q.query_map([id], |r| Ok((r.get(0)?, r.get(1)?, r.get::<_, Option<String>>(2)?.unwrap_or_default(), r.get(3)?, r.get(4)?)))
        .map_err(err)?.collect::<rusqlite::Result<_>>().map_err(err)?;
    let who = |role: &str| texts(db, &format!("SELECT p.key FROM people p WHERE id IN (SELECT person_id FROM album_artists WHERE album_id=?1 UNION SELECT char_id FROM album_artists WHERE album_id=?1
        UNION SELECT c.person_id FROM credits c JOIN tracks t ON t.id=c.track_id WHERE t.album_id=?1{role} UNION SELECT c.char_id FROM credits c JOIN tracks t ON t.id=c.track_id WHERE t.album_id=?1{role})"), id).map_err(err);
    let (names, players) = (who("")?, who(" AND c.role='artist'")?);
    // 使用者更正過專輯名稱：當作有寫，tag 裡原本的編號指的是別張，不再採用
    let edited = has(db, "album", key, "title") || db.query_row("SELECT EXISTS(SELECT 1 FROM lb_edit e JOIN tracks t ON t.path=e.key WHERE t.album_id=? AND e.kind='track' AND e.field='album')", [id], |r| r.get(0)).map_err(err)?;
    Ok(Some(Album {
        id, key: key.into(), title, artist, year, cover,
        named: edited || rows.iter().any(|r| written(&r.2, "album")),
        names: names.into_iter().collect(),
        players: players.into_iter().collect(),
        catalog: judge::catalog(&catalog.unwrap_or_default()),
        mbid: agreed(rows.iter().map(|r| mbid(load_tags(&r.2).get("mb_album")))).filter(|_| !edited),
        discs: rows.iter().map(|r| r.3).collect::<HashSet<_>>().len(),
        last: rows.iter().map(|r| r.4).max().unwrap_or(0),
        tracks: rows.into_iter().map(|r| (r.0, r.1)).collect(),
    }))
}

/// 只有這一個人演出的曲目，tag 裡的演出者編號才確定是他。
const ALONE: &str = "FROM credits c JOIN files f ON f.id=c.track_id WHERE c.person_id=? AND c.role='artist' AND c.char_id IS NULL
        AND (SELECT COUNT(*) FROM credits o WHERE o.track_id=c.track_id AND o.role='artist')=1
        AND NOT EXISTS(SELECT 1 FROM lb_edit e WHERE e.kind='track' AND e.key=f.path AND (e.field='artist' OR e.field LIKE 'who:%')) LIMIT 60";

/// `a` 是用 tag 裡的編號查到的，是不是這個人。名字不同多半只是寫法不同；但「A×B」是一個名字、兩個編號，存下來的第一個只是 A。
/// 所以名字不同時，要有一首歌的檔案裡只登記一個編號。檔案都讀不到時照舊採用。
pub fn is_mine(db: &Connection, p: &Person, a: &Value) -> Result<bool> {
    if judge::same_name(p, a) {
        return Ok(true);
    }
    let mut read = false;
    for f in texts(db, &format!("SELECT f.path {ALONE}"), p.id).map_err(err)? {
        let Some(ids) = crate::tags::artist_ids(std::path::Path::new(crate::cue::real(&f))) else { continue };
        // 舊的格式會把好幾個接成一長串，那不是一個編號
        if ids.len() == 1 && ids.iter().all(|x| is_mbid(x)) {
            return Ok(true);
        }
        read = true;
    }
    Ok(!read)
}

pub fn person(db: &Connection, key: &str) -> Result<Option<Person>> {
    let head: Option<(i64, String, bool)> = db.query_row("SELECT id,name,is_char FROM people WHERE key=? AND n>0", [key], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?))).optional().map_err(err)?;
    let Some((id, name, is_char)) = head else { return Ok(None) };
    let set = |sql: &str| -> Result<HashSet<String>> { Ok(texts(db, sql, id).map_err(err)?.into_iter().filter(|x| !x.is_empty()).collect()) };
    let (mut titles, mut songs) = (HashSet::new(), Vec::new());
    let mut q = db.prepare_cached("SELECT t.title,COALESCE(t.dur,0),a.title,f.tags,MAX(c.role<>'artist'),MAX(c.role='artist') FROM credits c JOIN tracks t ON t.id=c.track_id JOIN files f ON f.id=t.id JOIN albums a ON a.id=t.album_id
        WHERE c.person_id=? GROUP BY t.id ORDER BY t.id LIMIT 400").map_err(err)?;
    let rows = q.query_map([id], |r| Ok((r.get::<_, String>(0)?, r.get::<_, f64>(1)?, r.get::<_, String>(2)?, r.get::<_, Option<String>>(3)?.unwrap_or_default(), r.get::<_, bool>(4)?, r.get::<_, bool>(5)?))).map_err(err)?;
    for row in rows {
        let (title, dur, album, tags, made, sung) = row.map_err(err)?;
        if written(&tags, "title") {
            songs.extend([(made, true), (sung, false)].into_iter().filter(|x| x.0).map(|x| judge::Song { title: title.clone(), dur, made: x.1 }));
        }
        if written(&tags, "album") {
            titles.insert(album);
        }
    }
    let mut titles: Vec<String> = titles.into_iter().collect();
    titles.sort();
    let mut albums: HashSet<String> = set("SELECT DISTINCT a.title FROM credits c JOIN tracks t ON t.id=c.track_id JOIN albums a ON a.id=t.album_id WHERE c.person_id=?1 OR c.char_id=?1")?;
    albums = albums.iter().map(|t| tkey(t)).filter(|t| !t.is_empty()).collect();
    let tags = texts(db, &format!("SELECT f.tags {ALONE}"), id).map_err(err)?;
    Ok(Some(Person {
        id, key: key.into(), name, is_char, albums, songs, titles,
        mbid: agreed(tags.iter().map(|t| mbid(load_tags(t).get("mb_artist"))).filter(Option::is_some)),
        cast: set("SELECT DISTINCT p.key FROM credits c JOIN people p ON p.id=CASE WHEN c.person_id=?1 THEN c.char_id ELSE c.person_id END WHERE (c.person_id=?1 AND c.char_id IS NOT NULL) OR c.char_id=?1")?,
        with: set("SELECT DISTINCT p.key FROM credits m JOIN credits c ON c.track_id=m.track_id JOIN people p ON p.id=c.person_id WHERE m.person_id=?1 AND c.person_id<>?1")?,
    }))
}

#[derive(Clone, Debug)]
pub struct Song {
    pub key: String,
    pub title: String,
    pub artist: String,
    pub album: String,
    pub dur: f64,
    pub path: String,
    /// 曲名來自 tag，不是檔名
    pub named: bool,
    /// 演唱者與角色的鍵
    pub names: Vec<String>,
    /// 他們已經查到的其他寫法，例如羅馬字
    pub also: Vec<String>,
}

pub(crate) fn song_key(title: &str, artist: &str, dur: f64) -> String {
    format!("{}|{}|{dur:.0}", tkey(title), names::key(artist))
}

/// 使用者選過歌詞、調過歌詞時間、拿掉過作品的歌：編號 → 那時的鍵。改了歌名、演出者之後鍵會不同，靠這個跟過去。
const KNOWN: &str = "song_keys";
const OWN: &str = "SELECT key FROM x_item WHERE kind IN ('lyrics','shift','song') AND by='user'";

type Known = BTreeMap<i64, String>;

fn known(db: &Connection) -> Option<Known> {
    lib::kv_get(db, KNOWN).and_then(|v| serde_json::from_value(v).ok())
}

/// 使用者剛對這首歌做過什麼。
pub(crate) fn remember(db: &Connection, id: i64, key: String) -> Result<()> {
    if let Some(path) = db.path().filter(|_| known(db).is_none()) {
        // 以前做過的先找出來。寫入用的連線可能比外部資料早開，看不到它
        follow(&lib::connect(std::path::Path::new(path))?)?;
    }
    let mut all = known(db).unwrap_or_default();
    if all.insert(id, key.clone()) != Some(key) {
        lib::kv_set(db, KNOWN, &serde_json::json!(all))?;
    }
    Ok(())
}

/// 重建索引之後：做過這些事的歌換了鍵的，做過的多抄一份到新的鍵；新的鍵上使用者自己選過的優先。
///
/// 長度沒變、只是改了名稱的全部跟著。同一個路徑換成長度不同的檔案時可能是另一份錄音，歌名與演出者都沒變的才跟，而且只跟拿掉的作品。
pub(crate) fn follow(db: &Connection) -> Result<()> {
    let own: HashSet<String> = db.prepare(OWN).map_err(err)?.query_map([], |r| r.get(0)).map_err(err)?.collect::<rusqlite::Result<_>>().map_err(err)?;
    let key = |r: &rusqlite::Row, i| Ok::<_, rusqlite::Error>(song_key(&r.get::<_, String>(i)?, &r.get::<_, Option<String>>(i + 1)?.unwrap_or_default(), r.get::<_, Option<f64>>(i + 2)?.unwrap_or(0.0)));
    let was = known(db);
    let mut all = match was.clone() {
        Some(k) => k,
        // 第一次：照現在的名稱找出是哪些歌
        None if own.is_empty() => Known::new(),
        None => db.prepare("SELECT id,title,artist,dur FROM tracks").map_err(err)?.query_map([], |r| Ok((r.get(0)?, key(r, 1)?))).map_err(err)?.filter(|r| r.as_ref().map_or(true, |x| own.contains(&x.1))).collect::<rusqlite::Result<_>>().map_err(err)?,
    };
    all.retain(|_, k| own.contains(k));
    for (id, old) in &mut all {
        let Some(new) = db.prepare_cached("SELECT title,artist,dur FROM tracks WHERE id=?").map_err(err)?.query_row([*id], |r| key(r, 0)).optional().map_err(err)?.filter(|k| k != old) else { continue };
        let (a, z) = (old.rsplit_once('|').unwrap_or_default(), new.rsplit_once('|').unwrap_or_default());
        if a.1 != z.1 && a.0 != z.0 {
            continue;
        }
        if a.1 == z.1 {
            db.execute("DELETE FROM x_item WHERE key=?1 AND kind IN ('lyrics','shift') AND by IS NOT 'user' AND EXISTS(SELECT 1 FROM x_item o WHERE o.key=?2 AND o.kind=x_item.kind AND o.by='user')", [&new, &*old]).map_err(err)?;
            db.execute("INSERT OR IGNORE INTO x_item(kind,key,state,ref,by,data,options,at,due,tries) SELECT kind,?1,state,ref,by,data,options,at,due,tries FROM x_item WHERE key=?2 AND kind IN ('lyrics','shift') AND by='user'", [&new, &*old]).map_err(err)?;
        }
        db.execute("INSERT OR IGNORE INTO x_item(kind,key,state,ref,by,data,options,at,due,tries) SELECT kind,?1,state,ref,by,data,options,at,due,tries FROM x_item WHERE key=?2 AND kind='song' AND by='user'", [&new, &*old]).map_err(err)?;
        *old = new;
    }
    if was.as_ref() != Some(&all) {
        lib::kv_set(db, KNOWN, &serde_json::json!(all))?;
    }
    Ok(())
}

/// 匯出調過的歌詞時間。存的是歌名、演唱者與長度，對回音樂庫裡的歌。
pub fn export_shifts(db: &Connection) -> Result<crate::export::Exported> {
    let mut out = Vec::new();
    if db.table_exists(Some("ext"), "x_item").map_err(err)? {
        let all: Vec<(String, String)> = db.prepare("SELECT key,data FROM ext.x_item WHERE kind='shift' AND by='user'").map_err(err)?
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?))).map_err(err)?.collect::<rusqlite::Result<_>>().map_err(err)?;
        let all: std::collections::HashMap<_, _> = all.into_iter().collect();
        if !all.is_empty() {
            let mut q = db.prepare("SELECT title,COALESCE(artist,''),COALESCE(dur,0),path FROM tracks ORDER BY id").map_err(err)?;
            let mut rows = q.query([]).map_err(err)?;
            while let Some(r) = rows.next().map_err(err)? {
                let get = |i| r.get::<_, String>(i).map_err(err);
                if let Some(v) = all.get(&song_key(&get(0)?, &get(1)?, r.get(2).map_err(err)?)) {
                    let mut s = crate::export::song(db, &get(3)?)?;
                    s["value"] = serde_json::from_str(v).unwrap_or_default();
                    out.push(s);
                }
            }
        }
    }
    Ok(crate::export::Exported::Json(serde_json::json!(out)))
}

pub fn song(db: &Connection, id: i64) -> Result<Option<Song>> {
    let head = db.query_row("SELECT t.title,t.artist,a.title,COALESCE(t.dur,0),t.path,f.tags,a.key FROM tracks t JOIN albums a ON a.id=t.album_id JOIN files f ON f.id=t.id WHERE t.id=?", [id],
        |r| {
            let tags = r.get::<_, Option<String>>(5)?.unwrap_or_default();
            let (path, key): (String, String) = (r.get(4)?, r.get(6)?);
            let album = if written(&tags, "album") || has(db, "album", &key, "title") || has(db, "track", &path, "album") { r.get(2)? } else { String::new() };
            let named = written(&tags, "title") || has(db, "track", &path, "title");
            Ok(Song { key: String::new(), title: r.get(0)?, artist: r.get::<_, Option<String>>(1)?.unwrap_or_default(), album, dur: r.get(3)?, path, named, names: Vec::new(), also: Vec::new() })
        })
        .optional().map_err(err)?;
    let Some(mut s) = head else { return Ok(None) };
    s.names = texts(db, "SELECT p.key FROM credits c JOIN people p ON p.id IN (c.person_id,c.char_id) WHERE c.track_id=? AND c.role='artist'", id).map_err(err)?;
    for data in texts(db, "SELECT data FROM x_item WHERE kind='person' AND state='ok' AND key IN (SELECT p.key FROM credits c JOIN people p ON p.id IN (c.person_id,c.char_id) WHERE c.track_id=? AND c.role='artist')", id).map_err(err)? {
        let v: serde_json::Value = serde_json::from_str(&data).unwrap_or_default();
        s.also.extend([&v["name"], &v["sort"]].into_iter().chain(super::judge::list(&v, "aliases")).filter_map(serde_json::Value::as_str).map(names::key).filter(|k| k.chars().count() >= 2));
    }
    s.key = song_key(&s.title, &s.artist, s.dur);
    Ok(Some(s))
}

/// 這個作品名稱至少在一張專輯的 tag 裡出現過，不是只來自資料夾名。
pub fn work_named(db: &Connection, key: &str) -> Result<bool> {
    for (_, _, id) in super::view::works(db)?.into_iter().filter(|w| w.0 == key) {
        if texts(db, "SELECT f.tags FROM files f JOIN tracks t ON t.id=f.id WHERE t.album_id=?", id).map_err(err)?.iter().any(|t| written(t, "album"))
            || album_key(db, id)?.is_some_and(|k| has(db, "album", &k, "title")) {
            return Ok(true);
        }
    }
    Ok(false)
}

/// 音樂庫裡對應到這個外部編號的人。沒有確定對應時回傳 None，不靠同名猜。
pub fn who(db: &Connection, mbid: &str) -> Result<Option<(i64, String)>> {
    if mbid.is_empty() {
        return Ok(None);
    }
    let one = |sql: &str| db.prepare_cached(sql).and_then(|mut q| q.query_row(params![mbid], |r| Ok((r.get(0)?, r.get(1)?))).optional()).map_err(err);
    if let Some(x) = one("SELECT p.id,p.name FROM x_item x JOIN people p ON p.key=x.key WHERE x.kind='person' AND x.ref=? AND x.state='ok' AND p.n>0 LIMIT 1")? {
        return Ok(Some(x));
    }
    one("SELECT p.id,p.name FROM x_hint h JOIN people p ON p.key=h.key WHERE h.ref=?1 AND p.n>0 AND NOT EXISTS(SELECT 1 FROM x_hint o WHERE o.key=h.key AND o.ref<>?1)
        AND NOT EXISTS(SELECT 1 FROM x_item x WHERE x.kind='person' AND x.key=h.key AND x.state IN ('ok','off') AND x.ref IS NOT ?1) LIMIT 1")
}

impl From<String> for Fail {
    fn from(e: String) -> Self {
        Fail::Bad(e)
    }
}
