//! 誰配哪個角色準不準：每一題做成一個小音樂庫，跑真正的程式，看人物頁會出現誰。
//!
//! `cargo run -p rondo-core --example cast -- core/tests/coverage/cast.json <暫存資料夾> <錄音資料夾>`
//! 只問 AniList，回應錄下來，之後不必連網。答案寫在題目裡，結果印成一行一題，最後是合計。
use rondo_core::db::Db;
use rondo_core::ext::net::{Https, Reply, Request, Web};
use rondo_core::ext::Ext;
use rondo_core::{library as lib, names};
use serde_json::{json, Value};
use sha1::{Digest, Sha1};
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

struct Tape(PathBuf, Https, Mutex<Instant>);

impl Web for Tape {
    fn send(&self, r: &Request) -> Result<Reply, String> {
        let reply = |status, body| Ok(Reply { status, location: None, retry_after: None, crowded: false, body });
        if !r.url.starts_with("https://graphql.anilist.co") {
            return reply(404, vec![]);
        }
        let name: String = Sha1::digest(r.body.as_deref().unwrap_or("").as_bytes()).iter().map(|b| format!("{b:02x}")).collect();
        let file = self.0.join(format!("{name}.json"));
        if let Ok(body) = std::fs::read(&file) {
            return reply(200, body);
        }
        if std::env::var_os("OFFLINE").is_some() {
            // 要連不上的情形，每一題會等很久；MISS 改成查不到，結果一樣
            return if std::env::var_os("MISS").is_some() { reply(404, vec![]) } else { Err("沒有錄到".into()) };
        }
        let mut last = self.2.lock().unwrap();
        std::thread::sleep(Duration::from_millis(2500).saturating_sub(last.elapsed()));
        let got = self.1.send(r)?;
        *last = Instant::now();
        match got.status {
            200 => std::fs::write(file, &got.body).map_err(|e| e.to_string())?,
            // 被擋就停，不一直問
            s => { eprintln!("AniList 回覆 {s}，停下來"); std::process::exit(3) }
        }
        Ok(got)
    }
}

fn texts(v: &Value) -> Vec<String> {
    v.as_array().into_iter().flatten().filter_map(Value::as_str).map(str::to_string).collect()
}

