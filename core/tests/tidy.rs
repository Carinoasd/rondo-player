//! 整理音樂庫與依資料夾瀏覽：列得對、不亂列、修得好、還得回去、音檔不動。
mod common;
#[path = "common/server.rs"]
mod server;
use common::wav;
use rondo_core::sync::{self, Options};
use rondo_core::{edit, folders, library as lib, tidy};
use rusqlite::Connection;
use serde_json::{json, Value};
use std::fs;
use std::path::{Path, PathBuf, MAIN_SEPARATOR as S};

struct Place {
    _tmp: tempfile::TempDir,
    root: PathBuf,
    data: PathBuf,
}

/// （檔案, 秒, 專輯, 曲名, 演出, 第幾片, 曲號）；空的欄位不寫。
type Song<'a> = (&'a str, f64, &'a str, &'a str, &'a str, &'a str, &'a str);

impl Place {
    fn new(songs: &[Song]) -> Self {
        let tmp = tempfile::Builder::new().prefix("整 理").tempdir().unwrap();
        let p = Self { root: tmp.path().join("音樂"), data: tmp.path().join("資料"), _tmp: tmp };
        fs::create_dir_all(p.data.join("covers")).unwrap();
        for (i, (file, secs, album, title, artist, disc, no)) in songs.iter().enumerate() {
            let tags: Vec<_> = [("album", *album), ("title", title), ("artist", artist), ("disc", disc), ("track", no)].into_iter().filter(|t| !t.1.is_empty()).collect();
            let to = p.root.join(file);
            fs::create_dir_all(to.parent().unwrap()).unwrap();
            wav(&to, *secs, i as u8 + 1, &tags);
        }
        p.scan();
        p
    }

    fn roots(&self) -> Vec<String> {
        vec![self.root.to_str().unwrap().to_string()]
    }

    fn scan(&self) {
        sync::scan(&self.data.join("library.db"), &self.data.join("covers"), &self.roots(), &Options::default()).unwrap();
    }

    fn db(&self) -> Connection {
        lib::connect(&self.data.join("library.db")).unwrap()
    }

    fn redo(&self, hit: std::collections::HashSet<i64>) {
        sync::redo(&self.data.join("library.db"), &self.data.join("covers"), &self.roots(), &hit, &Options::default()).unwrap();
    }

    fn list(&self, kind: &str) -> Vec<Value> {
        tidy::report(&self.db(), false).unwrap()[kind].as_array().unwrap().clone()
    }

    /// 每張專輯：名稱與各首的「片-曲號 曲名」。
    fn albums(&self) -> Vec<String> {
        let db = self.db();
        let v = lib::rows(&db, "SELECT a.title,(SELECT group_concat(x,',') FROM (SELECT t.disc||'-'||COALESCE(t.no,'')||t.title x FROM tracks t WHERE t.album_id=a.id ORDER BY t.disc,t.no,t.title)) l FROM albums a WHERE a.n>0 ORDER BY 1,2", vec![]).unwrap();
        v.iter().map(|r| format!("{}：{}", r["title"].as_str().unwrap(), r["l"].as_str().unwrap())).collect()
    }
}

fn ids(v: &Value) -> Vec<i64> {
    v["albums"].as_array().unwrap().iter().map(|a| a["id"].as_i64().unwrap()).collect()
}

fn titles(v: &[Value]) -> Vec<&str> {
    v.iter().map(|x| x["album"]["title"].as_str().unwrap()).collect()
}

