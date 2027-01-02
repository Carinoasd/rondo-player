//! 聽歌統計：一段時間裡最常聽的歌、人物、專輯。只讀現有的播放紀錄，不另外存東西。
//!
//! 每週、每月從哪一刻開始由畫面決定再把起訖時間送來，這樣時區和日光節約時間都照使用者的電腦。
use crate::library::{self as lib, Result};
use crate::browse::{FACE, PHOTO};
use crate::brought;
use crate::works::{self, Work};
use rusqlite::Connection;
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};

const TRACKS: usize = 50;
const FEW: usize = 24;

fn err(e: rusqlite::Error) -> String {
    e.to_string()
}

/// 次數與最後一次的時間。
#[derive(Clone, Copy, Default)]
struct Heard {
    n: i64,
    last: f64,
}

impl Heard {
    fn add(&mut self, o: Heard) {
        self.n += o.n;
        self.last = self.last.max(o.last);
    }
}

/// 次數多的在前，相同時最近聽的在前。
fn top(all: &HashMap<i64, Heard>, n: usize) -> Vec<i64> {
    let mut list: Vec<(&i64, &Heard)> = all.iter().collect();
    list.sort_by(|a, b| b.1.n.cmp(&a.1.n).then(b.1.last.total_cmp(&a.1.last)).then(a.0.cmp(b.0)));
    list.into_iter().take(n).map(|x| *x.0).collect()
}

/// 依 `order` 排好，並補上次數。
fn ranked(order: &[i64], hits: &HashMap<i64, Heard>, found: Vec<Value>) -> Vec<Value> {
    let mut by: HashMap<i64, Value> = found.into_iter().filter_map(|x| Some((x["id"].as_i64()?, x))).collect();
    order.iter().filter_map(|i| {
        let mut x = by.remove(i)?;
        x["hits"] = json!(hits[i].n);
        Some(x)
    }).collect()
}

/// 只看歌、人物與專輯，沒有前一段可以比。
pub fn stats(db: &Connection, from: f64, to: f64) -> Result<Value> {
    full(db, from, to, None, &[])
}

