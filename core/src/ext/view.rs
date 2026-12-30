//! 給介面看的內容：把外部資料接上音樂庫裡的人與專輯。
use super::{bangumi, cast, credit, crew, judge, local, songs, store, tag, which, zh, Ext};
use crate::library::{self as lib, Result};
use crate::{discs, names, works};
use rusqlite::Connection;
use serde_json::{json, Map, Value};
use std::collections::{HashMap, HashSet};

fn s<'a>(v: &'a Value, k: &str) -> &'a str {
    v[k].as_str().unwrap_or_default()
}

/// 音樂庫裡所有專輯名稱提到的作品：鍵、名稱。
pub fn work_names(db: &Connection) -> Result<Vec<(String, String)>> {
    let mut seen = HashSet::new();
    Ok(works(db)?.into_iter().map(|w| (w.0, w.1)).filter(|w| seen.insert(w.0.clone())).collect())
}

fn titles(db: &Connection) -> Result<Vec<(i64, String)>> {
    let mut q = db.prepare_cached("SELECT id,title FROM albums WHERE n>0 ORDER BY added DESC,id").map_err(|e| e.to_string())?;
    let all = q.query_map([], |r| Ok((r.get(0)?, r.get(1)?))).map_err(|e| e.to_string())?.collect::<rusqlite::Result<_>>();
    all.map_err(|e| e.to_string())
}

/// 鍵、名稱、專輯編號。
pub fn works(db: &Connection) -> Result<Vec<(String, String, i64)>> {
    Ok(titles(db)?.into_iter().flat_map(|(id, t)| judge::works(&t).into_iter().map(move |w| (judge::tkey(&w), w, id))).collect())
}

/// 同上，後面再接上 0.8.0 以前切壞的鍵，名稱仍是現在的。清單條件、電台與使用者的選擇裡存著的可能是那時的鍵。
/// 作品名是專輯名稱的一部分，專輯名稱裡沒有 `part` 的不必用兩套規則去認；空的就是全部。
pub fn works_ever(db: &Connection, part: &str) -> Result<Vec<(String, String, i64)>> {
    let (mut all, mut old) = (Vec::new(), Vec::new());
    for (id, t) in titles(db)?.into_iter().filter(|x| judge::tkey(&x.1).contains(part)) {
        let now: Vec<_> = judge::works(&t).into_iter().map(|w| (judge::tkey(&w), w, id)).collect();
        let was = judge::works_before(&t).into_iter().map(|w| judge::tkey(&w)).zip(&now);
        old.extend(was.filter(|(k, w)| *k != w.0).map(|(k, w)| (k, w.1.clone(), id)));
        all.extend(now);
    }
    all.append(&mut old);
    Ok(all)
}

/// 名稱改對了的作品：以前切壞的鍵、現在的鍵。以前的鍵現在是另一部作品的不列，不知道使用者說的是哪一部。
pub fn moved_works(db: &Connection) -> Result<Vec<(String, String)>> {
    let now = works(db)?.into_iter().map(|w| w.0).collect::<HashSet<_>>();
    let mut seen = HashSet::new();
    Ok(works_ever(db, "")?.into_iter().map(|(old, name, _)| (old, judge::tkey(&name))).filter(|x| x.0 != x.1 && !now.contains(&x.0) && seen.insert(x.clone())).collect())
}

/// 每一部作品的鍵、名稱，與提到它的專輯說了什麼。
pub fn said_of_works(db: &Connection) -> Result<Vec<(String, String, which::Said)>> {
    let mut q = db.prepare_cached("SELECT id,title,year FROM albums WHERE n>0").map_err(|e| e.to_string())?;
    let albums: HashMap<i64, (String, Option<i64>)> = q.query_map([], |r| Ok((r.get(0)?, (r.get(1)?, r.get(2)?)))).map_err(|e| e.to_string())?.collect::<rusqlite::Result<_>>().map_err(|e| e.to_string())?;
    let mut out: Vec<(String, String, Vec<i64>)> = Vec::new();
    let mut at: HashMap<String, usize> = HashMap::new();
    for (key, name, id) in works(db)? {
        let i = *at.entry(key).or_insert_with_key(|key| { out.push((key.clone(), name, Vec::new())); out.len() - 1 });
        out[i].2.push(id);
    }
    Ok(out.into_iter().map(|(key, name, ids)| {
        let mine: Vec<(&str, Option<i64>)> = ids.iter().filter_map(|i| albums.get(i)).map(|a| (a.0.as_str(), a.1)).collect();
        let said = which::Said::of(&name, &mine);
        (key, name, said)
    }).collect())
}

/// 提到這部作品的專輯：種類（說法不一時不判斷）與年份。
pub fn said_of_work(db: &Connection, key: &str) -> Result<which::Said> {
    let mut q = db.prepare_cached("SELECT title,year FROM albums WHERE n>0 ORDER BY added DESC,id").map_err(|e| e.to_string())?;
    let mut rows = q.query([]).map_err(|e| e.to_string())?;
    let (mut name, mut mine): (Option<String>, Vec<(String, Option<i64>)>) = Default::default();
    while let Some(r) = rows.next().map_err(|e| e.to_string())? {
        let title = r.get_ref(0).map_err(|e| e.to_string())?.as_str().unwrap_or_default();
        // 名稱裡沒有這幾個字的不必去認，每一頁都會用到，要快
        if judge::may_have(title, key) && judge::tkey(title).contains(key) {
            if let Some(w) = judge::works(title).into_iter().find(|w| judge::tkey(w) == key) {
                name.get_or_insert(w);
                mine.push((title.to_string(), r.get(1).map_err(|e| e.to_string())?));
            }
        }
    }
    let albums: Vec<(&str, Option<i64>)> = mine.iter().map(|a| (a.0.as_str(), a.1)).collect();
    Ok(which::Said::of(name.as_deref().unwrap_or_default(), &albums))
}