#[test]
fn discs_in_sibling_folders_are_joined_and_parted() {
    let p = Place::new(&[
        ("甲/星 [Disc 1]/01.wav", 1.0, "星", "一", "甲", "", "1"), ("甲/星 [Disc 1]/02.wav", 1.2, "星", "二", "甲", "", "2"),
        ("甲/星 [Disc 2]/01.wav", 1.4, "星", "三", "甲", "", "1"), ("甲/星 [Disc 2]/02.wav", 1.6, "星", "四", "甲", "", "2"),
        // 名稱不同的不列
        ("甲/歌集 CD1/01.wav", 1.0, "春の歌集", "五", "甲", "", "1"), ("甲/歌集 CD2/01.wav", 1.0, "秋の歌集", "六", "甲", "", "1"),
    ]);
    let before = p.albums();
    let list = p.list("split");
    assert_eq!(list.len(), 1, "{list:?}");
    let two = ids(&list[0]);
    // 第二張自己的更正與最愛：合起來時收著，拆開時還在
    let mut db = p.db();
    p.redo(edit::set(&mut db, "album", &two[1..], json!({"title": "星 下"}).as_object().unwrap()).unwrap());
    p.redo(edit::set(&mut db, "album", &two[1..], json!({"title": null, "year": 1999}).as_object().unwrap()).unwrap());
    db.execute("INSERT INTO likes SELECT path,1 FROM tracks WHERE title='三'", []).unwrap();
    p.redo(tidy::join(&mut db, &two).unwrap());
    let one = "星：1-1一,1-2二,2-1三,2-2四".to_string();
    assert!(p.albums().contains(&one) && p.list("split").is_empty(), "{:?}", p.albums());
    let id: i64 = db.query_row("SELECT id FROM albums WHERE title='星' AND n=4", [], |r| r.get(0)).unwrap();
    assert!(id == two[0] && tidy::joined(&db, id).unwrap(), "編號不變");
    assert!(edit::all(&db, 100, 0).unwrap().iter().all(|e| e["field"] != "into"));

    // 整個重建、改資料夾名稱之後還在一起
    rondo_core::index::rebuild(&mut db, &p.roots()).unwrap();
    assert!(p.albums().contains(&one));
    fs::rename(p.root.join("甲"), p.root.join("乙")).unwrap();
    p.scan();
    assert!(p.albums().contains(&one), "{:?}", p.albums());
    fs::rename(p.root.join("乙"), p.root.join("甲")).unwrap();
    p.scan();

    p.redo(tidy::part(&mut db, id).unwrap());
    assert_eq!(p.albums(), before);
    assert_eq!(db.query_row("SELECT year FROM albums WHERE title='星' AND id<>? AND n>0", [id], |r| r.get::<_, Option<i64>>(0)).unwrap(), Some(1999));
    assert_eq!(db.query_row("SELECT COUNT(*) FROM likes l JOIN tracks t ON t.path=l.path WHERE t.title='三'", [], |r| r.get::<_, i64>(0)).unwrap(), 1);
    assert!(tidy::join(&mut db, &[two[0]]).is_err() && tidy::join(&mut db, &[two[0], two[0]]).is_err() && tidy::join(&mut db, &[two[0], 999_999]).is_err());
}

/// 名稱、資料夾看第一片；封面從第一片開始找，都沒有才用後面的。
#[test]
fn a_joined_album_takes_after_its_first_disc() {
    let p = Place::new(&[("星/一/01.wav", 1.0, "星 上", "一", "甲", "", "1"), ("星/一/02.wav", 1.2, "星 上", "二", "甲", "", "2"), ("星/二/01.wav", 1.4, "星 下", "三", "甲", "", "1")]);
    image::RgbImage::from_pixel(300, 300, image::Rgb([200, 30, 30])).save(p.root.join("星/二/cover.png")).unwrap();
    let mut db = p.db();
    db.execute("UPDATE albums SET cover_sig=NULL", []).unwrap(); // 圖是第一次整理之後才放的
    sync::scan(&p.data.join("library.db"), &p.data.join("covers"), &p.roots(), &Options { rebuild: true, ..Default::default() }).unwrap();
    let id = |t: &str| db.query_row("SELECT id FROM albums WHERE title=?", [t], |r| r.get::<_, i64>(0)).unwrap();
    let two = [id("星 上"), id("星 下")];
    let red: String = db.query_row("SELECT cover FROM albums WHERE id=?", [two[1]], |r| r.get(0)).unwrap();
    p.redo(tidy::join(&mut db, &two).unwrap());
    let look = |db: &Connection| db.query_row("SELECT title,folder,cover FROM albums WHERE id=? AND n=3", [two[0]], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, Option<String>>(2)?))).unwrap();
    let want = ("星 上".to_string(), p.root.join("星").join("一").to_str().unwrap().to_string(), Some(red));
    assert_eq!(look(&db), want);
    rondo_core::index::rebuild(&mut db, &p.roots()).unwrap();
    assert_eq!(look(&db), want);
    p.redo(tidy::part(&mut db, two[0]).unwrap());
    assert_eq!(p.albums(), ["星 上：1-1一,1-2二", "星 下：1-1三"]);
    assert_eq!(db.query_row("SELECT cover FROM albums WHERE id=?", [two[0]], |r| r.get::<_, Option<String>>(0)).unwrap(), None);
}

