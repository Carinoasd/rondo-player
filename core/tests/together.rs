//! 各功能放在一起才會出現的問題：播放清單、標籤、更正、自動更新、備份與匯出。
mod common;
#[path = "common/server.rs"]
mod server;
use common::wav;
use rondo_core::sync::{self, Options};
use rondo_core::{edit, export, library as lib, playlist as pl};
use rusqlite::Connection;
use serde_json::{json, Value};
use server::{until, Rig};
use std::fs;
use std::path::{Path, PathBuf};

struct Home {
    _tmp: tempfile::TempDir,
    data: PathBuf,
    root: PathBuf,
}

impl Home {
    fn new() -> Self {
        let tmp = tempfile::Builder::new().prefix("音樂 庫").tempdir().unwrap();
        let (data, root) = (tmp.path().join("資料"), tmp.path().join("音樂"));
        fs::create_dir_all(data.join("covers")).unwrap();
        fs::create_dir(&root).unwrap();
        Self { _tmp: tmp, data, root }
    }

    fn song(&self, path: &str, title: &str, artist: &str, album: &str, sec: f64) {
        wav(&self.root.join(path), sec, title.len() as u8, &[("title", title), ("artist", artist), ("album", album)]);
    }

    fn db(&self) -> Connection {
        lib::connect(&self.data.join("library.db")).unwrap()
    }

    /// 和程式平常做的一樣：更新索引之後重新對一次播放清單。
    fn seen(&self, paths: Option<&[&str]>) {
        let (db, cache, roots) = (self.data.join("library.db"), self.data.join("covers"), [self.root.to_str().unwrap().to_string()]);
        match paths {
            Some(p) => sync::refresh(&db, &cache, &roots, &p.iter().map(|p| common::at(&self.root, p).to_str().unwrap().into()).collect::<Vec<_>>(), &Options::default()).unwrap(),
            None => sync::scan(&db, &cache, &roots, &Options::default()).unwrap(),
        };
        pl::relink(&self.db()).unwrap();
    }

    fn id(&self, path: &str) -> i64 {
        one(&self.db(), &format!("SELECT id FROM files WHERE path='{}'", common::at(&self.root, path).display()))
    }

    /// 清單目前的檔名；找不到的寫成「?曲名」。
    fn show(&self, list: i64) -> Vec<String> {
        let (db, v) = (self.db(), pl::view(&self.db(), list).unwrap().unwrap());
        v["ids"].as_array().unwrap().iter().enumerate().map(|(n, i)| match i.as_i64().unwrap() {
            0 => format!("?{}", v["lost"][n.to_string()]["title"].as_str().unwrap()),
            i => db.query_row("SELECT path FROM tracks WHERE id=?", [i], |r| r.get::<_, String>(0)).map(|p| Path::new(&p).strip_prefix(&self.root).unwrap().to_str().unwrap().replace(std::path::MAIN_SEPARATOR, "/")).unwrap(),
        }).collect()
    }
}

fn one(db: &Connection, sql: &str) -> i64 {
    db.query_row(sql, [], |r| r.get(0)).unwrap_or_else(|e| panic!("{sql}：{e}"))
}

/// 清單裡一首歌不見了，另一首清單裡的歌改用它的檔名：不見的那首還要留在清單裡。
#[test]
fn a_song_moved_onto_a_lost_one_does_not_drop_it() {
    let h = Home::new();
    h.song("01.wav", "一", "甲", "專輯", 1.0);
    h.song("02.wav", "二二", "甲", "專輯", 1.4);
    h.seen(None);
    let db = h.db();
    let list = pl::create(&db, "清單", None, None).unwrap();
    pl::add(&db, list, &[pl::Add::Track(h.id("01.wav")), pl::Add::Track(h.id("02.wav"))], pl::Dup::All).unwrap();
    fs::remove_file(h.root.join("01.wav")).unwrap();
    h.seen(Some(&["01.wav"]));
    assert_eq!(h.show(list), ["?一", "02.wav"]);
    fs::rename(h.root.join("02.wav"), h.root.join("01.wav")).unwrap();
    h.seen(Some(&["01.wav", "02.wav"]));
    assert_eq!(h.show(list), ["?一", "01.wav"]);
    // 不見的那首之後回來，還是接得上
    h.song("03.wav", "一", "甲", "專輯", 1.0);
    h.seen(Some(&["03.wav"]));
    assert_eq!(h.show(list), ["03.wav", "01.wav"]);
}

