//! 還缺的歌：`/api/missing` 整條路。單首怎麼判斷在 `ext/missing/exam.rs`。
#[path = "common/mod.rs"]
mod common;
#[path = "common/server.rs"]
mod server;
use rondo_core::library as lib;
use rusqlite::Connection;
use serde_json::{json, Value};
use server::{until, within, Rig};
use std::path::Path;

fn library(dir: &Path) {
    let mut db = lib::connect(&dir.join("library.db")).unwrap();
    for (i, (title, artist, album, year)) in [("GO! GO! 星", "放課後の庭", "GO! GO! 星", 2010), ("Fuwafuwa Taimu", "Houkago", "Hoshi no Niwa Songs", 2010), ("朝の風景", "樂團", "TVアニメ「星の庭」オリジナルサウンドトラック", 2010), ("別の曲", "別の人", "別のアルバム", 2001)].into_iter().enumerate() {
        let tags = json!({"ok": true, "title": title, "artist": [artist], "album": album, "year": year, "track": 1, "disc": 1, "dur": 200, "rate": 44100, "bits": 16});
        db.execute("INSERT INTO files(path,mtime,size,tags,added) VALUES(?,1,1,?,1)", (format!("/歌/{i}/1.flac"), tags.to_string())).unwrap();
    }
    lib::rebuild(&mut db, &[]).unwrap();
}

/// 0.10 整理的檔案沒有 `label`；`names` 是有原本寫法的新檔案。
fn songs(dir: &Path, names: bool) {
    let new = dir.join("new.db");
    let db = Connection::open(&new).unwrap();
    db.execute_batch("PRAGMA user_version=1; CREATE TABLE meta(k TEXT PRIMARY KEY, v TEXT); CREATE TABLE work(id INTEGER PRIMARY KEY, title TEXT NOT NULL, year INTEGER);
        CREATE TABLE single(id INTEGER PRIMARY KEY, year INTEGER NOT NULL, who TEXT NOT NULL); CREATE TABLE song(key TEXT NOT NULL, work INTEGER NOT NULL, use INTEGER NOT NULL, single INTEGER NOT NULL);
        INSERT INTO meta VALUES('sum','同一份'); INSERT INTO work VALUES(1,'星の庭',2010),(2,'沒有的動畫',2010);").unwrap();
    for (id, work, u, key, who) in [(1, 1, 0, "gogo星", "放課後の庭"), (2, 1, 1, "listen", "放課後の庭"), (3, 1, 2, "ふわふわ時間", "放課後の庭"), (4, 2, 0, "知らない歌", "誰か")] {
        db.execute("INSERT INTO single VALUES(?,2010,?)", (id, json!([[who], [], []]).to_string())).unwrap();
        db.execute("INSERT INTO song VALUES(?,?,?,?)", (key, work, u, id)).unwrap();
    }
    if names {
        db.execute_batch("CREATE TABLE label(single INTEGER NOT NULL, key TEXT NOT NULL, title TEXT NOT NULL, artist TEXT NOT NULL, disc TEXT NOT NULL, PRIMARY KEY(single,key)) WITHOUT ROWID;
            INSERT INTO label VALUES(1,'gogo星','GO! GO! 星','放課後の庭','GO! GO! 星'),(2,'listen','Listen!!','放課後の庭','Listen!!'),(3,'ふわふわ時間','ふわふわ時間','放課後の庭','放課後の歌')").unwrap();
    }
    db.close().unwrap();
    std::fs::rename(new, dir.join("songs.db")).unwrap();
}

async fn ready(r: &Rig, path: &str) -> Value {
    until("算好", async || r.json(path).await["done"] == true).await;
    r.json(path).await["works"].clone()
}

fn said(works: &Value) -> Vec<String> {
    works[0]["songs"].as_array().unwrap().iter().map(|s| format!("{} {} {}", s["title"].as_str().unwrap(), s["state"].as_str().unwrap(), s["near"]["title"].as_str().unwrap_or("-"))).collect()
}

#[tokio::test]
async fn the_page_says_what_is_there_and_what_is_not() {
    let tmp = tempfile::tempdir().unwrap();
    library(tmp.path());
    let Some(r) = Rig::new(tmp.path(), None).await else { return };
    // 沒有下載過
    assert_eq!((r.json("/api/missing?peek=1").await["on"].clone(), r.json("/api/missing").await), (json!(false), json!({"on": false, "done": true, "works": []})));
    r.stop().await;

    songs(tmp.path(), false);
    let Some(r) = Rig::new(tmp.path(), None).await else { return };
    assert_eq!(r.json("/api/missing?peek=1").await["on"], true);
    // 開好幾秒後才在背景對主題歌；對好之前是不確定，不會說缺
    within(40, "對到主題歌", async || said(&ready(&r, "/api/missing").await)[0] == "gogo星 have GO! GO! 星").await;
    let all = ready(&r, "/api/missing").await;
    assert_eq!(all.as_array().unwrap().len(), 1, "音樂庫沒有的作品不列：{all}");
    assert_eq!(said(&all)[1..], ["listen none -", "ふわふわ時間 maybe Fuwafuwa Taimu"]);
    let one = "/api/missing?work=%E6%98%9F%E3%81%AE%E5%BA%AD";
    assert_eq!((&ready(&r, one).await, r.json("/api/missing?work=x").await["works"].clone()), (&all, json!([])));

    // 按最愛、播歌不重算；同一份資料補上原本的寫法就要重算
    let id = r.json("/api/albums").await[0]["id"].as_i64().unwrap();
    assert_eq!(r.post("/api/do/play", &json!({"album": id}).to_string()).await.0, 200);
    assert_eq!(r.json("/api/missing").await["done"], true);
    songs(tmp.path(), true);
    let all = ready(&r, "/api/missing").await;
    assert_eq!(said(&all), ["GO! GO! 星 have GO! GO! 星", "Listen!! none -", "ふわふわ時間 maybe Fuwafuwa Taimu"]);
    assert_eq!((&all[0]["songs"][2]["disc"], &all[0]["songs"][0]["disc"]), (&json!("放課後の歌"), &Value::Null), "收在別張裡才寫哪一張");

    // 作品不要配對、關掉 Bangumi 之後都不列
    assert_eq!(r.post("/api/ext/work/%E6%98%9F%E3%81%AE%E5%BA%AD/options", r#"{"ref":"none"}"#).await.0, 200);
    assert_eq!(ready(&r, "/api/missing").await, json!([]));
    r.stop().await;
}