#[test]
fn one_folder_with_differently_written_names() {
    let p = Place::new(&[
        ("歌/1.wav", 1.0, "夏の歌", "一", "甲", "", "1"), ("歌/2.wav", 1.2, "夏の歌", "二", "甲", "", "2"), ("歌/3.wav", 1.4, "夏の歌!?", "三", "甲", "", "3"),
        ("補/1.wav", 1.0, "冬", "一", "甲", "", "1"), ("補/2.wav", 1.2, "冬", "二", "甲", "", "2"), ("補/3.wav", 1.4, "ふゆ", "三", "甲", "", "3"), ("補/4.wav", 1.4, "冬", "四", "甲", "", "4"),
        // 隨手放在一起的單曲不列
        ("下載/a.wav", 1.0, "單曲一", "甲", "甲", "", "1"), ("下載/b.wav", 1.0, "單曲二", "乙", "乙", "", "1"), ("下載/c.wav", 1.0, "單曲三", "丙", "丙", "", "3"),
    ]);
    let list = p.list("split");
    assert_eq!(list.len(), 2, "{list:?}");
    let mut db = p.db();
    for g in &list {
        p.redo(tidy::join(&mut db, &ids(g)).unwrap());
    }
    let all = p.albums();
    assert!(all.iter().any(|a| a.ends_with("：1-1一,1-2二,1-3三")) && all.iter().any(|a| a.ends_with("：1-1一,1-2二,1-3三,1-4四")), "{all:?}");
    assert!(p.list("split").is_empty() && p.list("gaps").is_empty(), "{:?} {:?}", p.list("split"), p.list("gaps"));
}

#[test]
fn repeated_albums_and_songs() {
    let p = Place::new(&[
        ("a/1.wav", 1.0, "星", "一", "甲", "", "1"), ("a/2.wav", 2.0, "星", "二", "甲", "", "2"), ("b/1.wav", 1.0, "星", "一", "甲", "", "1"), ("b/2.wav", 2.0, "星", "二", "甲", "", "2"),
        // 多一首的是另一個版本，不是重複
        ("c/1.wav", 1.0, "月", "一", "乙", "", "1"), ("c/2.wav", 2.0, "月", "二", "乙", "", "2"), ("d/1.wav", 1.0, "月", "一", "乙", "", "1"), ("d/2.wav", 2.0, "月", "二", "乙", "", "2"), ("d/3.wav", 2.5, "月", "三", "乙", "", "3"),
        // 複製出來的同一首；同名但曲號不同的（例如間奏）不算
        ("e/01 歌.wav", 1.0, "日", "歌", "丙", "", "1"), ("e/01 歌 (1).wav", 1.0, "日", "歌", "丙", "", "1"), ("e/02.wav", 1.5, "日", "間奏", "丙", "", "2"), ("e/03.wav", 1.5, "日", "間奏", "丙", "", "3"),
    ]);
    let double = p.list("double");
    assert_eq!(double.len(), 1, "{double:?}");
    assert!(double[0]["albums"][0]["folder"].as_str().unwrap().ends_with('a') && double[0]["albums"][1]["ext"] == "wav");
    let twice = p.list("twice");
    assert_eq!((titles(&twice), twice[0]["songs"].as_array().unwrap().len(), twice[0]["songs"][0].as_array().unwrap().len()), (vec!["日"], 1, 2));
    assert!(p.list("gaps").is_empty(), "重複的那首不另外算成曲號重複");

    // 忽略、再看一次、放回來
    let db = p.db();
    let key = double[0]["key"].as_str().unwrap();
    tidy::skip(&db, "double", key, true).unwrap();
    assert!(p.list("double").is_empty());
    let hidden = tidy::report(&db, true).unwrap();
    assert!(hidden["double"].as_array().unwrap().len() == 1 && hidden["twice"].as_array().unwrap().is_empty() && hidden["skipped"] == 1);
    tidy::skip(&db, "double", key, false).unwrap();
    assert_eq!(p.list("double").len(), 1);
    assert!(tidy::skip(&db, "別的", key, true).is_err());
}