fn main() {
    let args: Vec<PathBuf> = std::env::args_os().skip(1).map(Into::into).collect();
    let [list, work, tape] = &args[..] else { panic!("要有題目、暫存資料夾、錄音資料夾") };
    std::fs::create_dir_all(tape).unwrap();
    let all: Vec<Value> = serde_json::from_slice(&std::fs::read(list).unwrap()).unwrap();
    let web = Arc::new(Tape(tape.clone(), Https::new(), Mutex::new(Instant::now())));
    let mut sum: BTreeMap<(String, String), [usize; 4]> = BTreeMap::new();
    let _ = std::fs::remove_dir_all(work);
    for q in &all {
        // 上一題的執行緒可能還沒停，所以每題一個資料夾
        let work = work.join(q["id"].to_string());
        std::fs::create_dir_all(work.join("covers")).unwrap();
        let path = work.join("library.db");
        let mut db = lib::connect(&path).unwrap();
        for (i, a) in q["albums"].as_array().unwrap().iter().enumerate() {
            for (k, t) in a["artists"].as_array().unwrap().iter().enumerate() {
                let tags = json!({"ok": true, "title": format!("曲{i}{k}"), "album": a["title"], "artist": [t], "year": a["year"], "track": k + 1, "dur": 240});
                db.execute("INSERT INTO files(path,mtime,size,tags,added) VALUES(?,1,1,?,1)", (format!("/m/{i}/{k}.flac"), tags.to_string())).unwrap();
            }
        }
        lib::rebuild(&mut db, &[]).unwrap();
        // 有給離線的角色資料就用
        if let Some(p) = std::env::var_os("CASTDB") {
            let _ = std::fs::hard_link(p, work.join("cast.db"));
        }
        let ext = Ext::open(&path, &work.join("covers"), Arc::new(Db::open(path.clone()).unwrap()), web.clone(), 0.0, false).unwrap();
        ext.start(Box::new(|_| ()));
        let wait = |f: &dyn Fn() -> bool| { let t = Instant::now(); while f() && t.elapsed() < Duration::from_secs(60) { std::thread::sleep(Duration::from_millis(15)) } };
        // 先像使用者一樣把專輯都打開過
        for id in lib::ids(&db, "SELECT id FROM albums WHERE n>0", vec![]).unwrap() {
            wait(&|| ext.album_view(id).unwrap().is_some_and(|v| v["busy"] == true));
        }
        let who: Option<(i64, bool)> = db.query_row("SELECT id,is_char FROM people WHERE key=? AND n>0", [names::key(q["ask"].as_str().unwrap())], |r| Ok((r.get(0)?, r.get(1)?))).ok();
        let mut tagged = Vec::new();
        let v = who.map(|(id, _)| {
            wait(&|| ext.person_view(id).unwrap().is_some_and(|v| v["busy"] == true));
            tagged = lib::person(&db, id).unwrap().unwrap()["voices"].as_array().unwrap().iter().map(|v| v["name"].as_str().unwrap().to_string()).collect();
            ext.person_view(id).unwrap().unwrap()
        }).unwrap_or_default();
        ext.stop();
        let also = texts(&q["also"]);
        let grade = |got: &[String], want: &[String], full: bool| {
            let same = |a: &String, b: &String| names::key(a) == names::key(b);
            if got.iter().any(|g| !want.iter().chain(&also).any(|w| same(g, w))) { "錯" } else if want.is_empty() { "留白" } else if (full && want.iter().all(|w| got.iter().any(|g| same(g, w)))) || (!full && !got.is_empty()) { "對" } else { "空白" }
        };
        let group = format!("{} {}", q["set"], q["group"].as_str().unwrap());
        let mut note = |what: &str, r: &str| sum.entry((what.into(), group.clone())).or_default()[["對", "錯", "空白", "留白"].iter().position(|x| *x == r).unwrap()] += 1;
        let mut out = json!({"id": q["id"], "group": group, "ask": q["ask"]});
        if q["side"] == "角色" {
            let got: Vec<String> = tagged.iter().cloned().chain(v["cast"].as_array().into_iter().flatten().map(|x| x["name"].as_str().unwrap().to_string())).collect();
            let r = grade(&got, &texts(&q["cv"]), false);
            note(if tagged.is_empty() { "聲優（角色表）" } else { "聲優（標籤）" }, r);
            (out["cv"], out["result"], out["tagged"]) = (json!(got), json!(r), json!(!tagged.is_empty()));
            let works: Vec<String> = v["works"].as_array().into_iter().flatten().map(|x| x["title"].as_str().unwrap_or("").to_string()).collect();
            let want = q["works"].as_str().unwrap();
            if !want.is_empty() {
                let r = if works.is_empty() { if want == "無此角色" { "留白" } else { "空白" } } else if works.iter().any(|w| rondo_core::ext::judge::tkey(w).contains(&rondo_core::ext::judge::tkey(want)) || also.contains(w)) { "對" } else { "錯" };
                note("登場作品", r);
                out["works_result"] = json!(r);
            }
            out["works"] = json!(works);
        } else {
            let roles: Vec<&Value> = v["roles"].as_array().into_iter().flatten().collect();
            let got: Vec<String> = roles.iter().map(|x| x["char"]["name"].as_str().unwrap().to_string()).collect();
            let r = grade(&got, &texts(&q["roles"]), true);
            note("聲優→角色", r);
            (out["roles"], out["result"]) = (json!(roles.iter().map(|x| json!([x["char"]["name"], x["n"], x["works"].as_array().unwrap().iter().map(|w| &w["title"]).collect::<Vec<_>>()])).collect::<Vec<_>>()), json!(r));
        }
        println!("{out}");
    }
    let _ = std::fs::remove_dir_all(work);
    let mut total: BTreeMap<&str, [usize; 4]> = BTreeMap::new();
    for ((what, group), n) in &sum {
        eprintln!("{what}　{group}：對 {}　錯 {}　空白 {}　該留白也留白 {}", n[0], n[1], n[2], n[3]);
        let t = total.entry(what).or_default();
        (0..4).for_each(|i| t[i] += n[i]);
    }
    total.iter().for_each(|(what, n)| eprintln!("== {what}：對 {}　錯 {}　空白 {}　該留白也留白 {}", n[0], n[1], n[2], n[3]));
}