/// 把一個人合併到別人：原本貼在他身上的標籤要跟過去；還原後也還在。
#[test]
fn tags_follow_merged_people() {
    let h = Home::new();
    h.song("01.wav", "一", "水樹奈々", "專輯", 1.0);
    h.song("02.wav", "二二", "水樹奈奈", "專輯", 1.4);
    h.seen(None);
    let mut db = h.db();
    let who = |db: &Connection, n: &str| one(db, &format!("SELECT id FROM people WHERE name='{n}'"));
    let (from, to) = (who(&db, "水樹奈奈"), who(&db, "水樹奈々"));
    let tag = pl::make_tag(&db, "聲優").unwrap();
    pl::set_tag(&db, tag, "person", &[from], true).unwrap();
    let rule = rondo_core::rule::Rule::parse(&json!({"rules": [{"f": "person", "op": "is", "v": "水樹奈奈", "role": "any"}]})).unwrap();
    let smart = pl::create(&db, "智慧", Some(&rule), None).unwrap();
    let set = |v: Value| json!({"merge": v}).as_object().unwrap().clone();
    edit::set(&mut db, "person", &[from], &set(json!(to))).unwrap();
    lib::rebuild(&mut db, &[]).unwrap();
    pl::relink(&db).unwrap();
    let v = pl::tag_view(&db, tag).unwrap().unwrap();
    assert_eq!((v["n"].as_i64(), v["people"][0]["id"].as_i64(), &v["gone"]), (Some(2), Some(to), &json!([])), "{v}");
    assert_eq!(pl::tracks(&db, smart).unwrap().unwrap().len(), 2, "智慧清單的人物也要跟著合併");
    db.execute("INSERT INTO yomi SELECT path,mtime,size,? FROM files WHERE id=?", rusqlite::params![json!({"artist": ["水樹奈奈"], "artist_sort": ["みずきなな"]}).to_string(), h.id("02.wav")]).unwrap();
    let read = rondo_core::romaji::readings(&db).unwrap();
    assert!(read.people[&to].contains(&rondo_core::romaji::key("mizuki nana")), "讀音也跟著合併：{:?}", read.people);
    edit::set(&mut db, "person", &[from], &set(Value::Null)).unwrap();
    lib::rebuild(&mut db, &[]).unwrap();
    pl::relink(&db).unwrap();
    assert_eq!(pl::tracks(&db, smart).unwrap().unwrap().len(), 1);
    assert!(pl::tags(&db, Some(("person", who(&db, "水樹奈奈")))).unwrap()[0]["on"] == true);
}