#[test]
fn numbers_names_and_covers() {
    let p = Place::new(&[
        ("a/01 一.wav", 1.0, "缺", "一", "甲", "", "1"), ("a/02 二.wav", 1.1, "缺", "二", "甲", "", "2"), ("a/04 四.wav", 1.2, "缺", "四", "甲", "", "4"),
        ("b/01 一.wav", 1.0, "沒號", "一", "甲", "", "1"), ("b/02 二.wav", 1.1, "沒號", "二", "甲", "", "1"), ("b/03 三.wav", 1.2, "沒號", "三", "甲", "", "1"),
        ("c/x.wav", 1.0, "好", "一", "甲", "", "1"), ("c/y.wav", 1.1, "好", "二", "甲", "", "2"),
        ("d/x.wav", 1.0, "百", "一", "甲", "1", "101"), ("d/y.wav", 1.1, "百", "二", "甲", "1", "102"),
        ("e/星.wav", 1.0, "無名", "Track 01", "", "", "1"), ("e/月.wav", 1.1, "無名", "月", "乙", "", "2"),
    ]);
    let gaps = p.list("gaps");
    assert_eq!(titles(&gaps), ["沒號", "缺"], "{:?}", p.albums());
    assert_eq!((&gaps[0]["discs"][0]["twice"], &gaps[0]["fix"], &gaps[1]["discs"][0]["missing"], &gaps[1]["fix"]), (&json!([1]), &json!(2), &json!([3]), &Value::Null));
    let names = p.list("names");
    assert_eq!((titles(&names), names[0]["artist"].as_array().unwrap().len(), names[0]["title"].as_array().unwrap().len()), (vec!["無名"], 1, 1));
    assert_eq!(p.list("cover").len(), 5);

    let files = || { let mut v: Vec<_> = walk(&p.root).into_iter().map(|f| (fs::read(&f).unwrap(), f)).collect(); v.sort(); v };
    let before = files();
    let mut db = p.db();
    let id = gaps[0]["album"]["id"].as_i64().unwrap();
    p.redo(tidy::number(&mut db, id).unwrap());
    assert!(p.albums().contains(&"沒號：1-1一,1-2二,1-3三".to_string()), "{:?}", p.albums());
    assert_eq!(titles(&p.list("gaps")), ["缺"]);
    assert!(tidy::number(&mut db, gaps[1]["album"]["id"].as_i64().unwrap()).is_err(), "少一首時不能改曲號");
    // 照一般的更正還原
    let songs = lib::ids(&db, "SELECT id FROM tracks WHERE album_id=?", vec![id.into()]).unwrap();
    p.redo(edit::set(&mut db, "track", &songs, json!({"track": null}).as_object().unwrap()).unwrap());
    assert_eq!(titles(&p.list("gaps")), ["沒號", "缺"]);
    // 補上人名之後不再列出
    let song = names[0]["artist"][0].as_i64().unwrap();
    p.redo(edit::set(&mut db, "track", &[song], json!({"artist": [{"name": "丁"}], "title": "ほし"}).as_object().unwrap()).unwrap());
    assert!(p.list("names").is_empty());
    assert!(files() == before, "音檔不能動");
}