/// AniList、Wikidata、Bangumi 存著的紀錄。
#[derive(Default)]
pub struct Kept {
    anime: Option<store::Item>,
    work: Option<store::Item>,
    bangumi: Option<store::Item>,
}

impl Kept {
    /// 使用者自己選過的是 None，一律照他選的，不另外判斷。
    pub fn of(db: &Connection, key: &str) -> Result<Option<Self>> {
        let work = store::get(db, "work", key)?;
        Ok(if work.as_ref().is_some_and(|x| x.by == "user") { None } else { Some(Self { anime: store::get(db, "anime", key)?, work, bangumi: store::get(db, "bgm:work", key)? }) })
    }

    pub fn found(&self) -> which::Found<'_> {
        which::Found { anime: self.anime.as_ref(), work: self.work.as_ref(), bangumi: self.bangumi.as_ref() }
    }

    /// 總覽要的名稱、種類與年份；使用者說不要配對的是 None，認不出來的是空的。
    pub fn shown(&self, key: &str, name: &str, albums: &[(&str, Option<i64>)]) -> Option<Value> {
        let work = self.work.as_ref();
        if work.is_some_and(|x| x.state == "off") {
            return None;
        }
        let ok = |x: &Option<store::Item>| x.as_ref().filter(|x| x.state == "ok").map(|x| x.data.clone());
        // 只有曲名提到的沒有專輯可以比
        let one = if work.is_some_and(|x| x.by == "user") || albums.is_empty() { ok(&self.anime).or(ok(&self.work)).or(ok(&self.bangumi)) } else { self.found().settle(key, &which::Said::of(name, albums)).one.map(|x| x.1.clone()) };
        Some(one.unwrap_or_default())
    }
}

/// 一次讀很多部作品的，角色表那些用不到的不讀。
pub fn kept_works(db: &Connection, keys: &[&str]) -> Result<HashMap<String, Kept>> {
    let mut q = db.prepare_cached("SELECT key,kind,state,by,options,CASE WHEN state='ok' AND json_valid(data) THEN json_object('title',CASE WHEN kind<>'bgm:work' THEN data->'$.title' END,'kind',data->'$.kind','year',data->'$.year','format',data->'$.format',
            'sure',data->'$.sure','rule',data->'$.rule','cinema',data->'$.cinema','series',data->'$.series') WHEN json_valid(data) THEN data END
        FROM x_item WHERE kind IN ('anime','work','bgm:work') AND state IN ('ok','none','off') AND key IN (SELECT value FROM json_each(?))").map_err(|e| e.to_string())?;
    let mut rows = q.query([json!(keys).to_string()]).map_err(|e| e.to_string())?;
    let mut out: HashMap<String, Kept> = HashMap::new();
    while let Some(r) = rows.next().map_err(|e| e.to_string())? {
        let text = |i: usize| r.get::<_, Option<String>>(i).map(Option::unwrap_or_default).map_err(|e| e.to_string());
        let read = |i: usize| text(i).map(|x| serde_json::from_str::<Value>(&x).unwrap_or_default());
        let x = store::Item { state: text(2)?, by: text(3)?, options: read(4)?, data: read(5)?, ..Default::default() };
        let one = out.entry(text(0)?).or_default();
        *(match text(1)?.as_str() { "anime" => &mut one.anime, "work" => &mut one.work, _ => &mut one.bangumi }) = Some(x);
    }
    Ok(out)
}

/// 給 Bangumi 用的線索。專輯說的不是動畫、遊戲或影視時是 None。
pub fn clue_of_work(db: &Connection, key: &str) -> Result<Option<bangumi::Clue>> {
    let mine: Vec<(String, i64)> = works(db)?.into_iter().filter(|w| w.0 == key).map(|w| (w.1, w.2)).collect();
    let all = lib::albums_by_id(db, &mine.iter().map(|w| w.1).collect::<Vec<_>>())?;
    let (known, others) = match Kept::of(db, key)? {
        Some(x) => x.found().clue(key, &said_of_work(db, key)?),
        None => (known_work(db, key)?.and_then(|x| Some((s(&x, "kind").to_string(), x["year"].as_i64()?))), Vec::new()),
    };
    let albums: Vec<(&str, Option<i64>)> = all.iter().map(|a| (s(a, "title"), a["year"].as_i64())).collect();
    Ok(bangumi::Clue::of(mine.first().map_or("", |w| &w.0), &albums, people_on(db, mine.iter().map(|w| w.1))?, known).map(|c| bangumi::Clue { others, ..c }))
}

