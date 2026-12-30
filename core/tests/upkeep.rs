//! 音樂庫自己跟上硬碟，以及更正、版本、備份與還原的整條路：真的伺服器、真的資料夾監看。
mod common;
#[path = "common/server.rs"]
mod server;
use common::wav;
use rondo_core::library as lib;
use rondo_core::server::Config;
use serde_json::{json, Value};
use server::{until, within, Rig};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};
use tokio::time::sleep;

struct Place {
    tmp: tempfile::TempDir,
    data: PathBuf,
    root: PathBuf,
}

fn place() -> Place {
    let tmp = tempfile::Builder::new().prefix("音樂 庫").tempdir().unwrap();
    let (data, root) = (tmp.path().join("資料"), tmp.path().join("音樂"));
    fs::create_dir(&root).unwrap();
    Place { tmp, data, root }
}

fn album(root: &Path, dir: &str, title: &str, artist: &str, n: usize) {
    for i in 1..=n {
        wav(&root.join(dir).join(format!("{i:02}.wav")), 1.0 + i as f64 / 10.0, title.len() as u8 + i as u8, &[("title", &format!("{}{i}", title.split('（').next().unwrap())), ("artist", artist), ("album", title), ("track", &i.to_string())]);
    }
}

/// 設定音樂資料夾並等第一次掃描完成。
async fn begin(p: &Place) -> Option<Rig> {
    let r = Rig::new(&p.data, None).await?;
    let (code, v) = r.post("/api/folders", &json!({"folders": [p.root]}).to_string()).await;
    assert_eq!(code, 200, "{v}");
    until("第一次掃描", async || r.json("/api/library").await["scanning"] == false).await;
    Some(r)
}

async fn titles(r: &Rig) -> Vec<String> {
    let mut v: Vec<String> = r.json("/api/browse/albums").await.as_array().unwrap().iter().map(|a| a["title"].as_str().unwrap().into()).collect();
    v.sort();
    v
}

async fn find(r: &Rig, title: &str) -> Value {
    r.json("/api/browse/albums").await.as_array().unwrap().iter().find(|a| a["title"] == title).cloned().unwrap_or(Value::Null)
}

async fn post(r: &Rig, path: &str, v: Value) -> Value {
    let (code, out) = r.post(path, &v.to_string()).await;
    assert_eq!(code, 200, "{path} {out}");
    out
}

#[tokio::test]
async fn new_moved_and_missing_files_are_followed() {
    let p = place();
    album(&p.root, "舊", "原有的", "甲", 3);
    let Some(r) = begin(&p).await else { return };
    let old = find(&r, "原有的").await["id"].clone();
    let song = r.json(&format!("/api/albums/{old}")).await["tracks"][0]["id"].clone();
    post(&r, "/api/do/like", json!({"id": song, "on": true})).await;

    let t = Instant::now();
    album(&p.root, "新的 專輯", "剛買的", "乙", 12);
    until("新專輯出現", async || titles(&r).await == ["剛買的", "原有的"]).await;
    assert!(t.elapsed() < Duration::from_secs(10), "{:?}", t.elapsed());

    // 改名：編號、最愛都要在
    common::mv(&p.root.join("舊"), &p.root.join("換了名字"));
    let db = p.data.join("library.db");
    let there = |dir: &'static str| { let db = db.clone(); async move || { lib::open(&db).unwrap().query_row("SELECT COUNT(*) FROM likes WHERE path LIKE ?", [format!("%{dir}%")], |r| r.get::<_, i64>(0)).unwrap() == 1 } };
    until("最愛跟著搬", there("換了名字")).await;
    assert_eq!(find(&r, "原有的").await["id"], old);

    // 整個資料夾不見：什麼都不能少；回來後照常
    let away = p.tmp.path().join("拔掉");
    common::mv(&p.root, &away);
    // Windows 不會通知根目錄自己被移走，靠每 30 秒看一次
    within(45, "標成離線", async || !r.json("/api/library").await["away"].as_array().unwrap().is_empty()).await;
    sleep(Duration::from_secs(3)).await;
    assert_eq!(titles(&r).await.len(), 2);
    common::mv(&away, &p.root);
    until("回來了", async || r.json("/api/library").await["away"].as_array().unwrap().is_empty()).await;

    // 全部刪光也先留著，確認後才拿掉
    fs::remove_dir_all(p.root.join("換了名字")).unwrap();
    fs::remove_dir_all(p.root.join("新的 專輯")).unwrap();
    until("等確認", async || r.json("/api/library").await["held"] == 15).await;
    assert_eq!(titles(&r).await.len(), 2);
    post(&r, "/api/scan", json!({"remove": true})).await;
    until("確認後拿掉", async || titles(&r).await.is_empty()).await;
    until("不再等確認", async || r.json("/api/library").await["held"] == 0).await;
    r.stop().await;
}