fn walk(dir: &Path) -> Vec<PathBuf> {
    fs::read_dir(dir).unwrap().flat_map(|e| { let p = e.unwrap().path(); if p.is_dir() { walk(&p) } else { vec![p] } }).collect()
}

#[test]
fn folders_level_by_level() {
    let p = Place::new(&[
        ("甲/2 二/1.wav", 1.0, "二", "b", "甲", "", "1"), ("甲/10 十/1.wav", 1.0, "十", "c", "甲", "", "1"), ("甲/10 十/深/1.wav", 1.0, "深", "d", "甲", "", "1"),
        ("甲/10.wav", 1.0, "散", "十", "甲", "", "1"), ("甲/9.wav", 1.0, "散", "九", "甲", "", "2"), ("甲乙/1.wav", 1.0, "另", "a", "甲", "", "1"),
    ]);
    let (db, roots) = (p.db(), p.roots());
    let see = |dir: Option<&str>| folders::view(&db, &roots, dir).unwrap();
    let names = |v: &Value| v["folders"].as_array().unwrap().iter().map(|f| format!("{} {}", f["name"].as_str().unwrap(), f["n"])).collect::<Vec<_>>();
    let title = |i: &Value| db.query_row("SELECT title FROM tracks WHERE id=?", [i.as_i64()], |r| r.get::<_, String>(0)).unwrap();
    let top = see(None).unwrap();
    assert_eq!(names(&top), [format!("{} 6", lib::normpath(&roots[0]))]);
    let root = see(top["folders"][0]["path"].as_str()).unwrap();
    assert_eq!((names(&root), &root["up"]), (vec!["甲 5".to_string(), "甲乙 1".to_string()], &Value::Null));
    let a = see(root["folders"][0]["path"].as_str()).unwrap();
    assert_eq!((names(&a), a["tracks"].as_array().unwrap().iter().map(title).collect::<Vec<_>>()), (vec!["2 二 1".into(), "10 十 2".into()], vec!["九".to_string(), "十".into()]));
    assert_eq!((&a["up"], &a["name"]), (&root["path"], &json!("甲")));
    let all: Vec<String> = folders::ids(&db, a["path"].as_str().unwrap()).unwrap().iter().map(|i| title(&json!(i))).collect();
    assert_eq!(all, ["b", "d", "c", "九", "十"], "和一層一層往下看的順序相同");
    let two = [roots.clone(), vec![p.data.to_str().unwrap().to_string()]].concat();
    assert_eq!(folders::view(&db, &two, root["path"].as_str()).unwrap().unwrap()["up"], "", "有兩個時，往上是它們的清單");
    // 音樂資料夾以外的一律看不到
    let up = p.root.parent().unwrap().to_str().unwrap();
    for bad in [up, "/", "", &format!("{}{S}..", roots[0]), &format!("{}{S}沒有", roots[0]), &format!("{}甲", roots[0])] {
        assert!(see(Some(bad)).is_none(), "{bad}");
    }
}

