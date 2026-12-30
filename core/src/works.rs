//! 作品總覽：音樂庫裡認得出來的動畫、遊戲與影視，以及屬於它的專輯和歌。
//! 都是從專輯與曲名推出來的，不另外存；片頭曲、片尾曲、插入歌看 `ext::songs`。種類、年份等已經查到的線上資料讀的時候才接上，不為這裡多查。
use crate::ext::{judge, songs as themes, view};
use crate::library::{self as lib, Result};
use crate::{browse, discs, editions};
use rusqlite::Connection;
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};

fn err(e: rusqlite::Error) -> String {
    e.to_string()
}

pub struct Work {
    pub key: String,
    pub name: String,
    pub albums: Vec<i64>,
    /// 專輯名稱沒提到、曲名自己寫明，或對到是主題歌的
    pub songs: Vec<i64>,
    /// 只靠主題歌認出來的動畫，哪一年
    pub anime: Option<i64>,
}

/// 曲名自己寫明是哪部作品的歌：作品的鍵與名稱，歌與專輯的編號。
pub fn named(db: &Connection) -> Result<Vec<(String, String, i64, i64)>> {
    let mut q = db.prepare_cached("SELECT t.id,t.title,t.album_id FROM tracks t WHERE instr(t.title,'「')>0 OR instr(t.title,'『')>0 ORDER BY t.id").map_err(err)?;
    let mut rows = q.query([]).map_err(err)?;
    let mut out = Vec::new();
    while let Some(r) = rows.next().map_err(err)? {
        if let Some(name) = judge::song_work(r.get_ref(1).map_err(err)?.as_str().unwrap_or_default()) {
            out.push((judge::tkey(&name), name, r.get(0).map_err(err)?, r.get(2).map_err(err)?));
        }
    }
    Ok(out)
}

/// 全部的作品，最近加入的在前。
pub fn all(db: &Connection) -> Result<Vec<Work>> {
    let (mut out, mut at): (Vec<Work>, HashMap<String, usize>) = Default::default();
    let mut put = |key: String, name: String| -> usize {
        *at.entry(key).or_insert_with_key(|key| {
            out.push(Work { key: key.clone(), name, albums: Vec::new(), songs: Vec::new(), anime: None });
            out.len() - 1
        })
    };
    let albums: Vec<(usize, i64)> = view::works(db)?.into_iter().map(|(key, name, id)| (put(key, name), id)).collect();
    let mut songs: Vec<(usize, i64, i64)> = named(db)?.into_iter().map(|(key, name, id, album)| (put(key, name), id, album)).collect();
    let sure = songs.iter().map(|x| x.0).chain(albums.iter().map(|x| x.0)).collect::<HashSet<_>>();
    let mut years: HashMap<usize, i64> = HashMap::new();
    let list = themes::themes(db, "1", &[])?;
    let (homes, hidden) = if list.is_empty() { Default::default() } else { (discs::homes(db)?, editions::hidden(db)?) };
    let home = |a: i64| homes.get(&a).copied().unwrap_or(a);
    let main: HashSet<(String, i64)> = list.iter().map(|t| (t.key.clone(), home(t.album))).collect();
    for t in list {
        // 收起來的版本：主要的那張也有這部的歌就不再列一次
        if hidden.get(&home(t.album)).is_some_and(|m| main.contains(&(t.key.clone(), *m))) {
            continue;
        }
        let n = put(t.key, t.name);
        songs.push((n, t.id, t.album));
        if !sure.contains(&n) {
            let y = years.entry(n).or_insert(t.year.unwrap_or(0));
            *y = (*y).min(t.year.unwrap_or(*y));
        }
    }
    years.into_iter().for_each(|(n, y)| out[n].anime = Some(y));
    let mut seen = HashSet::new();
    songs.retain(|x| seen.insert((x.0, x.1)));
    let own: HashSet<(usize, i64)> = albums.iter().copied().collect();
    albums.into_iter().for_each(|(n, id)| out[n].albums.push(id));
    songs.into_iter().filter(|x| !own.contains(&(x.0, x.2))).for_each(|(n, id, _)| out[n].songs.push(id));
    Ok(out)
}

/// 同一張專輯的其他版本不重複。多片套裝裡提到這部作品的那幾片才算，是不是別的版本看整套。
fn once(w: &Work, homes: &HashMap<i64, i64>, hidden: &HashMap<i64, i64>) -> Vec<i64> {
    let home = |a: &i64| homes.get(a).copied().unwrap_or(*a);
    let here: HashSet<i64> = w.albums.iter().map(home).collect();
    w.albums.iter().copied().filter(|a| hidden.get(&home(a)).is_none_or(|m| !here.contains(m))).collect()
}