/// 提到這部作品的專輯上，所有人的鍵。
pub fn people_of_work(db: &Connection, key: &str) -> Result<HashSet<String>> {
    people_on(db, works(db)?.into_iter().filter(|w| w.0 == key).map(|w| w.2))
}

fn people_on(db: &Connection, albums: impl Iterator<Item = i64>) -> Result<HashSet<String>> {
    let mut out = HashSet::new();
    for id in albums.take(20) {
        if let Some(a) = local::album_key(db, id)?.map(|k| local::album(db, &k)).transpose()?.flatten() {
            out.extend(a.names);
        }
    }
    Ok(out)
}

/// 音檔裡或旁邊的歌詞。
/// 路徑不是真的檔案時（整軌裡分出來的歌），旁邊的歌詞是整張的，不算。
fn file_lyrics(song: &local::Song) -> Option<String> {
    let p = std::path::Path::new(&song.path);
    p.is_file().then(|| crate::tags::lyrics(p))?
}

/// 有時間的歌詞分成一行一行，沒有的整段照原樣。
fn words(text: &str) -> Value {
    let lines: Vec<Value> = super::fetch::verses(super::fetch::lrc(text)).into_iter().map(|(at, x)| std::iter::once(json!(at)).chain(x.into_iter().map(Value::from)).collect()).collect();
    if lines.is_empty() { json!({"plain": text}) } else { json!({"lines": lines}) }
}

/// Bangumi 的介紹：簡體轉成繁體，人名照音樂庫裡的寫法；`own` 是這個人的原名。
fn told(db: &Connection, text: &Value, own: &str) -> Result<Value> {
    let Some(text) = text.as_str() else { return Ok(Value::Null) };
    let mut q = db.prepare_cached("SELECT name FROM people WHERE n>0").map_err(|e| e.to_string())?;
    let mine: Vec<String> = q.query_map([], |r| r.get(0)).map_err(|e| e.to_string())?.collect::<rusqlite::Result<_>>().map_err(|e| e.to_string())?;
    let (text, lang) = zh::show(text, &zh::Names::new(text, mine.iter().map(String::as_str).chain([own])));
    Ok(json!({"text": text, "lang": lang}))
}

/// 使用者自己選過的作品：AniList 與 Wikidata 都有時以 AniList 為主。
fn known_work(db: &Connection, key: &str) -> Result<Option<Value>> {
    let ok = |kind| store::get(db, kind, key).map(|x| x.filter(|x| x.state == "ok").map(|x| x.data));
    Ok(ok("anime")?.or(ok("work")?))
}

/// 別處認出來了，Bangumi 卻沒有認出，或認成另一部。
pub fn unmatched_work(db: &Connection, key: &str) -> Result<bool> {
    let theirs = store::get(db, "bgm:work", key)?;
    Ok(known_work(db, key)?.zip(theirs).is_some_and(|(k, x)| x.state == "none" || (x.state == "ok" && !which::same(&k, &x.data))))
}

/// 別處沒有認出，或認出的只有名稱相同：要問 Bangumi 才知道是哪一部。
fn doubtful(db: &Connection, key: &str) -> Result<bool> {
    Ok(match Kept::of(db, key)? {
        Some(x) => x.found().settle(key, &said_of_work(db, key)?).doubt,
        None => known_work(db, key)?.is_none(),
    })
}

/// 作品的名稱、種類、年份；用 Bangumi 的種類與年份時，名稱照音樂庫的寫法。
fn work_info(db: &Connection, key: &str, name: &str) -> Result<Option<Value>> {
    if store::get(db, "work", key)?.is_some_and(|x| x.state == "off") {
        return Ok(None);
    }
    let mut out = json!({"key": key, "title": name, "tag": tag("work", key)});
    let more = store::get(db, "bgm:work", key)?.filter(|x| x.state == "ok").map(|x| x.data);
    let known = match Kept::of(db, key)? {
        Some(x) => x.found().settle(key, &said_of_work(db, key)?).one.map(|x| (x.0, x.1.clone())),
        None => known_work(db, key)?.map(|x| (which::From::AniList, x)).or(more.clone().map(|x| (which::From::Bangumi, x))),
    };
    let Some((from, d)) = known else { return Ok(Some(out)) };
    for k in ["title", "kind", "year", "url", "cast", "series"].iter().filter(|k| from != which::From::Bangumi || ["kind", "year", "url"].contains(k)) {
        out[k] = d[k].clone();
    }
    // 後來別處認出的是另一部時，介紹就不是它的
    if let Some(m) = more.filter(|m| from == which::From::Bangumi || which::same(&d, m)) {
        if out["year"].is_null() {
            out["year"] = m["year"].clone();
        }
        out["intro"] = m["intro"].clone();
    }
    Ok(Some(out))
}