/// 最上層有一個檔案暫時打不開：放開的時候沒有通知，要自己再看幾次，不能等到隔天。
#[cfg(unix)]
#[tokio::test]
async fn a_busy_file_at_the_top_is_tried_again() {
    let p = place();
    album(&p.root, "舊", "原有的", "甲", 1);
    let real = p.tmp.path().join("還在下載.wav");
    let busy = std::os::unix::net::UnixListener::bind(&real).unwrap();
    std::os::unix::fs::symlink(&real, p.root.join("全.wav")).unwrap();
    fs::write(p.root.join("全.cue"), "TITLE \"歌集\"\r\nFILE \"全.wav\" WAVE\r\n  TRACK 01 AUDIO\r\n    TITLE \"一\"\r\n    INDEX 01 00:00:00\r\n  TRACK 02 AUDIO\r\n    TITLE \"二\"\r\n    INDEX 01 00:02:00\r\n").unwrap();
    let Some(r) = begin(&p).await else { return };
    // 十五秒後再看的那一次也還打不開
    sleep(Duration::from_secs(20)).await;
    assert_eq!(titles(&r).await, ["原有的"]);
    drop(busy);
    fs::remove_file(&real).unwrap();
    wav(&real, 4.0, 1, &[]);
    within(70, "放開之後分成歌", async || titles(&r).await.contains(&"歌集".to_string())).await;
    r.stop().await;
}

#[tokio::test]
async fn edits_and_editions_through_the_api() {
    let p = place();
    album(&p.root, "a", "星の歌", "甲", 3);
    album(&p.root, "b", "星の歌（初回限定盤）", "甲", 3);
    album(&p.root, "c", "別の歌", "乙", 2);
    let Some(r) = begin(&p).await else { return };
    // 同一張的兩個版本自動歸在一起，只列一張
    let (a, c) = (find(&r, "星の歌").await["id"].clone(), find(&r, "別の歌").await["id"].clone());
    assert_eq!((titles(&r).await.len(), &find(&r, "星の歌").await["editions"]), (2, &json!(2)));

    // 合併、選主要版本、拆開
    post(&r, "/api/editions", json!({"do": "merge", "ids": [a, c]})).await;
    assert_eq!(titles(&r).await.len(), 1);
    post(&r, "/api/editions", json!({"do": "main", "ids": [c]})).await;
    let v = r.json(&format!("/api/editions/{c}")).await;
    assert_eq!((v["by"].as_str(), v["list"][0]["id"].clone(), v["list"].as_array().unwrap().len()), (Some("user"), c.clone(), 3));
    assert_eq!(titles(&r).await, ["別の歌"]);
    post(&r, "/api/editions", json!({"do": "split", "ids": [c]})).await;
    assert_eq!(titles(&r).await, ["別の歌", "星の歌"]);

    // 更正專輯、批次改歌、還原
    post(&r, "/api/edit", json!({"kind": "album", "ids": [c], "set": {"title": "改過的歌", "genre": "Anime", "year": 1999}})).await;
    let x = find(&r, "改過的歌").await;
    assert_eq!((&x["id"], &x["year"], &x["genre"]), (&c, &json!(1999), &json!(["Anime"])));
    let song = r.json(&format!("/api/albums/{c}")).await["tracks"][0]["id"].clone();
    post(&r, "/api/edit", json!({"kind": "track", "ids": [song], "set": {"title": "新曲名", "artist": [{"name": "丙", "char": "角色"}]}})).await;
    let v = r.json(&format!("/api/edit/track/{song}")).await;
    assert!(v["fields"].as_array().unwrap().iter().any(|f| f["field"] == "title" && f["value"] == "新曲名" && f["original"] == "別の歌1" && f["edited"] == true), "{v}");
    assert_eq!(r.json("/api/edit").await.as_array().unwrap().len(), 5);
    let person = |v: Value, n: &str| v.as_array().unwrap().iter().find(|p| p["name"] == n).map(|p| p["id"].clone()).unwrap_or_default();
    let (ka, hei) = { let v = r.json("/api/browse/people").await; (person(v.clone(), "甲"), person(v, "丙")) };
    post(&r, "/api/edit", json!({"kind": "person", "ids": [hei], "set": {"merge": ka}})).await;
    assert_eq!(person(r.json("/api/browse/people").await, "丙"), Value::Null);
    post(&r, "/api/edit", json!({"kind": "person", "ids": [hei], "set": {"merge": null}})).await;
    assert_eq!(person(r.json("/api/browse/people").await, "丙"), hei);

    // 自己換的封面
    let mut png = Vec::new();
    image::RgbImage::from_pixel(600, 600, image::Rgb([200, 20, 20])).write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png).unwrap();
    let hash = post(&r, "/api/edit/cover", json!({"data": base64(&png)})).await["cover"].clone();
    post(&r, "/api/edit", json!({"kind": "album", "ids": [c], "set": {"cover": hash}})).await;
    assert_eq!(find(&r, "改過的歌").await["cover"], hash);

    // 重新掃描後都還在；還原後回到 tag 的內容
    post(&r, "/api/scan", json!({})).await;
    until("掃描完", async || r.json("/api/library").await["scanning"] == false).await;
    let x = find(&r, "改過的歌").await;
    assert_eq!((&x["id"], &x["cover"]), (&c, &hash));
    post(&r, "/api/edit", json!({"kind": "album", "ids": [c], "set": {"title": null, "genre": null, "year": null, "cover": null}})).await;
    let x = find(&r, "別の歌").await;
    assert_eq!((&x["id"], &x["cover"]), (&c, &Value::Null));

    // 亂填的都要拒絕
    for (path, v) in [("/api/edit", json!({"kind": "album", "ids": [c], "set": {"path": "x"}})), ("/api/edit", json!({"kind": "x", "ids": [1], "set": {"title": "x"}})), ("/api/edit", json!({"kind": "album", "ids": [999999], "set": {"title": "x"}})),
        ("/api/edit", json!({"ids": [1]})), ("/api/edit/cover", json!({"data": "AAAA"})), ("/api/editions", json!({"do": "merge", "ids": [c]})), ("/api/backup", json!({"dir": "相對"})), ("/api/backup/restore", json!({"path": p.root.join("c/01.wav")}))] {
        assert_eq!(r.post(path, &v.to_string()).await.0, 400, "{path} {v}");
    }
    r.stop().await;
}