/// 照年份排的歌，和作品頁列的相同。
pub fn tracks(db: &Connection, w: &Work) -> Result<Vec<i64>> {
    let albums = once(w, &discs::homes(db)?, &editions::hidden(db)?);
    lib::ids(db, &format!("SELECT t.id FROM tracks t{} JOIN albums a ON a.id=COALESCE(s.main,t.album_id)
        WHERE t.album_id IN (SELECT value FROM json_each(?)) OR t.id IN (SELECT value FROM json_each(?)) ORDER BY {ORDER},{}", lib::DISCS, lib::WITHIN), vec![json!(albums).to_string().into(), json!(w.songs).to_string().into()])
}

/// 沒寫年份的在最後。
const ORDER: &str = "a.year IS NULL,a.year,a.title,a.id";

/// 作品頁的專輯，照播放的順序。多片套裝算一張。
pub fn albums(db: &Connection, w: &Work) -> Result<Value> {
    let order = lib::ids(db, &format!("SELECT a.id FROM albums a WHERE a.n>0 AND a.id IN (SELECT COALESCE(s.main,j.value) FROM json_each(?) j LEFT JOIN lb_disc s ON s.album_id=j.value) ORDER BY {ORDER}"), vec![json!(w.albums).to_string().into()])?;
    let at: HashMap<i64, usize> = order.iter().enumerate().map(|x| (*x.1, x.0)).collect();
    let mut list = lib::albums_by_id(db, &order)?;
    list.sort_by_key(|a| a["id"].as_i64().and_then(|i| at.get(&i).copied()));
    let mut list = json!(list);
    browse::mark(db, &mut list)?;
    Ok(list)
}

/// 出發點存的編號：由鍵算出來，重開或重掃後不變。
pub fn number(key: &str) -> i64 {
    // 網頁的數字只到 53 位元
    (key.bytes().fold(0xcbf2_9ce4_8422_2325u64, |h, b| (h ^ u64::from(b)).wrapping_mul(0x100_0000_01b3)) >> 11) as i64
}

pub fn numbered(db: &Connection, n: i64) -> Result<Option<Work>> {
    let mut all = all(db)?;
    let mut at = all.iter().position(|w| number(&w.key) == n);
    if at.is_none() {
        // 可能是名稱改對以前存的
        let now = view::works_ever(db, "")?.into_iter().find(|w| number(&w.0) == n).map(|w| judge::tkey(&w.1));
        at = all.iter().position(|w| Some(&w.key) == now.as_ref());
    }
    Ok(at.map(|i| all.swap_remove(i)))
}

type Album = (Option<i64>, Option<String>, i64, String);

/// 年份、封面、首數與專輯名稱。`from` 決定編號是專輯還是歌。
fn facts(db: &Connection, id: &str, n: &str, from: &str, ids: Vec<i64>) -> Result<HashMap<i64, Album>> {
    let mut q = db.prepare_cached(&format!("SELECT {id},a.year,{},{n} FROM {from} WHERE {id} IN (SELECT value FROM json_each(?))", lib::COVER)).map_err(err)?;
    let r = q.query_map([json!(ids).to_string()], |r| Ok((r.get(0)?, (r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)))).map_err(err)?.collect::<rusqlite::Result<_>>();
    r.map_err(err)
}

/// 畫面要的內容：名稱、種類、年份、封面與首數。使用者說不要配對的不列。
pub fn list(db: &Connection, all: &[&Work]) -> Result<Vec<Value>> {
    let albums = facts(db, "a.id", "a.n,a.title", "albums a", all.iter().flat_map(|w| &w.albums).copied().collect())?;
    let songs = facts(db, "t.id", "1,''", "tracks t JOIN albums a ON a.id=t.album_id", all.iter().flat_map(|w| &w.songs).copied().collect())?;
    let kept = view::kept_works(db, &all.iter().map(|w| w.key.as_str()).collect::<Vec<_>>())?;
    let (homes, hidden) = (discs::homes(db)?, editions::hidden(db)?);
    Ok(all.iter().filter_map(|w| {
        // 說的是哪一部看全部的專輯，和作品頁一樣；使用者說不要配對的不列
        let x = kept.get(&w.key).map_or(Some(Value::Null), |k| {
            let said: Vec<(&str, Option<i64>)> = w.albums.iter().filter_map(|i| albums.get(i)).map(|a| (a.3.as_str(), a.0)).collect();
            k.shown(&w.key, &w.name, &said)
        })?;
        let mine: Vec<&Album> = once(w, &homes, &hidden).iter().filter_map(|i| albums.get(i)).chain(w.songs.iter().filter_map(|i| songs.get(i))).collect();
        let mut kinds: Vec<&str> = mine.iter().filter_map(|a| judge::work_kind(&a.3)).collect();
        kinds.sort_unstable();
        kinds.dedup();
        if kinds.is_empty() && w.anime.is_some() {
            kinds.push("anime");
        }
        let year = w.anime.filter(|y| *y > 0).or_else(|| mine.iter().filter_map(|a| a.0).filter(|y| *y > 0).min());
        Some(json!({"key": w.key, "title": x["title"].as_str().unwrap_or(&w.name), "kind": x["kind"].as_str().or(if kinds.len() == 1 { Some(kinds[0]) } else { None }), "year": x["year"].as_i64().or(year),
            "n": mine.iter().map(|a| a.2).sum::<i64>(), "cover": mine.iter().find_map(|a| a.1.as_deref())}))
    }).collect())
}
