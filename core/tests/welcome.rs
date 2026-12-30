//! 第一次使用的引導，以及第一次掃描途中就能播放。
mod common;
use rondo_core::library as lib;
use rondo_core::player::{Host, Player};
use rondo_core::server::{App, Config};
use rondo_core::shell::Shell;
use rusqlite::Connection;
use serde_json::{json, Value};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::task::JoinHandle;
use tokio::time::sleep;

const WAIT: Duration = Duration::from_secs(20);

struct Rig {
    app: Arc<App>,
    port: u16,
    task: JoinHandle<Result<(), String>>,
}

async fn call(port: u16, method: &str, path: &str, body: &str) -> (u16, Value) {
    let mut s = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
    s.write_all(format!("{method} {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).as_bytes()).await.unwrap();
    let mut all = Vec::new();
    s.read_to_end(&mut all).await.unwrap();
    let all = String::from_utf8_lossy(&all).into_owned();
    let (head, body) = all.split_once("\r\n\r\n").unwrap();
    (head[9..12].parse().unwrap(), serde_json::from_str(body).unwrap_or(Value::Null))
}

impl Rig {
    async fn new(data: &Path) -> Option<Self> {
        let mpv = common::mpv()?;
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let app = App::start(Config { data: data.into(), mpv, null_audio: true, idle_exit: None, web: Arc::new(rondo_core::ext::net::Nowhere), remote_port: 0 }, port).await.unwrap();
        let me = app.clone();
        Some(Self { app, port, task: tokio::spawn(async move { me.run(listener).await }) })
    }

    async fn get(&self, path: &str) -> Value {
        let (code, v) = call(self.port, "GET", path, "").await;
        assert_eq!(code, 200, "{path}");
        v
    }

    async fn post(&self, path: &str, body: &str) -> (u16, Value) {
        call(self.port, "POST", path, body).await
    }

    async fn first(&self) -> bool {
        self.get("/api/welcome").await["first"].as_bool().unwrap()
    }

    async fn stop(self) {
        self.app.quit();
        self.task.await.unwrap().unwrap();
    }
}

async fn until(what: &str, f: impl AsyncFn() -> bool) {
    let end = Instant::now() + WAIT;
    while !f().await {
        assert!(Instant::now() < end, "等不到「{what}」");
        sleep(Duration::from_millis(20)).await;
    }
}

#[tokio::test]
async fn shown_only_before_anything_is_set_up() {
    let tmp = tempfile::tempdir().unwrap();
    let (data, music) = (tmp.path().join("資料"), tmp.path().join("音樂"));
    fs::create_dir(&music).unwrap();
    let Some(r) = Rig::new(&data).await else { return };
    assert_eq!(r.get("/api/welcome").await, json!({"first": true, "pick": false}));
    // 途中先選輸出裝置、或還沒看完就關掉，下次還會看到
    assert_eq!(r.post("/api/do/output", r#"{"device":"auto"}"#).await.0, 200);
    r.stop().await;
    let r = Rig::new(&data).await.unwrap();
    assert!(r.first().await);
    // 加入資料夾之後就不再出現，之後全部移除也一樣
    assert_eq!(r.post("/api/folders", &json!({"folders": [music]}).to_string()).await.0, 200);
    assert!(!r.first().await);
    until("掃描完成", async || r.post("/api/folders", r#"{"folders":[]}"#).await.0 == 200).await;
    assert!(!r.first().await);
    r.stop().await;
    let r = Rig::new(&data).await.unwrap();
    assert!(!r.first().await && r.get("/api/settings").await["folders"] == json!([]));
    r.stop().await;
}

#[tokio::test]
async fn skipping_is_remembered() {
    let tmp = tempfile::tempdir().unwrap();
    let Some(r) = Rig::new(tmp.path()).await else { return };
    for bad in ["{}", r#"{"done":false}"#, "x"] {
        assert_eq!(r.post("/api/welcome", bad).await.0, 400);
    }
    assert!(r.first().await);
    assert_eq!(r.post("/api/welcome", r#"{"done":true}"#).await.0, 200);
    assert!(!r.first().await);
    r.stop().await;
    let r = Rig::new(tmp.path()).await.unwrap();
    assert!(!r.first().await);
    r.stop().await;
}

/// 舊版留下的資料庫沒有 `up_kv`，只要用過就不顯示。
#[test]
fn never_shown_after_an_upgrade() {
    let tmp = tempfile::tempdir().unwrap();
    for (i, (sql, want)) in [
        ("SELECT 1", true),
        (r#"INSERT INTO kv VALUES('folders','["D:\\SONGS"]')"#, false),
        ("INSERT INTO kv VALUES('folders','[]')", false),
        ("INSERT INTO files(path,tags) VALUES('/a.flac','{}')", false),
        ("INSERT INTO tracks(id,path) VALUES(1,'/a.flac')", false),
        ("INSERT INTO likes VALUES('/a.flac',1)", false),
        ("INSERT INTO plays VALUES('/a.flac',1)", false),
    ].into_iter().enumerate() {
        let path = tmp.path().join(format!("{i}.db"));
        let old = lib::open(&path).unwrap();
        old.execute_batch(&format!("DROP TABLE up_kv; PRAGMA user_version=3; {}", if i == 0 { "" } else { sql })).unwrap();
        drop(old);
        let db = lib::open(&path).unwrap();
        assert_eq!(rondo_core::welcome::first(&db).unwrap(), want, "{sql}");
        assert_eq!(db.query_row("PRAGMA user_version", [], |r| r.get::<_, i64>(0)).unwrap(), 3);
    }
}

/// 假的視窗：答案由測試送進來。
struct Fake {
    answers: Mutex<mpsc::Receiver<Option<PathBuf>>>,
    open: Arc<AtomicBool>,
}

impl Shell for Fake {
    fn pick_folder(&self) -> Option<PathBuf> {
        self.open.store(true, Ordering::SeqCst);
        let r = self.answers.lock().unwrap().recv_timeout(WAIT).unwrap();
        self.open.store(false, Ordering::SeqCst);
        r
    }
    fn pick_backup(&self) -> Option<PathBuf> {
        self.pick_folder().map(|p| p.join("備份"))
    }
    fn save_as(&self, _: &str) -> Option<PathBuf> {
        None
    }
    fn reveal(&self, _: &Path) {}
}

#[tokio::test]
async fn one_folder_dialog_at_a_time() {
    let tmp = tempfile::tempdir().unwrap();
    let Some(r) = Rig::new(tmp.path()).await else { return };
    assert_eq!(r.post("/api/folder/pick", "{}").await.0, 404); // 一般瀏覽器沒有對話框
    let ((tx, rx), open) = (mpsc::channel(), Arc::new(AtomicBool::new(false)));
    assert!(r.app.shell.set(Box::new(Fake { answers: Mutex::new(rx), open: open.clone() })).is_ok());
    assert_eq!(r.get("/api/welcome").await["pick"], true);
    tx.send(Some("/音樂 庫".into())).unwrap();
    assert_eq!(r.post("/api/folder/pick", "{}").await, (200, json!({"path": "/音樂 庫"})));
    tx.send(None).unwrap();
    assert_eq!(r.post("/api/folder/pick", "{}").await, (200, json!({"path": null})));

    tx.send(Some("/外接".into())).unwrap();
    assert_eq!(r.post("/api/folder/pick", r#"{"backup":true}"#).await, (200, json!({"path": Path::new("/外接").join("備份")})));

    // 開著的時候不能再開一個，其他功能照常
    let port = r.port;
    let one = tokio::spawn(async move { call(port, "POST", "/api/folder/pick", "{}").await });
    until("對話框開啟", async || open.load(Ordering::SeqCst)).await;
    assert_eq!(r.post("/api/folder/pick", "{}").await.0, 409);
    assert!(r.first().await);
    // 網頁斷線了，視窗還開著，仍然不能再開
    one.abort();
    let _ = one.await;
    assert_eq!(r.post("/api/folder/pick", "{}").await.0, 409);
    tx.send(None).unwrap();
    tx.send(Some("/b".into())).unwrap();
    until("可以再開", async || r.post("/api/folder/pick", "{}").await == (200, json!({"path": "/b"}))).await;
    r.stop().await;
}

// ---------- 第一次掃描 ----------

/// 很多張專輯，標籤各不相同。只叫一次 ffmpeg，其餘用等長的字串換掉標籤，才不會慢。
fn library(root: &Path, albums: usize, each: usize, flat: bool) {
    let base = root.with_file_name("樣本.flac");
    fs::create_dir_all(root).unwrap();
    assert!(Command::new("ffmpeg").args(["-v", "error", "-y", "-f", "lavfi", "-i", "anullsrc=r=8000:cl=mono", "-t", "60", "-metadata", "title=T_000000", "-metadata", "album=A_000000",
        "-metadata", "artist=P_000000", "-metadata", "composer=C_000000", "-metadata", "track=1"]).arg(&base).status().unwrap().success());
    let data = fs::read(&base).unwrap();
    for i in 0..albums * each {
        let (a, n) = (i / each, i % each);
        let mut data = data.clone();
        // 每張專輯後半才出現新的人，只讀到一半就建索引時編號會不同
        for (k, v) in [("T", i), ("A", a), ("P", if n > each / 2 { 100 + a } else { a % 7 }), ("C", (i * 5) % 31)] {
            let old = format!("{k}_000000");
            let at = data.windows(old.len()).position(|w| w == old.as_bytes()).unwrap();
            data[at..at + old.len()].copy_from_slice(format!("{k}_{v:06}").as_bytes());
        }
        let dir = if flat { root.into() } else if a % 5 == 0 { root.join(format!("{a:03}/CD{}", n % 2 + 1)) } else { root.join(format!("{a:03}")) };
        if !dir.exists() {
            fs::create_dir_all(&dir).unwrap();
            let up = if flat { root.to_path_buf() } else { root.join(format!("{a:03}")) };
            image::RgbImage::from_pixel(8, 8, image::Rgb([a as u8 * 3, 90, 200])).save(up.join("cover.png")).unwrap();
        }
        fs::write(dir.join(format!("{i:04}.flac")), data).unwrap();
    }
}

fn dump(db: &Connection, sql: &str) -> Vec<Value> {
    lib::rows(db, sql, vec![]).unwrap()
}

const TABLES: [&str; 6] = ["SELECT * FROM files ORDER BY id", "SELECT * FROM tracks ORDER BY id", "SELECT * FROM albums ORDER BY id", "SELECT * FROM people ORDER BY id",
    "SELECT * FROM credits ORDER BY track_id,pos", "SELECT * FROM album_artists ORDER BY album_id,pos"];

fn scan(data: &Path, root: &Path, progress: lib::Progress) -> lib::Summary {
    fs::create_dir_all(data.join("covers")).unwrap();
    lib::scan(&data.join("library.db"), &data.join("covers"), &[root.to_str().unwrap().into()], progress, Some(2)).unwrap()
}

/// 用同一批 tag 從空的索引一次建完，當作「途中沒有先建」的結果。
fn at_once(from: &Path, to: &Path, root: &Path) {
    fs::create_dir_all(to).unwrap();
    fs::copy(from.join("library.db"), to.join("library.db")).unwrap();
    lib::open(&to.join("library.db")).unwrap().execute_batch("DELETE FROM tracks; DELETE FROM albums; DELETE FROM people; DELETE FROM credits; DELETE FROM album_artists;").unwrap();
    let ready = AtomicBool::new(false);
    assert_eq!(scan(to, root, &|s, _, _| { ready.fetch_or(s == lib::READY, Ordering::SeqCst); }).added, 0);
    assert!(!ready.load(Ordering::SeqCst), "不是第一次掃描");
}

#[test]
fn songs_appear_early_and_the_result_is_the_same() {
    if !common::has_ffmpeg() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let (root, a, b) = (tmp.path().join("音樂"), tmp.path().join("a"), tmp.path().join("b"));
    library(&root, 30, 8, false);
    let seen = Mutex::new(Vec::new());
    let s = scan(&a, &root, &|stage, done, total| {
        if stage != lib::READY {
            return;
        }
        // 掃描的執行緒停在這裡，看到的就是途中的內容
        let db = lib::connect(&a.join("library.db")).unwrap();
        let ids = lib::ids(&db, "SELECT id FROM tracks ORDER BY id", vec![]).unwrap();
        assert_eq!((ids.len(), total), (done, 240));
        assert!(dump(&db, "SELECT n FROM albums WHERE n>0").iter().all(|x| x["n"] == 8), "只有半張的專輯");
        // 途中先出現的專輯已經有封面；最後一次通知在整理封面之前
        assert!(done == total || dump(&db, "SELECT 1 FROM albums WHERE cover IS NULL").is_empty());
        // 給畫面與佇列用的編號
        seen.lock().unwrap().push((done, dump(&db, "SELECT id,path FROM tracks ORDER BY id"), dump(&db, "SELECT id,key FROM albums UNION ALL SELECT id,key FROM people")));
    });
    assert_eq!(s, lib::Summary { added: 240, total: 240, covers: s.covers, redone: true, ..Default::default() });
    let seen = seen.into_inner().unwrap();
    assert_eq!(seen.iter().map(|x| x.0).collect::<Vec<_>>(), [56, 224, 240]);
    at_once(&a, &b, &root);
    let (x, y) = (lib::connect(&a.join("library.db")).unwrap(), lib::connect(&b.join("library.db")).unwrap());
    for sql in TABLES {
        assert_eq!(dump(&x, sql), dump(&y, sql), "{sql}");
    }
    // 途中給出去的編號到最後都沒有換人
    let (tracks, keys) = (dump(&x, "SELECT id,path FROM tracks ORDER BY id"), dump(&x, "SELECT id,key FROM albums UNION ALL SELECT id,key FROM people"));
    assert!(seen.iter().all(|(_, t, k)| t.iter().all(|t| tracks.contains(t)) && k.iter().all(|k| keys.contains(k))));
    // 之後再加歌就照平常的方式
    fs::copy(root.with_file_name("樣本.flac"), root.join("new.flac")).unwrap();
    assert_eq!(scan(&a, &root, &|s, _, _| assert_ne!(s, lib::READY)).added, 1);
}

/// 全部放在同一個資料夾：等不到專輯讀完，仍要先能播，內容也要相同。
#[test]
fn one_big_folder_also_appears_early() {
    if !common::has_ffmpeg() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let (root, a, b) = (tmp.path().join("音樂"), tmp.path().join("a"), tmp.path().join("b"));
    library(&root, 30, 8, true);
    let seen = Mutex::new(Vec::new());
    scan(&a, &root, &|s, done, _| if s == lib::READY { seen.lock().unwrap().push(done) });
    assert_eq!(seen.into_inner().unwrap(), [200, 240]);
    at_once(&a, &b, &root);
    for s in rondo_core::compare::compare(&a, &b).unwrap() {
        assert!(s.diffs.is_empty() && s.counts.0 > 0, "{} {:?}", s.name, s.diffs);
    }
    let (x, y) = (lib::connect(&a.join("library.db")).unwrap(), lib::connect(&b.join("library.db")).unwrap());
    for sql in &TABLES[..3] {
        assert_eq!(dump(&x, sql), dump(&y, sql), "{sql}");
    }
}

struct Songs(PathBuf);

impl Host for Songs {
    fn lookup(&self, id: i64) -> Result<(String, String), String> {
        lib::open(&self.0)?.query_row("SELECT path,ext FROM tracks WHERE id=?", [id], |r| Ok((r.get(0)?, r.get(1)?))).map_err(|e| e.to_string())
    }
    fn changed(&self, _: bool) {}
    fn played(&self, _: i64) {}
}

/// 掃描停在第一次能播的地方時開始播；之後索引重建好幾次，聲音與佇列都不受影響。
#[tokio::test]
async fn playing_survives_the_rest_of_the_scan() {
    let Some(mpv) = common::mpv() else { return };
    let tmp = tempfile::tempdir().unwrap();
    let (root, data) = (tmp.path().join("音樂"), tmp.path().join("a"));
    library(&root, 30, 8, false);
    let ((ready, wait), (go, hold)) = (mpsc::channel(), mpsc::channel::<()>());
    let work = {
        let (hold, root, data) = (Mutex::new(hold), root.clone(), data.clone());
        std::thread::spawn(move || scan(&data, &root, &|stage, done, _| if stage == lib::READY {
            let _ = ready.send(done);
            let _ = hold.lock().unwrap().recv_timeout(WAIT);
        }))
    };
    let (done, wait) = tokio::task::spawn_blocking(move || (wait.recv_timeout(WAIT).unwrap(), wait)).await.unwrap();
    assert!(!work.is_finished() && done == 56);
    let p = Player::new(mpv, Arc::new(Songs(data.join("library.db"))), None, true);
    p.start().await.unwrap();
    let db = lib::connect(&data.join("library.db")).unwrap();
    let ids = lib::track_ids(&db, "all").unwrap();
    assert_eq!(ids.len(), 56);
    let before = dump(&db, "SELECT id,path FROM tracks ORDER BY id");
    p.play(ids.clone(), 30, false).await.unwrap();
    until("開始播放", async || p.state()["pos"].as_f64() > Some(0.2)).await;
    drop(go); // 之後不再停
    drop(wait);
    tokio::task::spawn_blocking(move || work.join().unwrap()).await.unwrap();
    let alive = lib::track_ids(&db, "all").unwrap();
    p.prune(|id| alive.contains(&id)).await.unwrap();
    assert_eq!(p.queue(), (ids.clone(), 30));
    let at = p.state()["pos"].as_f64();
    assert!(p.playing() && alive.len() == 240);
    until("繼續播放", async || p.state()["pos"].as_f64() > at.map(|x| x + 0.3)).await;
    assert_eq!(dump(&db, "SELECT id,path FROM tracks ORDER BY id")[..56], before);
    // 接下來的歌也還找得到
    p.next().await.unwrap();
    until("下一首", async || p.state()["index"] == 31 && p.state()["pos"].as_f64() > Some(0.1)).await;
    p.stop().await;
}

/// 測試中途失敗時放掉讀管道的執行緒，不然收尾會一直等它，看不到失敗的原因。
#[cfg(unix)]
struct Free(std::path::PathBuf);
#[cfg(unix)]
impl Drop for Free {
    fn drop(&mut self) {
        let open = fs::OpenOptions::new().read(true).write(true).open(&self.0); // 兩種都要才不會等另一端
        let _ = fs::remove_file(&self.0);
        drop(open);
    }
}

/// 整個伺服器一起：掃描卡在一個讀不完的檔案（具名管道）時，首頁、篩選、播放都已經能用。
#[cfg(unix)]
#[tokio::test]
async fn library_is_usable_while_scanning() {
    let tmp = tempfile::tempdir().unwrap();
    let (root, last, data) = (tmp.path().join("音樂"), tmp.path().join("最後"), tmp.path().join("資料"));
    let Some(r) = Rig::new(&data).await else { return };
    library(&root, 8, 8, false);
    fs::create_dir(&last).unwrap();
    let pipe = last.join("0.flac");
    assert!(Command::new("mkfifo").arg(&pipe).status().unwrap().success());
    let _free = Free(pipe.clone());
    // 掃描前先看過，空的結果不能留到掃描途中
    assert_eq!(r.get("/api/browse/albums").await, json!([]));
    assert_eq!(r.post("/api/folders", &json!({"folders": [root, last]}).to_string()).await.0, 200);
    until("先出現的歌", async || r.get("/api/ids?kind=all").await.as_array().unwrap().len() == 56).await;
    // 歌先看得到，音質與曲風等整理好的通知才有
    until("專輯與音質", async || { let l = r.get("/api/browse/albums").await; l.as_array().unwrap().len() == 7 && l[0]["q"] == 1 }).await;
    assert_eq!(r.get("/api/home").await["added"].as_array().unwrap().len(), 7);
    assert_eq!(r.post("/api/do/play", r#"{"kind":"all"}"#).await.0, 200);
    until("開始播放", async || r.app.player.state()["pos"].as_f64() > Some(0.2)).await;
    let queue = r.app.player.queue();
    assert_eq!(queue.0.len(), 56);
    assert_eq!(r.post("/api/folders", r#"{"folders":[]}"#).await.0, 409); // 還在掃描
    // 這時候匯入，還沒掃描到的歌會當成找不到，最愛與次數就漏掉了
    let list = r#"{"files":[{"name":"a.csv","data":"dGl0bGU7YXJ0aXN0O2FsYnVtCmE7YjtjCg=="}]}"#;
    let (code, v) = r.post("/api/pl/import", list).await;
    assert!(code == 409 && v["error"].as_str().unwrap().contains("掃描"), "{code} {v}");
    // 放行：換成真的檔案，再讓管道結束
    let to = root.with_file_name("樣本.flac");
    tokio::task::spawn_blocking(move || {
        let w = fs::OpenOptions::new().write(true).open(&pipe).unwrap();
        // 一次換好：中間要是有檔案不存在的瞬間，掃描會當作讀不到，留到下次
        let new = pipe.with_extension("tmp");
        fs::copy(to, &new).unwrap();
        fs::rename(new, &pipe).unwrap();
        drop(w);
    }).await.unwrap();
    until("掃描完成", async || r.get("/api/browse/albums").await.as_array().unwrap().len() == 9).await;
    sleep(Duration::from_millis(300)).await;
    until("可以匯入", async || r.post("/api/pl/import", list).await.0 == 200).await;
    assert!(r.app.player.playing() && r.app.player.queue() == queue);
    r.stop().await;
}

/// 掃到一半關掉的，下次自己接著掃；一直掃不完就不再自己試。
#[tokio::test]
async fn an_interrupted_scan_goes_on_next_time() {
    let tmp = tempfile::tempdir().unwrap();
    let (data, music) = (tmp.path().join("資料"), tmp.path().join("音樂"));
    if common::mpv().is_none() {
        return;
    }
    common::make(&music.join("a.flac"), 0.2, 440, &[]);
    fs::create_dir(&data).unwrap();
    let set = |n: i64| {
        let db = lib::open(&data.join("library.db")).unwrap();
        lib::kv_set(&db, "folders", &json!([music])).unwrap();
        rondo_core::update::up_set(&db, "scan", &json!(n)).unwrap();
    };
    set(3);
    let r = Rig::new(&data).await.unwrap();
    sleep(Duration::from_millis(500)).await;
    assert_eq!(r.get("/api/settings").await["tracks"], 0);
    r.stop().await;
    set(1);
    let r = Rig::new(&data).await.unwrap();
    until("接著掃完", async || r.get("/api/settings").await["tracks"] == 1 && !r.app.scanning()).await;
    r.stop().await;
    let db = lib::open(&data.join("library.db")).unwrap();
    assert!(rondo_core::update::up_get(&db, "scan").is_none_or(|v| v.is_null()));
}

// ---------- 開啟檔案位置 ----------

/// 假的檔案總管：只記下要指出什麼。
struct Shown(Arc<Mutex<Vec<PathBuf>>>);

impl Shell for Shown {
    fn pick_folder(&self) -> Option<PathBuf> {
        None
    }
    fn save_as(&self, _: &str) -> Option<PathBuf> {
        None
    }
    fn reveal(&self, path: &Path) {
        self.0.lock().unwrap().push(path.into());
    }
}

#[tokio::test]
async fn shows_where_songs_and_albums_are() {
    let tmp = tempfile::tempdir().unwrap();
    let music = tmp.path().join("音樂 庫");
    library(&music, 2, 4, false); // 000 分成 CD1、CD2，001 在同一個資料夾
    let Some(r) = Rig::new(&tmp.path().join("資料")).await else { return };
    assert_eq!(r.post("/api/folders", &json!({"folders": [music]}).to_string()).await.0, 200);
    until("掃描完成", async || !r.get("/api/library").await["scanning"].as_bool().unwrap() && r.get("/api/albums").await.as_array().is_some_and(|a| a.len() == 2)).await;
    let ask = async |k: &str, id: i64| r.post("/api/reveal", &json!({k: id}).to_string()).await;
    let db = Connection::open(tmp.path().join("資料/library.db")).unwrap();
    let albums: Vec<(i64, i64, String)> = db.prepare("SELECT album_id,id,path FROM tracks ORDER BY path").unwrap().query_map([], |x| Ok((x.get(0)?, x.get(1)?, x.get(2)?))).unwrap().map(|x| x.unwrap()).collect();
    let (split, flat) = (albums.first().unwrap().0, albums.last().unwrap().0);

    assert_eq!(ask("track", albums[0].1).await.0, 404, "一般瀏覽器沒有檔案總管");
    let seen = Arc::new(Mutex::new(Vec::new()));
    assert!(r.app.shell.set(Box::new(Shown(seen.clone()))).is_ok());
    let take = || std::mem::take(&mut *seen.lock().unwrap());

    let done = (200, json!({"opened": true, "short": false}));
    assert_eq!(ask("track", albums[2].1).await, done);
    assert_eq!(take(), [PathBuf::from(&albums[2].2)]);
    assert_eq!(ask("album", split).await, done);
    assert_eq!(take(), [music.join("000/CD1")]);
    assert_eq!(ask("album", flat).await, done);
    let one = take();
    assert_eq!(one[0].parent(), Some(music.join("001").as_path()));

    // 只收編號，不收路徑
    for bad in [r#"{}"#, r#"{"track":"/etc/passwd"}"#, r#"{"path":"/etc"}"#, r#"{"album":null}"#, "x"] {
        assert_eq!(r.post("/api/reveal", bad).await.0, 400, "{bad}");
    }
    assert_eq!(ask("track", 999_999).await.0, 404);

    // 少了一首時專輯照開；那一首說明原因
    fs::remove_file(&one[0]).unwrap();
    let gone = albums.iter().find(|a| Path::new(&a.2) == one[0]).unwrap().1;
    let (code, why) = ask("track", gone).await;
    assert!(code == 404 && why["error"].as_str().unwrap().starts_with("檔案已經不在這裡："), "{why}");
    assert!(take().is_empty());
    assert_eq!(ask("album", flat).await, done);
    assert_ne!(take(), one);

    // 整個音樂資料夾不見（拔掉硬碟、網路磁碟離線）
    fs::rename(&music, tmp.path().join("搬走")).unwrap();
    let (code, why) = ask("album", split).await;
    assert!(code == 404 && why["error"].as_str().unwrap().contains("沒有連上"), "{why}");
    assert!(take().is_empty());
    r.stop().await;
}
