//! 整個程式跑起來：手機、還原、背景工作放在一起。
mod common;
#[path = "common/server.rs"]
mod server;
use common::wav;
use rondo_core::{backup, library as lib};
use serde_json::{json, Value};
use server::{until, Rig};
use std::fs;
use std::path::{Path, PathBuf};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

async fn send(port: u16, path: &str, who: &str, b: Value) -> (u16, String, Value) {
    let mut s = tokio::net::TcpStream::connect(("127.0.0.1", port)).await.unwrap();
    let (body, m) = if b.is_null() { (String::new(), "GET") } else { (b.to_string(), "POST") };
    s.write_all(format!("{m} {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nContent-Type: application/json\r\n{who}Content-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).as_bytes()).await.unwrap();
    let mut all = vec![];
    s.read_to_end(&mut all).await.unwrap();
    let cut = all.windows(4).position(|w| w == b"\r\n\r\n").unwrap();
    let head = String::from_utf8_lossy(&all[..cut]).to_lowercase();
    (head[9..12].parse().unwrap(), head, serde_json::from_slice(&all[cut + 4..]).unwrap_or_default())
}

struct Place { _tmp: tempfile::TempDir, data: PathBuf, root: PathBuf }

fn place() -> Place {
    let tmp = tempfile::tempdir().unwrap();
    let (data, root) = (tmp.path().join("資料"), tmp.path().join("音樂"));
    fs::create_dir_all(&root).unwrap();
    for i in 1..=3 { wav(&root.join(format!("專輯/{i}.wav")), 1.0 + i as f64 / 5.0, i as u8, &[("title", &format!("曲{i}")), ("artist", "甲"), ("album", "專輯")]); }
    Place { _tmp: tmp, data, root }
}

async fn begin(p: &Place) -> Rig {
    let r = Rig::new(&p.data, None).await.unwrap();
    assert_eq!(r.post("/api/folders", &json!({"folders": [p.root]}).to_string()).await.0, 200);
    until("掃描完", async || r.json("/api/library").await["scanning"] == false && r.json("/api/tracks").await.as_array().unwrap().len() == 3).await;
    r
}

async fn pair(r: &Rig) -> (u16, String) {
    assert_eq!(r.post("/api/remote", &json!({"on": true}).to_string()).await.0, 200);
    let port = r.json("/api/remote").await["port"].as_u64().unwrap() as u16;
    let code = r.post("/api/remote/invite", "{}").await.1["code"].clone();
    let (c, head, _) = send(port, "/pair", "", json!({"code": code})).await;
    assert_eq!(c, 200);
    let cookie = head.lines().find_map(|l| l.strip_prefix("set-cookie: ")).unwrap().split(';').next().unwrap().to_string();
    let id = r.json("/api/remote").await["phones"][0]["id"].clone();
    assert_eq!(r.post("/api/remote/allow", &json!({"id": id, "play": true, "download": true}).to_string()).await.0, 200);
    (port, format!("Cookie: {cookie}\r\n"))
}

fn id(p: &Place, name: &str) -> i64 {
    lib::connect(&p.data.join("library.db")).unwrap().query_row("SELECT id FROM files WHERE path LIKE ?", [format!("%{}", name.replace('/', std::path::MAIN_SEPARATOR_STR))], |r| r.get(0)).unwrap()
}

async fn restart(r: Rig, data: &Path) -> Rig {
    r.stop().await;
    Rig::new(data, None).await.unwrap()
}

/// 手機離線時聽了歌，電腦上的檔案這時改了名：連回來補的紀錄要算進去。
#[tokio::test]
async fn offline_plays_survive_a_rename() {
    let p = place();
    let r = begin(&p).await;
    let (port, who) = pair(&r).await;
    let one = id(&p, "1.wav");
    let key = send(port, "/api/keys", &who, json!({"ids": [one]})).await.2[one.to_string()].clone();
    common::mv(&p.root.join("專輯"), &p.root.join("改名"));
    until("認得搬家", async || lib::connect(&p.data.join("library.db")).unwrap().query_row("SELECT path LIKE '%改名%' FROM tracks WHERE id=?", [one], |r| r.get::<_, bool>(0)).unwrap_or(false)).await;
    let (code, _, _) = send(port, "/api/plays", &who, json!({"plays": [{"uid": "aaaaaaaaaaaaaaaa", "id": one, "key": key, "ago": 60}]})).await;
    let n = r.json(&format!("/api/rows?ids={one}")).await[0]["plays"].clone();
    r.stop().await;
    assert_eq!((code, n), (200, json!(1)), "回覆 200，手機就會刪掉那筆紀錄");
}

/// 手機補紀錄時檔案剛好不在：先記在原本的位置，檔案回來（換了資料夾也一樣）就算進去。
#[tokio::test]
async fn offline_plays_wait_for_the_file() {
    let p = place();
    let r = begin(&p).await;
    let (port, who) = pair(&r).await;
    let one = id(&p, "1.wav");
    let key = send(port, "/api/keys", &who, json!({"ids": [one]})).await.2[one.to_string()].clone();
    assert_eq!(r.post("/api/pl/later", &json!({"ids": [one]}).to_string()).await.0, 200);
    let left = async || r.json("/api/pl").await["lists"][0]["n"].clone();
    let count = async |n: usize| until("掃描完", async || r.json("/api/tracks").await.as_array().unwrap().len() == n).await;
    common::mv(&p.root.join("專輯/1.wav"), &p._tmp.path().join("1.wav"));
    count(2).await;
    // 舊版下載的代號沒有記下來，用位置算得出來；別的代號不算
    lib::connect(&p.data.join("library.db")).unwrap().execute("DELETE FROM ph_key", []).unwrap();
    let post = async |uid: &str, key: &Value| send(port, "/api/plays", &who, json!({"plays": [{"uid": uid, "id": one, "key": key, "ago": 60}]})).await.0;
    assert_eq!((post("aaaaaaaaaaaaaaaa", &key).await, post("aaaaaaaaaaaaaaaa", &key).await, post("bbbbbbbbbbbbbbbb", &json!("別首")).await), (200, 200, 200));
    fs::create_dir(p.root.join("換個地方")).unwrap();
    common::mv(&p._tmp.path().join("1.wav"), &p.root.join("換個地方/1.wav"));
    count(3).await;
    assert_eq!((r.json(&format!("/api/rows?ids={one}")).await[0]["plays"].clone(), left().await), (json!(1), json!(0)));
    r.stop().await;
}

/// 索引正在寫入時，手機補的播放紀錄要排隊等，不是當成失敗。
#[tokio::test]
async fn offline_plays_wait_for_other_writers() {
    let p = place();
    let r = begin(&p).await;
    let (port, who) = pair(&r).await;
    let one = id(&p, "1.wav");
    let key = send(port, "/api/keys", &who, json!({"ids": [one]})).await.2[one.to_string()].clone();
    let (stop, path) = (std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)), p.data.join("library.db"));
    let end = stop.clone();
    let busy = std::thread::spawn(move || {
        let db = lib::connect(&path).unwrap();
        while !end.load(std::sync::atomic::Ordering::SeqCst) {
            db.execute("INSERT OR REPLACE INTO kv VALUES('test','1')", []).unwrap();
        }
    });
    let mut codes = Vec::new();
    for i in 0..60 {
        // 前面放找不到的歌，讀取的時間才夠長
        let plays: Vec<Value> = (0..200).map(|n| json!({"uid": format!("{i:08}{n:08}"), "id": if n < 199 { 999_999 } else { one }, "key": if n < 199 { json!("沒有") } else { key.clone() }, "ago": 60})).collect();
        codes.push(send(port, "/api/plays", &who, json!({"plays": plays})).await.0);
    }
    stop.store(true, std::sync::atomic::Ordering::SeqCst);
    busy.join().unwrap();
    let n = r.json(&format!("/api/rows?ids={one}")).await[0]["plays"].clone();
    r.stop().await;
    assert_eq!((codes, n), (vec![200; 60], json!(60)));
}

