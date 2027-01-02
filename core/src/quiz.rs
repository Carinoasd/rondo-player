//! 前奏猜謎：放一小段動畫歌，四選一。只出認得出主題歌的（見 `ext::songs`），選項是音樂庫裡有的作品。
//!
//! 聲音由另外開的一個 mpv 放，用同一個輸出裝置、音量與濾鏡；不進播放清單，也不記播放次數。
use crate::ext::songs::{self, Theme};
use crate::library::Result;
use crate::server::{bad, internal, not_found, ok, Ctx, Reply};
use axum::body::Bytes;
use axum::extract::State;
use rusqlite::{Connection, OptionalExtension};
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};

/// 一題有幾個選項。
const CHOICES: usize = 4;
/// 放幾秒。
pub const LONG: f64 = 10.0;

fn fold(s: &str) -> String {
    crate::text::norm(s)
}

/// 出 `n` 題。同一部作品只出一次；作品不到四部時出不了，是空的。
pub fn ask(db: &Connection, n: usize, r: &mut fastrand::Rng) -> Result<Vec<Value>> {
    // 太短的、另外開的 mpv 放不了的不出；使用者說不要配對的作品也不出
    let all = songs::themes(db, "t.dur>=60 AND t.ext NOT IN ('iso','dff')", &[])?;
    let off: HashSet<String> = db.prepare("SELECT key FROM x_item WHERE kind='work' AND state='off'").and_then(|mut q| q.query_map([], |r| r.get(0))?.collect()).map_err(|e| e.to_string())?;
    let all: Vec<&Theme> = all.iter().filter(|t| !off.contains(&t.key)).collect();
    let mut works: HashMap<&str, (&str, Option<i64>)> = HashMap::new();
    let mut of: HashMap<i64, Vec<&str>> = HashMap::new();
    for t in &all {
        works.entry(&t.key).or_insert((&t.name, t.year));
        of.entry(t.id).or_default().push(&t.key);
    }
    if works.len() < CHOICES {
        return Ok(Vec::new());
    }
    let mut pool: Vec<(&str, &str, Option<i64>)> = works.iter().map(|(k, (name, y))| (*k, *name, *y)).collect();
    pool.sort_unstable();
    let mut order = all.clone();
    r.shuffle(&mut order);
    let (mut out, mut used) = (Vec::new(), HashSet::new());
    for t in order {
        if out.len() >= n {
            break;
        }
        if used.contains(t.key.as_str()) || used.contains(&*t.id.to_string()) {
            continue;
        }
        // 錯的選項：不是這首歌的作品，名稱也不能是同一個系列的；年份相近的先選
        let own = &of[&t.id];
        let name = fold(&t.name);
        let mut rest: Vec<_> = pool.iter().filter(|w| !own.contains(&w.0)).collect();
        r.shuffle(&mut rest);
        rest.sort_by_key(|w| match (w.2, t.year) { (Some(a), Some(b)) => (a - b).abs() / 4, _ => 99 });
        let mut names = vec![name];
        let mut choice = vec![json!({"key": t.key, "title": works[t.key.as_str()].0, "right": true})];
        for w in rest {
            let f = fold(w.1);
            if f.is_empty() || names.iter().any(|x| x.contains(&f) || f.contains(x.as_str())) {
                continue;
            }
            names.push(f);
            choice.push(json!({"key": w.0, "title": w.1}));
            if choice.len() == CHOICES {
                break;
            }
        }
        if choice.len() < CHOICES {
            continue;
        }
        r.shuffle(&mut choice);
        let song: Option<(String, String)> = db.prepare_cached("SELECT title,COALESCE(artist,'') FROM tracks WHERE id=?").and_then(|mut q| q.query_row([t.id], |r| r.try_into()).optional()).map_err(|e| e.to_string())?;
        let Some((title, artist)) = song else { continue };
        used.insert(t.key.clone());
        used.insert(t.id.to_string());
        out.push(json!({"id": t.id, "title": title, "artist": artist, "year": t.year, "uses": t.uses, "choices": choice}));
    }
    Ok(out)
}