fn base64(data: &[u8]) -> String {
    const T: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    data.chunks(3).map(|c| {
        let n = (c[0] as u32) << 16 | (*c.get(1).unwrap_or(&0) as u32) << 8 | *c.get(2).unwrap_or(&0) as u32;
        (0..4).map(|i| if i <= c.len() { T[(n >> (18 - 6 * i)) as usize & 63] as char } else { '=' }).collect::<String>()
    }).collect()
}

/// 備份、改動、還原，像平常那樣重新啟動：資料回到備份當時，記憶體裡的舊狀態不會寫回去，撤銷過的手機不會復活。
#[tokio::test]
async fn restore_goes_back_and_keeps_revoked_phones_out() {
    let p = place();
    album(&p.root, "a", "一", "甲", 3);
    let Some(r) = begin(&p).await else { return };
    let id = find(&r, "一").await["id"].clone();
    let song = r.json(&format!("/api/albums/{id}")).await["tracks"][0]["id"].clone();
    post(&r, "/api/do/like", json!({"id": song, "on": true})).await;
    post(&r, "/api/edit", json!({"kind": "album", "ids": [id], "set": {"title": "備份時的名稱"}})).await;
    let db = p.data.join("library.db");
    lib::kv_set(&lib::open(&db).unwrap(), "remote", &json!({"on": false, "phones": [{"id": 7, "name": "舊手機", "hash": "x"}]})).unwrap();
    let out = p.tmp.path().join("外接 硬碟");
    fs::create_dir(&out).unwrap();
    let file = post(&r, "/api/backup", json!({"dir": out})).await["path"].clone();
    let list = r.json("/api/backup").await;
    assert_eq!((&list["dir"], &list["list"][0]["path"]), (&json!(out), &file));
    assert_eq!(post(&r, "/api/backup/check", json!({"path": file})).await["detail"]["likes"], 1);

    // 備份之後：撤銷手機、拿掉最愛、改名、播放中
    lib::kv_set(&lib::open(&db).unwrap(), "remote", &json!({"on": false, "phones": []})).unwrap();
    post(&r, "/api/do/like", json!({"id": song, "on": false})).await;
    post(&r, "/api/edit", json!({"kind": "album", "ids": [id], "set": {"title": "之後的名稱"}})).await;
    post(&r, "/api/do/play", json!({"album": id})).await;
    post(&r, "/api/backup/restore", json!({"path": file})).await;
    let (app, task) = (r.app, r.task);
    task.await.unwrap().unwrap();
    assert!(app.restarting());
    drop(app);

    let r = Rig::new(&p.data, None).await.unwrap();
    assert_eq!(titles(&r).await, ["備份時的名稱"]);
    let v = r.json(&format!("/api/albums/{id}")).await;
    assert!(v["tracks"].as_array().unwrap().iter().any(|t| t["id"] == song && t["liked"] == 1), "{v}");
    assert_eq!(lib::kv_get(&lib::open(&db).unwrap(), "remote").unwrap()["phones"], json!([]));
    assert!(r.json("/api/backup").await["list"].as_array().unwrap().iter().any(|b| b["kind"] == "before"));
    r.stop().await;
}