/// 匯出要有使用者自己整理的全部內容。
#[test]
fn export_has_lists_and_tags() {
    let h = Home::new();
    h.song("01.wav", "一", "甲", "專輯", 1.0);
    h.song("02.wav", "二二", "乙", "專輯", 1.4);
    h.seen(None);
    let db = h.db();
    let list = pl::create(&db, "夜の歌", None, None).unwrap();
    pl::add(&db, list, &[pl::Add::Track(h.id("02.wav")), pl::Add::Track(h.id("01.wav")), pl::Add::Track(h.id("02.wav"))], pl::Dup::All).unwrap();
    let rule = rondo_core::rule::Rule::parse(&json!({"all": true, "rules": [{"f": "title", "op": "has", "v": "一"}]})).unwrap();
    pl::create(&db, "智慧", Some(&rule), None).unwrap();
    let gone = pl::create(&db, "刪掉的", None, None).unwrap();
    pl::delete(&db, gone, true).unwrap();
    let tag = pl::make_tag(&db, "睡前").unwrap();
    pl::set_tag(&db, tag, "track", &[h.id("01.wav")], true).unwrap();
    pl::set_tag(&db, tag, "album", &[one(&db, "SELECT id FROM albums")], true).unwrap();
    pl::set_tag(&db, tag, "person", &[one(&db, "SELECT id FROM people WHERE name='乙'")], true).unwrap();
    let out = export::export(&h.data, h._tmp.path()).unwrap();
    let v: Value = serde_json::from_str(&fs::read_to_string(out.join("rondo.json")).unwrap()).unwrap();
    let lists = v["playlists"].as_array().unwrap();
    assert_eq!(lists.iter().map(|l| l["name"].as_str().unwrap()).collect::<Vec<_>>(), ["夜の歌"], "{v:#}");
    assert_eq!(lists[0]["songs"].as_array().unwrap().iter().map(|s| s["title"].as_str().unwrap()).collect::<Vec<_>>(), ["二二", "一", "二二"]);
    assert_eq!(fs::read_to_string(out.join("夜の歌.m3u8")).unwrap().matches("#EXTINF").count(), 3);
    assert_eq!((&v["smart_playlists"][0]["name"], v["smart_playlists"][0]["rule"].is_object()), (&json!("智慧"), true));
    let t = &v["tags"][0];
    assert_eq!((&t["name"], &t["tracks"][0]["title"], &t["albums"][0]["title"], &t["people"][0]["name"]), (&json!("睡前"), &json!("一"), &json!("專輯"), &json!("乙")), "{t:#}");
}