/// 經過伺服器：合起來之後畫面要換，手機不能用。
#[tokio::test]
async fn through_the_server() {
    let p = Place::new(&[("星 CD1/01.wav", 1.0, "星", "一", "甲", "", "1"), ("星 CD2/01.wav", 1.4, "星", "二", "甲", "", "1")]);
    let Some(r) = server::Rig::new(&p.data, None).await else { return };
    assert_eq!(r.post("/api/folders", &json!({"folders": p.roots()}).to_string()).await.0, 200);
    server::until("掃描完", async || r.json("/api/library").await["scanning"] == false && r.json("/api/tidy").await["split"].as_array().unwrap().len() == 1).await;
    let g = r.json("/api/tidy").await["split"][0].clone();
    let done = r.post("/api/tidy", &json!({"do": "join", "ids": ids(&g)}).to_string()).await;
    assert_eq!(done.0, 200, "{done:?}");
    let list = r.json("/api/browse/albums").await;
    assert_eq!((list.as_array().unwrap().len(), &list[0]["title"]), (1, &json!("星")));
    let id = &list[0]["id"];
    assert_eq!(r.json(&format!("/api/editions/{id}")).await["joined"], true);
    assert_eq!(r.post("/api/tidy", &json!({"do": "part", "ids": [id]}).to_string()).await.0, 200);
    assert_eq!(r.json("/api/browse/albums").await.as_array().unwrap().len(), 2);
    assert_eq!(r.post("/api/tidy", &json!({"do": "skip", "kind": "split", "key": g["key"], "on": true}).to_string()).await.0, 200);
    assert_eq!(r.json("/api/tidy").await["skipped"], 1);
    for bad in [json!({}), json!({"do": "別的", "ids": [1]}), json!({"do": "part", "ids": [1, 2]}), json!({"do": "skip", "kind": "split", "key": 1, "on": true}), json!({"do": "join", "ids": "全部"})] {
        assert_eq!(r.post("/api/tidy", &bad.to_string()).await.0, 400, "{bad}");
    }
    assert_eq!(r.json("/api/folder").await["folders"][0]["n"], 2);
    assert_eq!(r.get("/api/folder?path=%2Fetc").await.0, 404);
    // 沒有視窗時打不開；真的打開的情況在 `welcome.rs`
    assert_eq!((r.post("/api/reveal", r#"{"track":1}"#).await.0, r.post("/api/reveal", r#"{"id":1}"#).await.0), (404, 400));
    assert_eq!(r.post("/api/remote", r#"{"on":true}"#).await.0, 200);
    // 配對過、什麼都允許的手機也不行
    let port = r.json("/api/remote").await["port"].clone();
    let code = r.post("/api/remote/invite", "{}").await.1["code"].clone();
    let paired = ask(&port, "POST", "/pair", "", &json!({"code": code}).to_string()).await;
    let cookie = paired.lines().find_map(|l| l.to_lowercase().starts_with("set-cookie: ").then(|| l[12..].split(';').next().unwrap().to_string())).unwrap();
    let who = format!("Cookie: {cookie}\r\n");
    let phone = r.json("/api/remote").await["phones"][0]["id"].clone();
    assert_eq!(r.post("/api/remote/allow", &json!({"id": phone, "play": true, "download": true}).to_string()).await.0, 200);
    assert!(ask(&port, "GET", "/api/browse/albums", &who, "").await.starts_with("HTTP/1.1 200"));
    for (method, path, body) in [("GET", "/api/tidy", ""), ("POST", "/api/tidy", "{}"), ("GET", "/api/folder", ""), ("GET", "/api/folder/ids?path=/", ""), ("POST", "/api/reveal", r#"{"id":1}"#)] {
        assert!(ask(&port, method, path, &who, body).await.starts_with("HTTP/1.1 404"), "{path}");
    }
    r.stop().await;
}

async fn ask(port: &Value, method: &str, path: &str, extra: &str, body: &str) -> String {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let mut s = tokio::net::TcpStream::connect(format!("127.0.0.1:{port}")).await.unwrap();
    s.write_all(format!("{method} {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nContent-Type: application/json\r\n{extra}Content-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).as_bytes()).await.unwrap();
    let mut out = Vec::new();
    s.read_to_end(&mut out).await.unwrap();
    String::from_utf8_lossy(&out).into_owned()
}