/// 已經知道本機這個人是別的編號，就只是同名。
pub(super) fn another(db: &Connection, id: &str, name: &str) -> Result<bool> {
    Ok(!id.is_empty() && db.prepare_cached("SELECT EXISTS(SELECT 1 FROM x_item WHERE kind='person' AND key=?1 AND state='ok' AND ref<>?2)
        OR (EXISTS(SELECT 1 FROM x_hint WHERE key=?1) AND NOT EXISTS(SELECT 1 FROM x_hint WHERE key=?1 AND ref=?2))").and_then(|mut q| q.query_row([names::key(name).as_str(), id], |r| r.get(0))).map_err(|e| e.to_string())?)
}

/// 名字接上音樂庫：先看外部編號，其次是這一頁本來就有關聯的人；只有同名時不連。
fn link(db: &Connection, id: &str, name: &str, near: &HashMap<String, i64>) -> Result<Value> {
    let (key, other) = (names::key(name), another(db, id, name)?);
    let hit = local::who(db, id)?.or_else(|| near.get(&key).filter(|_| !other).map(|i| (*i, name.to_string())));
    Ok(match hit {
        Some((i, n)) => json!({"id": i, "name": n}),
        None => json!({"name": name}),
    })
}

fn near(db: &Connection, sql: &str, id: i64) -> Result<HashMap<String, i64>> {
    let mut q = db.prepare_cached(sql).map_err(|e| e.to_string())?;
    let r = q.query_map([id], |r| Ok((r.get(0)?, r.get(1)?))).map_err(|e| e.to_string())?.collect::<rusqlite::Result<_>>();
    r.map_err(|e| e.to_string())
}

/// 本機 tag 已經標明的職務，不必再補。
fn local_role(role: &str) -> Option<&'static str> {
    Some(match role {
        "composer" => "composer",
        "lyricist" | "writer" => "lyricist",
        "arranger" | "orchestrator" => "arranger",
        "vocal" | "lead vocals" | "performer" => "artist",
        _ => return None,
    })
}

impl Ext {
    fn state(&self, db: &Connection, kind: &'static str, key: &str) -> Result<(Map<String, Value>, Value)> {
        let x = store::get(db, kind, key)?.unwrap_or_default();
        let m = json!({"on": self.on(), "tag": tag(kind, key), "state": x.state, "by": x.by, "ref": x.id});
        let Value::Object(m) = m else { unreachable!() };
        Ok((m, if x.state == "ok" { x.data } else { Value::Null }))
    }

    // 每一頁都先要求更新、再讀內容：說「沒有在等」的時候，讀到的一定是最新的。

    pub fn album_view(&self, id: i64) -> Result<Option<Value>> {
        let Some(a) = self.db.read(|db| Ok(local::album_key(db, id)?.map(|k| local::album(db, &k)).transpose()?.flatten()))? else { return Ok(None) };
        let names: Vec<(String, String)> = judge::works(&a.title).into_iter().map(|w| (judge::tkey(&w), w)).collect();
        let mut busy = self.ask("album", &a.key, "") || self.ask_credit(&a.key);
        for (k, n) in names.iter().filter(|n| self.store.get("work", &n.0).is_none_or(|x| x.state != "off")) {
            let wait = self.ask("work", k, n) | self.ask("anime", k, n);
            busy |= wait || (self.db.read(|db| doubtful(db, k))? && self.ask("bgm:work", k, n));
        }
        busy |= !busy && self.no_art(&a) && self.ask("bgm:art", &a.key, "");
        self.db.read(|db| {
            let (mut m, d) = self.state(db, "album", &a.key)?;
            let near = near(db, "SELECT p.key,p.id FROM credits c JOIN tracks t ON t.id=c.track_id JOIN people p ON p.id=c.person_id WHERE t.album_id=?", id)?;
            let here = lib::rows(db, "SELECT DISTINCT c.role,p.key,p.id FROM credits c JOIN tracks t ON t.id=c.track_id JOIN people p ON p.id=c.person_id WHERE t.album_id IN (SELECT value FROM json_each(?))", vec![json!(discs::whole(db, id)?).to_string().into()])?;
            let (made, differ) = credit::of_album(db, id)?;
            // 標籤只寫了其中幾首時，補上的人也列出來
            let filled = |role: &str, id: &str, who: &Value| made.as_object().into_iter().flat_map(|m| m.values()).flat_map(|t| judge::list(t, role)).any(|p| if p["id"].is_null() { p["ref"] == id } else { p["id"] == who["id"] });
            let mut groups: Vec<(String, Vec<Value>)> = Vec::new();
            for x in judge::list(&d, "staff") {
                let (role, id, mut who) = (s(x, "role"), s(x, "ref"), link(db, s(x, "ref"), s(x, "name"), &near)?);
                // 音樂庫裡沒有的人，用編號連到他參與的專輯
                if who.get("id").is_none() && local::is_mbid(id) {
                    who["ref"] = json!(id);
                }
                if let Some(r) = local_role(role) {
                    // 本機已有這個職務的資料時，以本機為準
                    let known = here.iter().any(|h| s(h, "role") == r);
                    if known && (!filled(r, id, &who) || here.iter().any(|h| s(h, "role") == r && h["id"] == who["id"])) {
                        continue;
                    }
                }
                match groups.iter_mut().find(|g| g.0 == role) {
                    Some(g) => g.1.push(who),
                    None => groups.push((role.into(), vec![who])),
                }
            }
            m.insert("staff".into(), json!(groups.into_iter().map(|g| json!({"role": g.0, "people": g.1})).collect::<Vec<_>>()));
            m.insert("release".into(), if d.is_null() { Value::Null } else {
                Value::Object(d.as_object().into_iter().flatten().filter(|x| !matches!(x.0.as_str(), "staff" | "front" | "group" | "art")).map(|(k, v)| (k.clone(), v.clone())).collect())
            });
            let mut works = Vec::new();
            for (k, n) in &names {
                works.extend(work_info(db, k, n)?.map(|mut w| { w.as_object_mut().map(|o| (o.remove("cast"), o.remove("intro"))); w }));
            }
            m.insert("works".into(), json!(works));
            m.insert("made".into(), made);
            m.insert("differ".into(), differ);
            let here = json!(discs::whole(db, id)?).to_string();
            m.insert("songs".into(), songs::marks(db, "t.album_id IN (SELECT value FROM json_each(?))", &[&here])?);
            m.insert("taken".into(), songs::taken(db, &here)?);
            m.insert("busy".into(), json!(busy));
            Ok(Some(Value::Object(m)))
        })
    }

    pub fn person_view(&self, id: i64) -> Result<Option<Value>> {
        self.person_again(id, None)
    }

    /// `asked` 是這一頁打開時已經在問的動畫（上一次回傳的 `tags`）：頁面自己更新時不再多問別部。
    pub fn person_again(&self, id: i64, asked: Option<&str>) -> Result<Option<Value>> {
        let Some((key, is_char)) = self.db.read(|db| local::person_key(db, id))? else { return Ok(None) };
        let mut busy = self.ask("person", &key, "");
        let state = self.store.get("person", &key).map(|x| x.state).unwrap_or_default();
        busy |= state == "ok" && self.store.get("wiki", &key).is_some() && self.ask("wiki", &key, "");
        busy |= is_char && state != "off" && self.ask("char", &key, "");
        // 維基百科沒有介紹的才問 Bangumi；使用者自己選過的不問，以前自動配到的也不用
        let own = self.store.get("person", &key).is_some_and(|x| x.by == "user");
        let told_already = || self.store.get("wiki", &key).is_some_and(|w| w.state == "ok" && !w.data["bio"].is_null());
        busy |= !busy && !is_char && !own && !told_already() && self.ask("bgm:person", &key, "");
        // 配過音的人：他掛名的動畫有角色表才知道還配了誰。每次打開頁面最多問四部，下次打開再接著問
        let actor = self.on() && self.db.read(|db| db.query_row("SELECT EXISTS(SELECT 1 FROM credits WHERE person_id=? AND char_id IS NOT NULL)", [id], |r| r.get(0)).map_err(|e| e.to_string()))?;
        let shows = if actor { self.db.read(|db| cast::unseen(db, id, 4, |k| asked.is_none_or(|a| a.split(',').any(|x| x == tag("anime", k)))))? } else { Vec::new() };
        for (k, n) in &shows {
            busy |= self.ask("anime", k, n);
        }
        self.db.read(|db| {
            let (mut m, d) = self.state(db, "person", &key)?;
            m.insert("tags".into(), json!(shows.iter().map(|x| tag("anime", &x.0)).collect::<Vec<_>>()));
            let near = near(db, "SELECT p.key,p.id FROM people p WHERE id IN (SELECT person_id FROM credits WHERE char_id=?1 UNION SELECT char_id FROM credits WHERE person_id=?1
                UNION SELECT c.person_id FROM credits o JOIN credits c ON c.track_id=o.track_id WHERE o.person_id=?1)", id)?;
            let (mut groups, mut members, mut voices, mut cast, mut others) = (Vec::new(), Vec::new(), Vec::new(), Vec::new(), Vec::new());
            for x in judge::list(&d, "rels") {
                let (kind, back) = (s(x, "type"), x["back"] == true);
                let mut who = link(db, s(x, "ref"), s(x, "name"), &near)?;
                who["ended"] = x["ended"].clone();
                match kind {
                    "member of band" if back => members.push(who),
                    "member of band" => groups.push(who),
                    "voice actor" if back => cast.push(who),
                    "voice actor" => voices.push(who),
                    // 私人關係不顯示
                    "married" | "sibling" | "parent" | "involved with" => {}
                    _ => {
                        who["rel"] = json!(kind);
                        who["back"] = json!(back);
                        others.push(who);
                    }
                }
            }
            let name: String = db.query_row("SELECT name FROM people WHERE id=?", [id], |r| r.get(0)).map_err(|e| e.to_string())?;
            let (roles, by) = (if is_char { Vec::new() } else { cast::roles(db, &self.offline, id, &key)? }, cast::voices(db, &self.offline, id, &key, &name)?);
            m.insert("roles".into(), json!(roles));
            for (actor, who, w) in &by {
                if !cast.iter().any(|c: &Value| names::key(s(c, "name")) == names::key(actor)) {
                    let mut c = who.map_or(json!({"name": actor}), |id| json!({"id": id, "name": actor}));
                    if !w["from"].is_null() {
                        c["from"] = w["from"].clone();
                    }
                    cast.push(c);
                }
            }
            // 音樂庫裡有的排前面
            for l in [&mut groups, &mut members, &mut voices, &mut cast, &mut others] {
                l.sort_by_key(|w| w.get("id").is_none());
                l.truncate(120);
            }
            m.extend([("groups".into(), json!(groups)), ("members".into(), json!(members)), ("voices".into(), json!(voices)), ("cast".into(), json!(cast)), ("others".into(), json!(others))]);
            m.insert("crew".into(), json!(crew::beyond(db, id, &key)?));
            m.insert("songs".into(), json!(crew::sure(db, id, &key)?.map(|x| credit::songs_of(db, &x)).transpose()?.unwrap_or_default()));
            for k in ["aliases", "type", "begin", "end", "area"] {
                m.insert(k.into(), d[k].clone());
            }
            let w = store::get(db, "wiki", &key)?;
            if let Some(w) = w.as_ref().filter(|w| w.state == "ok" && !d.is_null()) {
                m.insert("bio".into(), json!({"text": w.data["bio"]["text"], "lang": w.data["bio"]["lang"]}));
                m.insert("photo".into(), w.data["photo"]["cover"].clone());
            }
            if let Some(b) = store::get(db, "bgm:person", &key)?.filter(|b| b.state == "ok" && m["by"] != "user") {
                if m.get("bio").is_none_or(|b| b["text"].is_null()) {
                    m.insert("bio".into(), told(db, &b.data["bio"], s(&b.data, "name"))?);
                }
                if m["begin"].is_null() {
                    m.insert("begin".into(), b.data["begin"].clone());
                }
            }
            if is_char {
                let c = store::get(db, "char", &key)?.filter(|c| c.state == "ok").map(|c| c.data).unwrap_or_default();
                let known: HashSet<String> = works(db)?.into_iter().map(|w| w.0).collect();
                let list: Vec<Value> = judge::list(&c, "works").map(|w| {
                    let k = judge::tkey(s(w, "title"));
                    json!({"title": w["title"], "year": w["year"], "key": known.contains(&k).then_some(k)})
                }).collect();
                m.insert("works".into(), json!(list));
            } else if !by.is_empty() {
                m.insert("works".into(), json!(by.into_iter().map(|x| x.2).collect::<Vec<_>>()));
            }
            m.insert("busy".into(), json!(busy));
            Ok(Some(Value::Object(m)))
        })
    }

    pub fn work_view(&self, key: &str) -> Result<Option<Value>> {
        self.work_among(key, &self.db.read(works::all)?)
    }

    /// 同上；`all` 是已經整理好的全部作品。
    pub fn work_among(&self, key: &str, all: &[works::Work]) -> Result<Option<Value>> {
        let Some(work) = all.iter().find(|w| w.key == key) else { return Ok(None) };
        let name = work.name.clone();
        let off = self.store.get("work", key).is_some_and(|x| x.state == "off");
        // 只有曲名提到的作品不去查
        let look = !off && !work.albums.is_empty();
        let (own, anime) = if look { (self.ask("work", key, &name), self.ask("anime", key, &name)) } else { (false, false) };
        // AniList 認得出來就可以找介紹，不必等 Wikidata；認不出來時要靠 Wikidata 才知道是哪一部
        let ready = !own || self.store.get("anime", key).is_some_and(|x| x.state == "ok");
        let busy = own | anime | (look && !anime && ready && self.ask("bgm:work", key, &name));
        self.db.read(|db| {
            let mut v = work_info(db, key, &name)?.unwrap_or(json!({"key": key, "title": name}));
            v["intro"] = told(db, &v["intro"], "")?;
            // 只靠主題歌認出來的，種類與年份從那裡來
            if let Some(y) = work.anime.filter(|_| !off) {
                if v["kind"].is_null() { v["kind"] = json!("anime") }
                if v["year"].is_null() && y > 0 { v["year"] = json!(y) }
            }
            v["songs"] = if off { json!([]) } else { songs::marks(db, "x.key=?", &[&key])? };
            // 重製版和原版同名，會在同一頁：不是這一頁說的那一部，就在歌旁邊寫年份。別的季度不算
            if let Some(page) = v["year"].as_i64() {
                let far: HashMap<i64, i64> = songs::themes(db, "x.key=?", &[&key])?.into_iter().filter(|t| judge::tkey(&t.full) == key).filter_map(|t| Some((t.id, t.year.filter(|y| (y - page).abs() >= 3)?))).collect();
                for x in v["songs"].as_array_mut().into_iter().flatten() {
                    if let Some(y) = x["id"].as_i64().and_then(|i| far.get(&i)) {
                        x["year"] = json!(y);
                    }
                }
            }
            let people = people_on(db, work.albums.iter().copied())?;
            let find = |n: &Value| -> Result<Value> {
                let n = n.as_str().unwrap_or_default();
                let k = names::key(n);
                // 這部作品的專輯上有這個人，才連過去
                let id = if people.contains(&k) { lib::ids(db, "SELECT id FROM people WHERE key=? AND n>0", vec![k.into()])?.first().copied() } else { None };
                Ok(id.map_or(json!({"name": n}), |id| json!({"id": id, "name": n})))
            };
            let mut cast = Vec::new();
            for c in judge::list(&v, "cast") {
                cast.push(json!({"char": find(&c["name"])?, "cv": judge::list(c, "cv").map(&find).collect::<Result<Vec<_>>>()?}));
            }
            v["cast"] = json!(cast);
            // 音樂庫裡有的作品才連過去
            let known: HashSet<&str> = all.iter().map(|w| w.key.as_str()).collect();
            v["series"] = json!(judge::list(&v, "series").map(|x| { let k = judge::tkey(s(x, "title")); json!({"title": x["title"], "rel": x["rel"], "year": x["year"], "key": (known.contains(k.as_str()) && k != key).then_some(k)}) }).collect::<Vec<_>>());
            v["albums"] = works::albums(db, work)?;
            v["tag"] = json!(tag("work", key));
            v["state"] = json!(store::get(db, "work", key)?.map(|x| x.state));
            v["busy"] = json!(busy);
            Ok(Some(v))
        })
    }

    /// 封面庫查過也沒有封面的專輯；使用者自己選過配對的不算。
    fn no_art(&self, a: &judge::Album) -> bool {
        let x = self.store.get("album", &a.key).filter(|x| x.by != "user");
        !a.cover && x.is_some_and(|x| x.state == "none" || (x.state == "ok" && self.store.get("art", &a.key).is_some_and(|r| r.state == "none")))
    }

    /// 使用者調過的歌詞時間（秒，正的是延後）；換了一份歌詞就不算數。
    fn shift(&self, key: &str, of: &str) -> f64 {
        self.store.get("shift", key).filter(|x| x.id == of).and_then(|x| x.data.as_f64()).filter(|t| t.abs() <= 60.0).unwrap_or(0.0)
    }

    pub fn set_shift(&self, id: i64, to: f64) -> Result<()> {
        let song = self.db.read(|db| local::song(db, id))?.ok_or("找不到")?;
        if !to.is_finite() || to.abs() > 60.0 {
            return Err("時間不正確".into());
        }
        if to == 0.0 {
            return self.store.forget("shift", &song.key);
        }
        let x = self.store.get("lyrics", &song.key);
        let of = if self.own_lyrics(&song, x.as_ref()).is_some() { "local".into() } else { x.map(|x| x.id).unwrap_or_default() };
        self.remember(id, &song.key);
        self.store.put("shift", &song.key, &store::Item { due: 1e18, ..store::Item::ok(&of, "user", json!((to * 100.0).round() / 100.0)) }).map(drop)
    }

    /// 要顯示的是本機的歌詞時才有；顯示和微調都看這裡，來源才會一致。`x` 是線上的那一份。
    /// 寫在 ID3 裡的 0.8.0 以前讀不到：那時候選過、調過時間的，或會跟著跑的線上歌詞照舊，不能更新之後變成別的、不會動的。
    fn own_lyrics(&self, song: &local::Song, x: Option<&store::Item>) -> Option<String> {
        let t = file_lyrics(song)?;
        let new = crate::tags::has_id3(&song.path) && !std::path::Path::new(&song.path).with_extension("lrc").is_file();
        let kept = |x: &store::Item| x.state == "ok" && (x.by == "user" || self.shift(&song.key, &x.id) != 0.0 || !s(&x.data, "synced").is_empty() && words(&t)["lines"].is_null());
        (!new || !x.is_some_and(kept)).then_some(t)
    }

    /// 歌詞：本機檔案優先。
    pub fn lyrics_view(&self, id: i64) -> Result<Option<Value>> {
        let Some(song) = self.db.read(|db| local::song(db, id))? else { return Ok(None) };
        if let Some(t) = self.own_lyrics(&song, self.store.get("lyrics", &song.key).as_ref()) {
            return Ok(Some(self.file_words(&song, &t)));
        }
        let busy = self.ask("lyrics", &song.key, &id.to_string());
        let x = self.store.get("lyrics", &song.key);
        let mut v = self.found_words(&song, x.as_ref());
        v["tag"] = json!(tag("lyrics", &song.key));
        v["state"] = json!(x.map(|x| x.state));
        v["busy"] = json!(busy);
        Ok(Some(v))
    }

    fn file_words(&self, song: &local::Song, text: &str) -> Value {
        let mut v = words(text);
        v["from"] = json!("local");
        v["shift"] = json!(self.shift(&song.key, "local"));
        v
    }

    fn found_words(&self, song: &local::Song, x: Option<&store::Item>) -> Value {
        let mut v = match x.filter(|x| x.state == "ok").map(|x| &x.data) {
            Some(d) if !s(d, "synced").is_empty() => words(s(d, "synced")),
            Some(d) if !s(d, "plain").is_empty() => json!({"plain": d["plain"]}),
            _ => json!({}),
        };
        v["from"] = json!("lrclib");
        v["shift"] = json!(self.shift(&song.key, x.map_or("", |x| &x.id)));
        v
    }

    /// 手機要存起來離線看的歌詞：只給現在就有的，**絕不向外部網站查**。
    /// 回傳記號與歌詞；記號和 `was` 相同就是沒變，不必再讀音檔。檔案暫時讀不到時歌詞是 None，手機留著原來的。
    pub fn lyrics_kept(&self, id: i64, was: &str) -> Result<Option<(String, Option<Value>)>> {
        let Some(song) = self.db.read(|db| local::song(db, id))? else { return Ok(None) };
        let path = std::path::Path::new(&song.path);
        let seen = |p: &std::path::Path| std::fs::metadata(p).ok().map(|m| (m.len(), m.modified().ok()));
        if std::fs::metadata(crate::cue::real(&song.path)).is_err() {
            return Ok(Some(("gone".into(), None)));
        }
        let (x, moved) = (self.store.get("lyrics", &song.key), self.store.get("shift", &song.key));
        let x = x.filter(|x| x.state == "ok");
        // 歌詞檔的讀法改過（3）：手機留著的可能是亂碼，有歌詞檔的都重拿一次
        let side = seen(&path.with_extension("lrc")).map(|x| (x, 3));
        // MP3 裡的歌詞以前讀不到，一樣重拿一次；選過的線上歌詞優先於它，所以也看是不是自己選的
        let own = if !crate::tags::has_id3(&song.path) { "" } else if x.as_ref().is_some_and(|x| x.by == "user") { "3" } else { "2" };
        let mark = tag("kept", &format!("{:?}{side:?}{:?}{:?}{own}", seen(path), x.as_ref().map(|x| (&x.id, x.data.to_string())), moved.map(|x| (x.id, x.data.to_string()))));
        if mark == was {
            return Ok(Some((mark, None)));
        }
        let v = match self.own_lyrics(&song, x.as_ref()) { Some(t) => self.file_words(&song, &t), None => self.found_words(&song, x.as_ref()) };
        Ok(Some((mark, Some(v))))
    }

    /// 播放中的歌：歌詞、專輯和人物都先查；下一首的歌詞也先準備好。
    pub fn playing(&self, id: i64, next: Option<i64>) {
        if !self.on() {
            return;
        }
        let mut want: Vec<(&'static str, String, String)> = Vec::new();
        let _ = self.db.read(|db| {
            for i in next.into_iter().chain([id]) {
                want.extend(local::song(db, i)?.map(|s| ("lyrics", s.key, i.to_string())));
            }
            let ids = |sql: &str| lib::rows(db, sql, vec![id.into()]);
            for r in ids("SELECT DISTINCT p.key FROM credits c JOIN people p ON p.id=c.person_id WHERE c.track_id=? AND p.is_char=0 LIMIT 6")? {
                want.push(("person", s(&r, "key").into(), String::new()));
            }
            for r in ids("SELECT a.key FROM tracks t JOIN albums a ON a.id=t.album_id WHERE t.id=?")? {
                want.push(("album", s(&r, "key").into(), String::new()));
            }
            Ok(())
        });
        for (kind, key, arg) in want {
            self.ask(kind, &key, &arg);
        }
    }

    /// 用到的外部內容、作者與授權，集中列在一頁：先是人物，再來是作品。
    pub fn sources(&self, limit: i64, offset: i64) -> Result<Value> {
        self.db.read(|db| {
            let names: HashMap<String, String> = work_names(db)?.into_iter().collect();
            let mut q = db.prepare_cached("SELECT id,name,data,kind FROM (
                SELECT p.id,p.name,x.data,x.kind,p.n,0 AS part FROM x_item x JOIN people p ON p.key=x.key WHERE x.kind='wiki' AND x.state='ok' AND p.n>0 AND (json_extract(x.data,'$.bio') IS NOT NULL OR json_extract(x.data,'$.photo') IS NOT NULL)
                UNION ALL SELECT p.id,p.name,x.data,x.kind,p.n,0 FROM x_item x JOIN people p ON p.key=x.key WHERE x.kind='bgm:person' AND x.state='ok' AND p.n>0 AND json_extract(x.data,'$.bio') IS NOT NULL
                    AND NOT EXISTS(SELECT 1 FROM x_item w WHERE w.key=x.key AND ((w.kind='wiki' AND w.state='ok' AND json_extract(w.data,'$.bio') IS NOT NULL) OR (w.kind='person' AND w.by='user')))
                UNION ALL SELECT NULL,x.key,x.data,x.kind,0,1 FROM x_item x WHERE x.kind='bgm:work' AND x.state='ok' AND x.key IN (SELECT value FROM json_each(?3)))
                ORDER BY part,n DESC,id,name LIMIT ?1 OFFSET ?2").map_err(|e| e.to_string())?;
            type Row = (Option<i64>, String, String, String);
            let known = json!(names.keys().collect::<Vec<_>>()).to_string();
            let all: Vec<Row> = q.query_map((limit, offset, known), |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))).map_err(|e| e.to_string())?
                .collect::<rusqlite::Result<_>>().map_err(|e| e.to_string())?;
            let safe = |u: &Value| u.as_str().filter(|u| super::net::is_source_page(u)).map(str::to_string);
            Ok(Value::Array(all.into_iter().map(|(id, name, d, kind)| {
                let d: Value = serde_json::from_str(&d).unwrap_or_default();
                if kind.starts_with("bgm:") {
                    let bio = json!({"site": "Bangumi", "title": d.get("title").or(d.get("name")), "url": safe(&d["url"])});
                    return json!({"id": id, "work": id.is_none().then_some(&name), "name": id.map_or_else(|| names.get(&name), |_| Some(&name)), "bio": bio});
                }
                let (b, p) = (&d["bio"], &d["photo"]);
                json!({"id": id, "name": name, "bio": b.is_object().then(|| json!({"site": "Wikipedia", "title": b["title"], "lang": b["lang"], "url": safe(&b["url"])})),
                       "photo": p.is_object().then(|| json!({"file": p["file"], "author": p["author"], "license": p["license"], "url": safe(&p["page"]), "license_url": safe(&p["license_url"])}))})
            }).collect()))
        })
    }
}
