//! 那一季的歌：音樂庫裡有的動畫主題歌，照作品開播的那一季分。
//!
//! 哪一天開播在 `songs.db` 的 `air`；以前下載的沒有這張表，要再下載一次。一月到三月是冬、四月到六月是春，月底開播的算下一季。
use crate::ext::judge::tkey;
use crate::ext::songs;
use crate::ext::store;
use crate::library::Result;
use crate::server::{internal, ok, Ctx, Reply};
use axum::extract::State;
use rusqlite::Connection;
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashMap};
use std::path::Path;

/// 這個月的幾號之後開播的，算下一季。
const LAST: i64 = 20;

/// 名稱（或比對鍵）與年份 → 哪一天開播。
type Days = HashMap<(String, i64), i64>;
/// 種類、比對鍵、編號、長度。
type Songs = Vec<(i64, String, i64, f64)>;
/// 開播日、名稱、鍵 → 歌。
type Works = BTreeMap<(i64, String, String), Songs>;

/// `20100406` → 2010 年第 2 季。
fn season(day: i64) -> (i64, i64) {
    let (y, m, d) = (day / 10_000, day / 100 % 100, day % 100);
    let q = (m - 1) / 3 + i64::from(m % 3 == 0 && d >= LAST);
    (y + q / 4, q % 4 + 1)
}

/// 每一季有哪些作品與歌，新的在前。同一部的同一首歌有好幾個版本時，放最長的。
pub fn list(db: &Connection, book: &Path) -> Result<Option<Vec<Value>>> {
    let Some(air) = songs::aired(book)? else { return Ok(None) };
    // 名稱與年份對得上的那一部；好幾季都用的歌只寫了系列名稱，算最早的那一季
    let (mut full, mut line): (Days, Days) = Default::default();
    for (title, year, day) in air {
        let first = |m: &mut Days, k: String| m.entry((k, year)).and_modify(|d| *d = (*d).min(day)).or_insert(day).to_owned();
        first(&mut line, tkey(&songs::series(&title)));
        first(&mut full, title);
    }
    let long: HashMap<i64, (String, f64)> = db.prepare("SELECT id,title,COALESCE(dur,0) FROM tracks").and_then(|mut q| q.query_map([], |r| Ok((r.get(0)?, (r.get::<_, Option<String>>(1)?.unwrap_or_default(), r.get(2)?))))?.collect()).map_err(|e| e.to_string())?;
    // 季 → 作品（開播日、名稱）→ 歌
    let mut all: BTreeMap<(i64, i64), Works> = BTreeMap::new();
    let mut off: HashMap<String, bool> = HashMap::new();
    for t in songs::themes(db, "1", &[])? {
        let Some(year) = t.year else { continue };
        let Some(day) = full.get(&(t.full.clone(), year)).or_else(|| line.get(&(tkey(&t.full), year))) else { continue };
        let Some((title, dur)) = long.get(&t.id) else { continue };
        if !off.contains_key(&t.key) {
            off.insert(t.key.clone(), store::get(db, "work", &t.key)?.is_some_and(|x| x.state == "off"));
        }
        if off[&t.key] {
            continue;
        }
        let song = tkey(crate::radio::base(title));
        let here = all.entry(season(*day)).or_default().entry((*day, t.full.clone(), t.key.clone())).or_default();
        let u = t.uses.iter().min().copied().unwrap_or_default();
        match here.iter_mut().find(|x| x.1 == song) {
            // 整張一個檔的不算比較長
            Some(x) => if *dur > x.3 && *dur < 900.0 { (x.2, x.3) = (t.id, *dur) },
            None => here.push((u, song, t.id, *dur)),
        }
    }
    Ok(Some(all.into_iter().rev().map(|((year, q), works)| {
        let works: Vec<Value> = works.into_iter().map(|((_, title, key), mut l)| {
            l.sort_by(|a, b| (a.0, &a.1).cmp(&(b.0, &b.1)));
            json!({"key": key, "title": title, "songs": l.iter().map(|x| json!([x.2, x.0])).collect::<Vec<_>>()})
        }).collect();
        json!({"year": year, "q": q, "works": works})
    }).collect()))
}

pub async fn view(State(app): State<Ctx>) -> Reply {
    let me = app.clone();
    let l = app.query(move |db| { let _book = me.ext.offline.reading(); list(db, &me.ext.offline.book()) }).await.map_err(internal)?;
    ok(json!({"ready": l.is_some(), "list": l.unwrap_or_default()}))
}

#[cfg(test)]
mod tests {
    #[test]
    fn the_end_of_a_quarter_belongs_to_the_next() {
        for (day, want) in [(20100108, (2010, 1)), (20100319, (2010, 1)), (20100328, (2010, 2)), (20100406, (2010, 2)), (20100630, (2010, 3)), (20100901, (2010, 3)), (20101001, (2010, 4)), (20101225, (2011, 1)), (20101201, (2010, 4))] {
            assert_eq!(super::season(day), want, "{day}");
        }
    }
}