/// 整個程式開起來之後的每一張表：不能用外鍵指向會重建的表，不然重建時會連使用者的資料一起刪掉。
/// 放進各種使用者資料、備份、重建兩次、檔案消失又回來、還原：一筆都不能少。
#[tokio::test]
async fn nothing_is_lost_across_rebuilds_and_restore() {
    let h = Home::new();
    h.song("甲/01.wav", "一", "甲", "專輯", 1.0);
    h.song("甲/02.wav", "二二", "乙", "專輯", 1.4);
    h.song("乙/01.wav", "三三三", "丙", "別的", 1.8);
    let Some(r) = Rig::new(&h.data, None).await else { return };
    let post = async |r: &Rig, path: &str, v: Value| {
        let (code, out) = r.post(path, &v.to_string()).await;
        assert_eq!(code, 200, "{path} {out}");
        out
    };
    post(&r, "/api/folders", json!({"folders": [h.root]})).await;
    until("掃描完成", async || r.json("/api/library").await["scanning"] == false && r.json("/api/tracks").await.as_array().unwrap().len() == 3).await;
    let (a, b, c) = (h.id("甲/01.wav"), h.id("甲/02.wav"), h.id("乙/01.wav"));
    let list = post(&r, "/api/pl", json!({"name": "清單", "add": {"ids": [a, b, c]}})).await["id"].clone();
    post(&r, "/api/tags", json!({"name": "標", "kind": "track", "ids": [a, b]})).await;
    post(&r, "/api/do/like", json!({"id": a, "on": true})).await;
    post(&r, "/api/edit", json!({"kind": "track", "ids": [b], "set": {"title": "改過"}})).await;
    let db = h.db();
    db.execute_batch(&format!("INSERT INTO plays SELECT path,1 FROM files; INSERT INTO ph_plays VALUES('u',1,strftime('%s','now')); INSERT INTO ph_zone VALUES(1,1,'[{a}]','{{}}');
        INSERT OR REPLACE INTO au_loud(path,mtime,size) SELECT path,mtime,size FROM files; INSERT INTO x_item(kind,key,state,by) VALUES('album','k','off','user');")).unwrap();
    let tables: Vec<String> = db.prepare("SELECT name FROM sqlite_master WHERE type='table' AND name NOT LIKE 'sqlite\\_%' ESCAPE '\\'").unwrap().query_map([], |r| r.get(0)).unwrap().map(Result::unwrap).collect();
    let derived = ["files", "tracks", "credits", "album_artists", "albums", "people"];
    for t in &tables {
        let to: Vec<String> = db.prepare("SELECT \"table\" FROM pragma_foreign_key_list(?)").unwrap().query_map([t], |r| r.get(0)).unwrap().map(Result::unwrap).collect();
        assert!(!to.iter().any(|x| derived.contains(&x.to_lowercase().as_str())), "{t} 指向 {to:?}");
    }
    let mine = ["likes", "plays", "lb_edit", "pl_list", "pl_item", "pl_song", "pl_tag", "pl_tagged", "au_loud", "ph_zone", "ph_plays", "x_item WHERE by='user'"];
    let count = |db: &Connection| mine.map(|t| (t, one(db, &format!("SELECT COUNT(*) FROM {t}"))));
    let want = count(&db);
    assert!(want.iter().all(|x| x.1 > 0), "{want:?}");
    let file = post(&r, "/api/backup", json!({"dir": h._tmp.path()})).await["path"].clone();
    for _ in 0..2 {
        lib::rebuild(&mut h.db(), &[h.root.to_str().unwrap().into()]).unwrap();
        pl::relink(&h.db()).unwrap();
        assert_eq!(count(&h.db()), want);
    }
    let away = h._tmp.path().join("別處");
    fs::rename(h.root.join("甲"), &away).unwrap();
    h.seen(Some(&["甲"]));
    assert_eq!(h.show(list.as_i64().unwrap()), ["?一", "?改過", "乙/01.wav"]);
    fs::rename(&away, h.root.join("甲")).unwrap();
    h.seen(Some(&["甲"]));
    assert_eq!((h.show(list.as_i64().unwrap()), count(&h.db())), (vec!["甲/01.wav".to_string(), "甲/02.wav".into(), "乙/01.wav".into()], want));
    // 全部刪掉之後還原
    post(&r, "/api/do/like", json!({"id": a, "on": false})).await;
    db.execute_batch("DELETE FROM pl_item; DELETE FROM pl_tagged; DELETE FROM lb_edit; DELETE FROM plays; DELETE FROM x_item").unwrap();
    drop(db);
    post(&r, "/api/backup/restore", json!({"path": file})).await;
    let (app, task) = (r.app, r.task);
    task.await.unwrap().unwrap();
    drop(app);
    let r = Rig::new(&h.data, None).await.unwrap();
    assert_eq!(count(&h.db()), want);
    assert_eq!(h.show(list.as_i64().unwrap()).len(), 3);
    r.stop().await;
}

/// 換掉的佇列與復原記的是編號：檔案搬了家還是同一首，刪掉的不放回去。
#[tokio::test]
async fn an_earlier_queue_follows_moved_files() {
    let h = Home::new();
    for i in 1..=4 {
        h.song(&format!("甲/{i}.wav"), &format!("曲{i}"), "水樹奈々", "專輯", 1.0 + f64::from(i));
    }
    let Some(r) = Rig::new(&h.data, None).await else { return };
    assert_eq!(r.post("/api/folders", &json!({"folders": [h.root]}).to_string()).await.0, 200);
    until("掃描完成", async || r.json("/api/ids?kind=all").await.as_array().unwrap().len() == 4).await;
    let ids: Vec<i64> = (1..=4).map(|i| h.id(&format!("甲/{i}.wav"))).collect();
    let act = async |a: &str, b: Value| assert_eq!(r.post(&format!("/api/do/{a}"), &b.to_string()).await.0, 200, "{a}");
    act("play", json!({"ids": &ids[..3]})).await;
    act("play", json!({"ids": [ids[3]]})).await;
    until("記下來", async || r.json("/api/queues").await.as_array().unwrap().len() == 1).await;
    fs::create_dir(h.root.join("乙")).unwrap();
    fs::rename(h.root.join("甲/2.wav"), h.root.join("乙/2.wav")).unwrap();
    fs::remove_file(h.root.join("甲/1.wav")).unwrap();
    assert_eq!(r.post("/api/scan", "{}").await.0, 200);
    // 刪掉的已經拿掉、搬走的還記在舊位置時，也剛好是三首；要等到它在新位置
    let moved = format!("SELECT COUNT(*) FROM files WHERE path='{}'", common::at(&h.root, "乙/2.wav").display());
    until("看到變動", async || r.json("/api/ids?kind=all").await.as_array().unwrap().len() == 3 && one(&h.db(), &moved) == 1).await;
    assert_eq!(h.id("乙/2.wav"), ids[1]);
    act("switch", json!({"id": r.json("/api/queues").await[0]["id"]})).await;
    assert_eq!(r.app.player.queue(), (ids[1..3].to_vec(), 0));
    act("undo", json!({})).await;
    assert_eq!(r.app.player.queue().0, ids[3..].to_vec());
    act("undo", json!({})).await;
    assert_eq!(r.app.player.queue(), (ids[1..3].to_vec(), 0), "上一步也不放回刪掉的");
    r.stop().await;
}

/// 檔案標籤裡的讀音要一路進到搜尋；「少播這首」跟著搬走的檔案，拿掉的歌也能復原。
#[tokio::test]
async fn readings_reach_the_search_box() {
    if !common::has_ffmpeg() {
        return;
    }
    let h = Home::new();
    for i in 1..=3 {
        common::make(&h.root.join(format!("甲/{i}.flac")), 0.5, 300 + i * 50, &[("title", &format!("曲{i}")), ("artist", "梶浦由記"), ("artistsort", "Kajiura, Yuki"), ("album", "専輯")]);
    }
    let Some(r) = Rig::new(&h.data, None).await else { return };
    assert_eq!(r.post("/api/folders", &json!({"folders": [h.root]}).to_string()).await.0, 200);
    until("用羅馬拼音找得到人", async || r.json("/api/search?q=kajiura").await["people"][0]["name"] == "梶浦由記").await;
    for q in ["yuki%20kajiura", "%E3%81%8B%E3%81%98%E3%81%86%E3%82%89"] {
        assert_eq!(r.json(&format!("/api/search?q={q}")).await["people"][0]["name"], "梶浦由記", "{q}");
    }
    let id = h.id("甲/1.flac");
    assert_eq!(r.post("/api/do/taste", &json!({"id": id, "v": -1}).to_string()).await.0, 200);
    fs::create_dir(h.root.join("乙")).unwrap();
    fs::rename(h.root.join("甲/1.flac"), h.root.join("乙/1.flac")).unwrap();
    assert_eq!(r.post("/api/scan", "{}").await.0, 200);
    let to = common::at(&h.root, "乙/1.flac").to_str().unwrap().to_string();
    until("搬好", async || h.db().query_row("SELECT COUNT(*) FROM tracks WHERE path=?", [&to], |r| r.get::<_, i64>(0)).unwrap() == 1).await;
    assert_eq!(r.json("/api/taste").await, json!([[id, -1]]));
    until("搬走後還找得到", async || r.json("/api/search?q=kajiura").await["people"][0]["name"] == "梶浦由記").await;
    r.stop().await;
}

/// 同一首歌的兩份都在清單裡，刪掉哪一份都不能讓另一份變成找不到。
#[test]
fn deleting_one_copy_keeps_the_other_in_the_list() {
    for gone in ["甲", "乙"] {
        let h = Home::new();
        h.song("甲/1.wav", "一", "甲", "專輯", 1.0);
        h.seen(None);
        fs::create_dir(h.root.join("乙")).unwrap();
        fs::copy(h.root.join("甲/1.wav"), h.root.join("乙/1.wav")).unwrap();
        h.seen(Some(&["乙"]));
        let db = h.db();
        let list = pl::create(&db, "清單", None, None).unwrap();
        pl::add(&db, list, &[pl::Add::Track(h.id("甲/1.wav")), pl::Add::Track(h.id("乙/1.wav"))], pl::Dup::All).unwrap();
        fs::remove_dir_all(h.root.join(gone)).unwrap();
        h.seen(Some(&[gone]));
        let left = if gone == "甲" { "乙/1.wav" } else { "甲/1.wav" };
        assert_eq!(h.show(list), [left, left], "刪掉{gone}");
    }
}