/// 平常執行的方式：還原後自己在同一個網址重新開始，換檔時沒有人還開著資料庫。
#[test]
fn restore_restarts_on_the_same_address() {
    let p = place();
    let Some(mpv) = common::mpv() else { return };
    fs::create_dir_all(&p.data).unwrap();
    let db = p.data.join("library.db");
    lib::open(&db).unwrap().execute_batch("INSERT INTO files VALUES(1,'/a.flac',1,1,'{}',1); INSERT INTO likes VALUES('/a.flac',5);").unwrap();
    let file = rondo_core::backup::make(&p.data, p.tmp.path(), rondo_core::backup::Kind::Manual).unwrap();
    lib::open(&db).unwrap().execute_batch("DELETE FROM likes").unwrap();
    let c = Config { data: p.data.clone(), mpv, null_audio: true, idle_exit: None, web: std::sync::Arc::new(rondo_core::ext::net::Nowhere), remote_port: 0 };
    let (tx, rx) = std::sync::mpsc::channel();
    let t = std::thread::spawn(move || rondo_core::server::serve(c, &[0], |app, port| tx.send((std::sync::Arc::downgrade(app), port)).unwrap()));
    let next = || rx.recv_timeout(Duration::from_secs(30)).unwrap();
    let (first, port) = next();
    let body = json!({"path": file}).to_string();
    let mut s = std::net::TcpStream::connect(("127.0.0.1", port)).unwrap();
    // 一條一直開著的連線，不能擋住重新啟動
    let _open = std::net::TcpStream::connect(("127.0.0.1", port)).unwrap();
    std::io::Write::write_all(&mut s, format!("POST /api/backup/restore HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}", body.len()).as_bytes()).unwrap();
    let (second, again) = next();
    assert_eq!(port, again);
    assert!(first.upgrade().is_none());
    let n: i64 = lib::open(&db).unwrap().query_row("SELECT COUNT(*) FROM likes", [], |r| r.get(0)).unwrap();
    assert_eq!(n, 1);
    second.upgrade().unwrap().quit();
    t.join().unwrap().unwrap();
}

/// 第二個位置不在時看得到原因，原本的備份照做；回來後補上。
#[tokio::test]
async fn second_backup_place_reports_and_recovers() {
    let p = place();
    album(&p.root, "星", "星の歌", "東山奈央", 1);
    let Some(r) = begin(&p).await else { return };
    let dir = p.tmp.path().join("第二 位置");
    fs::create_dir(&dir).unwrap();
    post(&r, "/api/backup/second", json!({"dir": dir})).await;
    // 寫到一半的是 `.tmp`，核對過才改名；還在寫就刪資料夾，Windows 會說檔案使用中
    let ours = || fs::read_dir(&dir).map(|d| d.filter(|x| x.as_ref().unwrap().path().extension().is_some_and(|e| e == "rondo-backup")).count()).unwrap_or(0);
    until("放一份過去", async || ours() == 1).await;
    assert_eq!(r.json("/api/backup").await["trouble"], json!([null, null]));
    let made = post(&r, "/api/export", json!({"dir": p.tmp.path()})).await;
    assert!(Path::new(made["path"].as_str().unwrap()).join("rondo.json").is_file());
    fs::remove_dir_all(&dir).unwrap();
    r.app.recheck_backup();
    until("看得到失敗", async || r.json("/api/backup").await["trouble"][1].is_string()).await;
    assert_eq!(r.json("/api/backup").await["list"].as_array().unwrap().len(), 1);
    fs::create_dir(&dir).unwrap();
    r.app.recheck_backup();
    until("補上", async || ours() == 1).await;
    until("沒事了", async || r.json("/api/backup").await["trouble"] == json!([null, null])).await;
    r.stop().await;
}