/// 還原備份之後，手機照平常回報位置：電腦上的佇列要是手機現在的，不能是備份裡的舊佇列配上新的位置。
#[tokio::test]
async fn phone_queue_after_restore() {
    let p = place();
    let r = begin(&p).await;
    let (port, who) = pair(&r).await;
    let [a, b, c] = ["1.wav", "2.wav", "3.wav"].map(|n| id(&p, n));
    assert_eq!(send(port, "/api/zone", &who, json!({"rev": 0, "ids": [a, b, c], "index": 0})).await.0, 200);
    until("存好", async || lib::connect(&p.data.join("library.db")).unwrap().query_row("SELECT COUNT(*) FROM ph_zone", [], |r| r.get::<_, i64>(0)).unwrap() == 1).await;
    let file = backup::make(&p.data, p._tmp.path(), backup::Kind::Manual).unwrap();
    // 備份之後手機換了佇列
    assert_eq!(send(port, "/api/zone", &who, json!({"rev": 0, "ids": [c, a], "index": 0})).await.0, 200);
    backup::prepare(&p.data, &file).unwrap();
    let r = restart(r, &p.data).await;
    let port = r.json("/api/remote").await["port"].as_u64().unwrap() as u16;
    // 手機的 rev 沒變，只回報位置（phone-engine.js 的 sync）
    let (code, _, _) = send(port, "/api/zone", &who, json!({"rev": 0, "index": 1, "pos": 0.5})).await;
    let z = send(port, "/api/zone", &who, Value::Null).await.2;
    r.stop().await;
    assert!(code == 409 || z["ids"] == json!([c, a]), "回覆 {code}，手機在播 {a}，電腦以為是 {}：{z}", z["ids"][1]);
}