pub async fn new(State(app): State<Ctx>, body: Bytes) -> Reply {
    let b: Value = serde_json::from_slice(&body).map_err(bad)?;
    let n = b["n"].as_u64().filter(|n| (1..=30).contains(n)).ok_or_else(|| bad("n"))? as usize;
    ok(json!({"seconds": LONG, "list": app.query(move |db| ask(db, n, &mut fastrand::Rng::new())).await.map_err(internal)?}))
}

/// 放這一題的那一段；`id` 是 null 就停。
pub async fn play(State(app): State<Ctx>, body: Bytes) -> Reply {
    let b: Value = serde_json::from_slice(&body).map_err(bad)?;
    if b["id"].is_null() {
        app.player.unsample();
        return ok(json!({"ok": true}));
    }
    let id = b["id"].as_i64().ok_or_else(|| bad("id"))?;
    if !app.query(move |db| db.query_row("SELECT EXISTS(SELECT 1 FROM tracks WHERE id=?)", [id], |r| r.get::<_, bool>(0)).map_err(|e| e.to_string())).await.map_err(internal)? {
        return Err(not_found());
    }
    app.player.sample(id, LONG).await.map_err(|e| crate::server::error(axum::http::StatusCode::CONFLICT, e))?;
    ok(json!({"ok": true}))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::library as lib;

    fn home(works: &[(&str, i64)]) -> Connection {
        let mut db = lib::connect(&tempfile::tempdir().unwrap().keep().join("library.db")).unwrap();
        for (i, (name, _)) in works.iter().enumerate() {
            // 第一首太短，不能出
            let t = json!({"ok": true, "title": format!("曲{i}"), "album": format!("專輯{i}"), "artist": ["甲"], "track": 1, "dur": if i == 0 { 20 } else { 200 }});
            db.execute("INSERT INTO files(path,mtime,size,tags,added) VALUES(?,1,1,?,1)", (format!("/{name}.flac"), t.to_string())).unwrap();
        }
        lib::rebuild(&mut db, &[]).unwrap();
        for (i, (name, year)) in works.iter().enumerate() {
            db.execute("INSERT INTO x_song(path,title,artist,key,name,year,use,whole) VALUES(?,?,'甲',?,?,?,0,?)", (format!("/{name}.flac"), format!("曲{i}"), format!("k{i}"), name, year, name)).unwrap();
        }
        db
    }

    #[test]
    fn asks_fair_questions() {
        let db = home(&[("短", 2000), ("けいおん!", 2009), ("けいおん!! 第2期", 2010), ("化物語", 2009), ("偽物語", 2012), ("Angel Beats!", 2010), ("CLANNAD", 2007), ("氷菓", 2012), ("不要的", 2011)]);
        db.execute("INSERT INTO x_item(kind,key,state) VALUES('work','k8','off')", []).unwrap();
        for seed in 0..60 {
            let q = ask(&db, 10, &mut fastrand::Rng::with_seed(seed)).unwrap();
            assert!((4..=7).contains(&q.len()), "{}", q.len());
            let mut seen = HashSet::new();
            for x in &q {
                assert!(seen.insert(x["id"].as_i64().unwrap()), "同一首只出一次");
                let c = x["choices"].as_array().unwrap();
                let names: Vec<&str> = c.iter().map(|c| c["title"].as_str().unwrap()).collect();
                assert_eq!((c.len(), c.iter().filter(|c| c["right"] == true).count()), (CHOICES, 1));
                assert!(!names.contains(&"短") && !names.contains(&"不要的") && names.iter().filter(|n| n.starts_with("けいおん")).count() < 2, "{names:?}");
                let at: usize = x["title"].as_str().unwrap().trim_start_matches('曲').parse().unwrap();
                assert_eq!(c.iter().find(|c| c["right"] == true).unwrap()["key"], format!("k{at}"));
            }
        }
        assert!(ask(&home(&[("短", 1), ("甲", 2), ("乙", 3), ("丙", 4)]), 5, &mut fastrand::Rng::with_seed(1)).unwrap().is_empty(), "不到四部出不了題");
    }
}