/// `from`（含）到 `to`（不含）之間；單位是秒。不在音樂庫裡的檔案不算。
/// `before` 是要比的前一段，那時已經有紀錄才比；`all` 是音樂庫裡的作品。
pub fn full(db: &Connection, from: f64, to: f64, before: Option<(f64, f64)>, all: &[Work]) -> Result<Value> {
    // 整份紀錄只讀一次，在這裡加總；每一項各查一次的話，五萬次播放就要半秒
    let mut paths: HashMap<String, (Heard, f64, f64, i64)> = HashMap::new();
    let mut q = db.prepare_cached("SELECT path,at FROM plays WHERE path IS NOT NULL AND at IS NOT NULL").map_err(err)?;
    let mut rows = q.query([]).map_err(err)?;
    while let Some(r) = rows.next().map_err(err)? {
        let (path, at) = (r.get_ref(0).map_err(err)?.as_str().map_err(|e| e.to_string())?, r.get::<_, f64>(1).map_err(err)?);
        if !paths.contains_key(path) {
            paths.insert(path.into(), (Heard::default(), at, at, 0));
        }
        let x = paths.get_mut(path).expect("剛放進去");
        (x.1, x.2) = (x.1.min(at), x.2.max(at));
        if at >= from && at < to {
            x.0.add(Heard { n: 1, last: at });
        }
        x.3 += i64::from(before.is_some_and(|b| at >= b.0 && at < b.1));
    }
    let (mut tracks, mut albums): (HashMap<i64, Heard>, HashMap<i64, Heard>) = Default::default();
    let (mut n, mut dur, mut first, mut last) = (0, 0.0, None::<f64>, None::<f64>);
    // 前一段的次數；這一段以前就聽過的歌；歌在哪一張（套裝裡的一片，不是整套）
    let (mut was, mut old, mut home) = (0, Vec::new(), HashMap::new());
    // files 的路徑有索引，編號和 tracks 相同
    let mut q = db.prepare_cached(&format!("SELECT t.id,{},COALESCE(t.dur,0),t.album_id FROM files f JOIN tracks t ON t.id=f.id WHERE f.path=?", lib::HOME)).map_err(err)?;
    for (path, (h, a, z, b)) in &paths {
        let mut rows = q.query([path]).map_err(err)?;
        let Some(r) = rows.next().map_err(err)? else { continue };
        (first, last) = (Some(first.map_or(*a, |x| x.min(*a))), Some(last.map_or(*z, |x| x.max(*z))));
        was += b;
        let id = r.get(0).map_err(err)?;
        if *a < from {
            old.push(id);
        }
        if h.n > 0 {
            tracks.insert(id, *h);
            home.insert(id, r.get::<_, i64>(3).map_err(err)?);
            albums.entry(r.get(1).map_err(err)?).or_default().add(*h);
            n += h.n;
            dur += h.n as f64 * r.get::<_, f64>(2).map_err(err)?;
        }
    }
    let (mut people, mut composers): (HashMap<i64, Heard>, HashMap<i64, Heard>) = Default::default();
    let mut q = db.prepare_cached("SELECT role,person_id FROM credits WHERE track_id=? AND role IN ('artist','composer') AND person_id IS NOT NULL").map_err(err)?;
    let mut seen = HashSet::new();
    for (id, h) in &tracks {
        seen.clear(); // 同一首歌裡同一個人只算一次
        let mut rows = q.query([id]).map_err(err)?;
        while let Some(r) = rows.next().map_err(err)? {
            let (artist, p) = (r.get_ref(0).map_err(err)?.as_str() == Ok("artist"), r.get(1).map_err(err)?);
            if seen.insert((artist, p)) {
                if artist { &mut people } else { &mut composers }.entry(p).or_default().add(*h);
            }
        }
    }
    // 開始記錄之後的才說得出誰是第一次聽到；從別處搬來的次數沒有日期，也算以前聽過
    let known = first.is_some_and(|f| f < from);
    let mut fresh = HashMap::new();
    if known {
        let mut met: HashSet<i64> = HashSet::new();
        let moved = lib::ids(db, &format!("SELECT f.id FROM ({}) i JOIN files f ON f.path=i.path", brought::IMPORTED), vec![])?;
        let mut q = db.prepare_cached("SELECT person_id FROM credits WHERE track_id=? AND role='artist' AND person_id IS NOT NULL").map_err(err)?;
        for id in old.into_iter().chain(moved) {
            let mut rows = q.query([id]).map_err(err)?;
            while let Some(r) = rows.next().map_err(err)? {
                met.insert(r.get(0).map_err(err)?);
            }
        }
        fresh = people.iter().filter(|p| !met.contains(p.0)).map(|p| (*p.0, *p.1)).collect();
    }
    let who = |all: &HashMap<i64, Heard>| -> Result<Vec<Value>> {
        let order = top(all, FEW);
        let list = lib::rows(db, &format!("SELECT p.id,p.name,{PHOTO},{FACE} FROM people p WHERE p.id IN ({})", lib::marks(order.len())), order.iter().map(|i| (*i).into()).collect())?;
        Ok(ranked(&order, all, list))
    };
    let (songs, records) = (top(&tracks, TRACKS), top(&albums, FEW));
    Ok(json!({"works": watched(db, all, &tracks, &home)?, "fresh": who(&fresh)?, "before": before.filter(|_| known).map(|_| was),
              "n": n, "songs": tracks.len(), "dur": dur, "first": first, "last": last,
              "tracks": ranked(&songs, &tracks, lib::tracks_by_id(db, &songs)?), "albums": ranked(&records, &albums, lib::albums_by_id(db, &records)?),
              "people": who(&people)?, "composers": who(&composers)?}))
}

/// 最常聽的作品。`home` 是每首歌所在的專輯。
fn watched(db: &Connection, all: &[Work], tracks: &HashMap<i64, Heard>, home: &HashMap<i64, i64>) -> Result<Vec<Value>> {
    let mut by: HashMap<i64, Vec<i64>> = HashMap::new();
    home.iter().for_each(|(t, a)| by.entry(*a).or_default().push(*t));
    let mut hits: HashMap<i64, Heard> = HashMap::new();
    for (i, w) in all.iter().enumerate() {
        // 專輯與曲名都提到這部作品的歌只算一次
        let mine: HashSet<i64> = w.albums.iter().filter_map(|a| by.get(a)).flatten().chain(w.songs.iter().filter(|t| tracks.contains_key(t))).copied().collect();
        for t in mine {
            hits.entry(i as i64).or_default().add(tracks[&t]);
        }
    }
    let order = top(&hits, FEW * 2);
    // 使用者說不要配對的，`list` 不會列
    let list = works::list(db, &order.iter().map(|i| &all[*i as usize]).collect::<Vec<_>>())?;
    let mut n: HashMap<&str, i64> = order.iter().map(|i| (all[*i as usize].key.as_str(), hits[i].n)).collect();
    Ok(list.into_iter().take(FEW).map(|mut w| {
        w["hits"] = json!(w["key"].as_str().and_then(|k| n.remove(k)));
        w
    }).collect())
}