/// 備份檔裡 `ph_zone`、`au_loud` 的形狀不對：要在檢查時拒絕，不能還原後打不開。
#[tokio::test]
async fn odd_tables_do_not_stop_the_program() {
    let mut wrong = vec![];
    for (table, sql) in [("ph_zone", "DROP TABLE ph_zone; CREATE TABLE ph_zone(x)"), ("au_loud", "DROP TABLE au_loud; CREATE TABLE au_loud(x)")] {
        let p = place();
        let r = begin(&p).await;
        r.stop().await;
        let good = backup::make(&p.data, p._tmp.path(), backup::Kind::Manual).unwrap();
        let raw = p._tmp.path().join("x.db");
        std::io::copy(&mut flate2::read::GzDecoder::new(fs::File::open(&good).unwrap()), &mut fs::File::create(&raw).unwrap()).unwrap();
        rusqlite::Connection::open(&raw).unwrap().execute_batch(sql).unwrap();
        let bad = p._tmp.path().join("改.rondo-backup");
        let mut gz = flate2::write::GzEncoder::new(fs::File::create(&bad).unwrap(), flate2::Compression::fast());
        std::io::copy(&mut fs::File::open(&raw).unwrap(), &mut gz).unwrap();
        gz.finish().unwrap();
        if backup::prepare(&p.data, &bad).is_err() { continue }
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        for again in 0..2 {
            let r = rondo_core::server::App::start(rondo_core::server::Config { data: p.data.clone(), mpv: common::mpv().unwrap(), null_audio: true, idle_exit: None, web: std::sync::Arc::new(rondo_core::ext::net::Nowhere), remote_port: 0 }, port).await;
            if let Err(e) = r { wrong.push(format!("{table} 第 {again} 次啟動：{e}")); }
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

/// 先複製、再刪掉原檔：正在用副本的佇列不能少歌。
#[tokio::test]
async fn queue_keeps_the_copy() {
    let p = place();
    for i in 1..=3 { wav(&p.root.join(format!("專輯/{i}.wav")), 60.0 + i as f64, i as u8, &[("title", &format!("曲{i}")), ("artist", "甲"), ("album", "專輯")]); }
    let r = begin(&p).await;
    fs::create_dir_all(p.root.join("新")).unwrap();
    for i in 1..=3 { fs::copy(p.root.join(format!("專輯/{i}.wav")), p.root.join(format!("新/{i}.wav"))).unwrap(); }
    until("看到副本", async || r.json("/api/tracks").await.as_array().unwrap().len() == 6).await;
    let new = ["新/1.wav", "新/2.wav", "新/3.wav"].map(|n| id(&p, n));
    let (code, v) = r.post("/api/do/add", &json!({"ids": new}).to_string()).await;
    assert_eq!(code, 200, "{v}");
    assert_eq!(r.json("/api/queue").await["tracks"].as_array().unwrap().len(), 3);
    fs::remove_dir_all(p.root.join("專輯")).unwrap();
    until("看到刪除", async || r.json("/api/tracks").await.as_array().unwrap().len() == 3).await;
    tokio::time::sleep(std::time::Duration::from_millis(500)).await;
    // 編號換過之後，自動更新還在跑，佇列也存得下來
    wav(&p.root.join("再來/4.wav"), 64.0, 4, &[("title", "曲4"), ("artist", "甲"), ("album", "再來")]);
    until("換過編號後還會自動更新", async || r.json("/api/tracks").await.as_array().unwrap().len() == 4).await;
    let q = r.json("/api/queue").await;
    println!("副本原本 {new:?}，現在 {:?}", ["新/1.wav", "新/2.wav", "新/3.wav"].map(|n| id(&p, n)));
    r.stop().await;
    assert_eq!(q["tracks"].as_array().unwrap().len(), 3, "{q}");
}

/// 換下來的佇列裡是副本，之後才刪原檔：復原和切換回來都不能少歌，電台也還是同一首歌的。
#[tokio::test]
async fn a_replaced_queue_keeps_the_copy() {
    for how in ["undo", "switch", "radio"] {
        let p = place();
        let song = |i: usize| { wav(&p.root.join(format!("{}/{i}.wav", if i < 4 { "專輯" } else { "別的" })), 60.0 + i as f64, i as u8, &[("title", &format!("曲{i}")), ("artist", "甲"), ("album", if i < 4 { "專輯" } else { "別的" })]); };
        (1..=3).for_each(song);
        let r = begin(&p).await;
        let count = async || r.json("/api/tracks").await.as_array().unwrap().len();
        let titles = async || r.json("/api/queue").await["tracks"].as_array().unwrap().iter().map(|t| t["title"].as_str().unwrap().to_string()).collect::<Vec<_>>();
        (4..=6).for_each(song);
        until("看到別的", async || count().await == 6).await;
        fs::create_dir_all(p.root.join("新")).unwrap();
        for i in 1..=3 { fs::copy(p.root.join(format!("專輯/{i}.wav")), p.root.join(format!("新/{i}.wav"))).unwrap(); }
        until("看到副本", async || count().await == 9).await;
        let new = [1, 2, 3].map(|n| id(&p, &format!("新/{n}.wav")));
        let other = [4, 5, 6].map(|n| id(&p, &format!("別的/{n}.wav")));
        if how == "radio" {
            assert_eq!(r.post("/api/do/radio", &json!({"track": new[0]}).to_string()).await.0, 200);
        } else {
            assert_eq!(r.post("/api/do/play", &json!({"ids": new}).to_string()).await.0, 200);
            assert_eq!(r.post("/api/do/play", &json!({"ids": other}).to_string()).await.0, 200);
            until("存起來", async || r.json("/api/queues").await.as_array().unwrap().len() == 1).await;
        }
        fs::remove_dir_all(p.root.join("專輯")).unwrap();
        until("看到刪除", async || count().await == 6 && id(&p, "新/1.wav") != new[0]).await;
        tokio::time::sleep(std::time::Duration::from_millis(500)).await;
        match how {
            "undo" => { assert_eq!(r.post("/api/do/undo", "{}").await.0, 200); }
            "switch" => { let q = r.json("/api/queues").await[0]["id"].clone(); assert_eq!(r.post("/api/do/switch", &json!({"id": q}).to_string()).await.0, 200); }
            _ => {
                let db = rondo_core::library::connect(&p.data.join("library.db")).unwrap();
                let v: String = db.query_row("SELECT v FROM kv WHERE k='radio'", [], |r| r.get(0)).unwrap();
                assert_eq!(serde_json::from_str::<Value>(&v).unwrap()["seed"]["track"], id(&p, "新/1.wav"), "{v}");
            }
        }
        let l = titles().await;
        r.stop().await;
        if how != "radio" { assert_eq!(l, ["曲1", "曲2", "曲3"], "{how}"); }
    }
}

/// 掃描、備份、按最愛、更正、清單、還原同時進行：沒有錯誤，資料一致。
#[tokio::test]
async fn everything_at_once() {
    let p = place();
    for i in 10..70 { wav(&p.root.join(format!("多{}/{i}.wav", i % 6)), 0.5 + i as f64 / 50.0, i as u8, &[("title", &format!("多{i}")), ("artist", ["甲", "乙", "丙"][i % 3]), ("album", &format!("輯{}", i % 6))]); }
    let r = Rig::new(&p.data, None).await.unwrap();
    r.post("/api/folders", &json!({"folders": [p.root]}).to_string()).await;
    until("掃描完", async || r.json("/api/library").await["scanning"] == false && r.json("/api/tracks?limit=500").await.as_array().unwrap().len() == 63).await;
    let ids: Vec<i64> = r.json("/api/tracks?limit=500").await.as_array().unwrap().iter().map(|t| t["id"].as_i64().unwrap()).collect();
    let list = r.post("/api/pl", &json!({"name": "清單"}).to_string()).await.1["id"].clone();
    let dir = p._tmp.path().to_path_buf();
    let a = async { for n in 0..12 { let (at, to) = (p.root.join(format!("多{}", n % 6)), p.root.join(format!("搬{n}"))); common::mv(&at, &to); common::mv(&to, &at); assert_eq!(r.post("/api/scan", "{}").await.0, 200); tokio::time::sleep(std::time::Duration::from_millis(60)).await; } };
    let b = async { for _ in 0..4 { let x = r.post("/api/backup", &json!({"dir": dir}).to_string()).await; assert_eq!(x.0, 200, "{x:?}"); } };
    let c = async { for i in &ids { let x = r.post("/api/do/like", &json!({"id": i, "on": true}).to_string()).await; assert_eq!(x.0, 200, "{x:?}"); } };
    let d = async { for i in ids.iter().take(20) { let x = r.post("/api/edit", &json!({"kind": "track", "ids": [i], "set": {"title": format!("改{i}")}}).to_string()).await; assert_eq!(x.0, 200, "{x:?}"); } };
    let e = async { for i in &ids { let x = r.post(&format!("/api/pl/{list}"), &json!({"add": {"ids": [i]}}).to_string()).await; assert_eq!(x.0, 200, "{x:?}"); } };
    tokio::join!(a, b, c, d, e);
    until("掃描完", async || r.json("/api/library").await["scanning"] == false).await;
    r.post("/api/scan", "{}").await;
    until("掃描完", async || r.json("/api/library").await["scanning"] == false).await;
    r.stop().await;
    let db = lib::connect(&p.data.join("library.db")).unwrap();
    let n = |s: &str| db.query_row(s, [], |r| r.get::<_, i64>(0)).unwrap();
    assert_eq!([n("SELECT COUNT(*) FROM tracks t JOIN likes l ON l.path=t.path"), n("SELECT COUNT(*) FROM tracks WHERE title LIKE '改%'"), n("SELECT COUNT(*) FROM pl_item i JOIN pl_song s ON s.id=i.song JOIN tracks t ON t.path=s.path"), n("SELECT COUNT(*) FROM lb_todo")], [63, 20, 63, 0]);
}

/// 手機自己播清單或標籤時，要拿得到編號。
#[tokio::test]
async fn phones_get_lists_and_tags() {
    let p = place();
    let r = begin(&p).await;
    let (port, who) = pair(&r).await;
    let (a, b) = (id(&p, "1.wav"), id(&p, "2.wav"));
    let list = r.post("/api/pl", &json!({"name": "清單", "add": {"ids": [b, a, b]}}).to_string()).await.1["id"].clone();
    assert_eq!(r.post("/api/tags", &json!({"name": "標", "kind": "track", "ids": [a]}).to_string()).await.0, 200);
    let tag = r.json("/api/pl").await["tags"][0]["id"].clone();
    let got = [send(port, &format!("/api/ids?list={list}"), &who, Value::Null).await, send(port, &format!("/api/ids?tag={tag}"), &who, Value::Null).await].map(|x| (x.0, x.2));
    r.stop().await;
    assert_eq!(got, [(200, json!([b, a, b])), (200, json!([a]))]);
}

/// 還原代號算法不同的舊備份（重灌後先配對手機）：手機離線時的紀錄還是要算進去。
#[tokio::test]
async fn offline_plays_survive_a_foreign_backup() {
    let p = place();
    let r = begin(&p).await;
    let (port, who) = pair(&r).await;
    let one = id(&p, "1.wav");
    let key = send(port, "/api/keys", &who, json!({"ids": [one]})).await.2[one.to_string()].clone();
    let old = p._tmp.path().join("舊");
    fs::create_dir(&old).unwrap();
    let q = Place { _tmp: tempfile::tempdir().unwrap(), data: old, root: p.root.clone() };
    begin(&q).await.stop().await;
    let file = backup::make(&q.data, p._tmp.path(), backup::Kind::Manual).unwrap();
    backup::prepare(&p.data, &file).unwrap();
    let r = restart(r, &p.data).await;
    let port = r.json("/api/remote").await["port"].as_u64().unwrap() as u16;
    let (code, _, _) = send(port, "/api/plays", &who, json!({"plays": [{"uid": "aaaaaaaaaaaaaaaa", "id": one, "key": key, "ago": 60}]})).await;
    let n = r.json(&format!("/api/rows?ids={}", id(&p, "1.wav"))).await[0]["plays"].clone();
    r.stop().await;
    assert_eq!((code, n), (200, json!(1)));
}

/// 拆人名的規則改過：先用原本的索引開啟，背景重建好之後通知畫面。
#[tokio::test]
async fn an_old_index_is_renewed_after_opening() {
    let p = place();
    begin(&p).await.stop().await;
    let db = lib::connect(&p.data.join("library.db")).unwrap();
    db.execute_batch("DELETE FROM kv WHERE k='names'; UPDATE tracks SET title='舊的'").unwrap();
    let r = Rig::new(&p.data, None).await.unwrap();
    until("重建好", async || r.json("/api/tracks").await.as_array().unwrap().iter().all(|t| t["title"] != "舊的")).await;
    r.stop().await;
    assert!(!lib::outdated(&db));
}

/// 手機正在播放時，背景的響度分析要像電腦自己在播一樣讓開，不能全速讀硬碟。
#[tokio::test]
async fn analysis_gives_way_to_a_phone() {
    let p = place();
    wav(&p.root.join("長.wav"), 7500.0, 9, &[("title", "長")]);
    for i in 10..50 { wav(&p.root.join(format!("多/{i}.wav")), 60.0, i, &[("title", &format!("多{i}"))]); }
    let r = Rig::new(&p.data, None).await.unwrap();
    // 先停著，等手機開始播
    assert_eq!(r.post("/api/loudness", r#"{"paused": true}"#).await.0, 200);
    assert_eq!(r.post("/api/folders", &json!({"folders": [p.root]}).to_string()).await.0, 200);
    until("掃描完", async || r.json("/api/library").await["scanning"] == false && r.json("/api/ids?kind=all").await.as_array().unwrap().len() == 44).await;
    let (port, who) = pair(&r).await;
    let (code, _, song) = send(port, "/api/stream", &who, json!({"id": id(&p, "長.wav"), "quality": "original"})).await;
    assert_eq!(code, 200, "{song}");
    // 收得慢，又不能讓系統先替它存一大段
    let s = tokio::net::TcpSocket::new_v4().unwrap();
    s.set_recv_buffer_size(200_000).unwrap();
    let mut s = s.connect(([127, 0, 0, 1], port).into()).await.unwrap();
    s.write_all(format!("GET {} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\n{who}\r\n", song["url"].as_str().unwrap()).as_bytes()).await.unwrap();
    // 手機照播放的速度慢慢收
    let feed = tokio::spawn(async move {
        let mut b = vec![0; 200_000];
        while s.read(&mut b).await.is_ok_and(|n| n > 0) { tokio::time::sleep(std::time::Duration::from_millis(100)).await; }
    });
    // 直接問，不經過網路：每個請求都會讓分析先停一下
    let done = async || r.app.loudness.status()["done"].as_i64().unwrap();
    assert_eq!(r.post("/api/loudness", r#"{"paused": false, "mode": "track"}"#).await.0, 200);
    let was = done().await;
    tokio::time::sleep(std::time::Duration::from_secs(9)).await;
    assert!(!feed.is_finished(), "還沒播完");
    let now = done().await;
    feed.abort();
    assert!(now <= was + 1, "播放時分析了 {} 首", now - was);
    // 播完之後接著做
    until("分析完", async || done().await > now + 1).await;
    r.stop().await;
}

/// 手機正在聽，歌也是從同一顆硬碟讀的：響度分析要讓開，停了才繼續。
#[tokio::test]
async fn analysis_waits_for_a_listening_phone() {
    let p = place();
    let r = begin(&p).await;
    let (port, who) = pair(&r).await;
    let one = id(&p, "1.wav");
    let zone = async |b: Value| assert_eq!(send(port, "/api/zone", &who, b).await.0, 200);
    zone(json!({"rev": 0, "ids": [one], "index": 0, "playing": true})).await;
    assert_eq!(r.post("/api/loudness", &json!({"mode": "track"}).to_string()).await.0, 200);
    tokio::time::sleep(std::time::Duration::from_secs(8)).await;
    let during = r.json("/api/loudness").await["done"].clone();
    zone(json!({"rev": 0, "index": 0, "playing": false})).await;
    server::within(30, "分析完", async || r.json("/api/loudness").await["done"] == 3).await;
    r.stop().await;
    assert_eq!(during, 0);
}

/// 每個裝置的設定在備份裡，還原後要回到備份時的樣子。
#[tokio::test]
async fn device_settings_come_back_with_a_backup() {
    let p = place();
    let r = begin(&p).await;
    let set = async |r: &Rig, exclusive: bool, fine: bool, mode: &str| {
        for b in [json!({"exclusive": exclusive}), json!({"fine": fine})] {
            assert_eq!(r.post("/api/do/output", &b.to_string()).await.0, 200);
        }
        assert_eq!(r.post("/api/loudness", &json!({"mode": mode}).to_string()).await.0, 200);
    };
    let to = async |r: &Rig, device: &str| assert_eq!(r.post("/api/do/output", &json!({"device": device}).to_string()).await.0, 200);
    let look = |r: &Rig| { let s = r.app.player.state(); (s["device"].clone(), s["exclusive"] == true, s["fine"] == true, r.app.loudness.mode().name()) };
    set(&r, true, true, "album").await;
    to(&r, "null").await; // 測試用的另一個裝置
    set(&r, false, true, "off").await;
    to(&r, "auto").await;
    until("存好", async || lib::kv_get(&lib::connect(&p.data.join("library.db")).unwrap(), "player").is_some_and(|v| v["device"] == "auto" && v["exclusive"] == true && v["fine"] == true)).await;
    let file = backup::make(&p.data, p._tmp.path(), backup::Kind::Manual).unwrap();
    set(&r, false, false, "track").await;
    to(&r, "null").await;
    set(&r, true, false, "track").await;
    to(&r, "auto").await;
    backup::prepare(&p.data, &file).unwrap();
    let r = restart(r, &p.data).await;
    let one = look(&r);
    to(&r, "null").await;
    let two = look(&r);
    r.stop().await;
    assert_eq!((one, two), ((json!("auto"), true, true, "album"), (json!("null"), false, true, "off")));
}

/// 重開後停在關掉時的位置：平常關掉、播到一半被強制結束都一樣，而且不能自己出聲。
#[tokio::test]
async fn reopening_stays_at_the_same_second() {
    let p = place();
    wav(&p.root.join("專輯/9.wav"), 90.0, 9, &[("title", "長"), ("artist", "甲"), ("album", "專輯")]);
    let r = Rig::new(&p.data, None).await.unwrap();
    r.post("/api/folders", &json!({"folders": [p.root]}).to_string()).await;
    until("掃描完", async || r.json("/api/library").await["scanning"] == false && r.json("/api/tracks").await.as_array().unwrap().len() == 4).await;
    let (long, one) = (id(&p, "9.wav"), id(&p, "1.wav"));
    r.app.player.play(vec![one, long], 1, false).await.unwrap();
    until("開始", async || r.app.player.state()["track"] == long && r.app.player.position().0 > 0.3).await;
    // 強制結束：資料庫裡已經有的就是下次看到的
    until("播放中也會存", async || lib::connect(&p.data.join("library.db")).unwrap().query_row("SELECT v FROM up_kv WHERE k='resume'", [], |r| r.get::<_, String>(0)).is_ok_and(|v| v.contains(&format!("\"id\":{long}")))).await;
    r.app.player.seek(40.0).await.unwrap();
    until("跳過去", async || r.app.player.position().0 > 40.2).await;
    r.app.player.toggle().await.unwrap();
    until("暫停", async || r.app.player.state()["playing"] == false).await;
    let at = r.app.player.position().0;
    // 沒有按播放就再關一次，也要留著
    let r = restart(restart(r, &p.data).await, &p.data).await;
    tokio::time::sleep(std::time::Duration::from_millis(1500)).await;
    let s = r.app.player.state();
    assert!(s["track"] == long && s["playing"] == false && (r.app.player.position().0 - at).abs() < 0.5, "{at} {s}");
    r.app.player.toggle().await.unwrap();
    until("從那裡接著播", async || r.app.player.state()["playing"] == true && r.app.player.position().0 > at + 0.3).await;
    assert!(r.app.player.position().0 < at + 10.0);
    // 清空之後，下次不能還留著
    r.app.player.clear().await.unwrap();
    let r = restart(r, &p.data).await;
    assert!(r.app.player.queue().0.is_empty() && r.app.player.position().0 == 0.0, "{}", r.app.player.state());
    r.stop().await;
}
