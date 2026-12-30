//! 問題報告：看到的就是存下來的；檔案路徑、名稱、位址、權杖都不能出現。
mod common;
use common::make;
use rondo_core::library as lib;
use rondo_core::server::{App, Config};
use rondo_core::shell::Shell;
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::task::JoinHandle;

struct Rig {
    app: Arc<App>,
    port: u16,
    task: JoinHandle<Result<(), String>>,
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

    async fn ask(&self, port: u16, method: &str, path: &str, body: &str) -> (u16, Value) {
        let mut s = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
        s.write_all(format!("{method} {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).as_bytes()).await.unwrap();
        let mut all = String::new();
        s.read_to_string(&mut all).await.unwrap();
        let (head, body) = all.split_once("\r\n\r\n").unwrap();
        (head[9..12].parse().unwrap(), serde_json::from_str(body).unwrap_or(Value::Null))
    }

    async fn get(&self, path: &str) -> (u16, Value) {
        self.ask(self.port, "GET", path, "").await
    }

    async fn post(&self, path: &str, body: Value) -> (u16, Value) {
        self.ask(self.port, "POST", path, &body.to_string()).await
    }

    async fn report(&self) -> (Value, String) {
        let (code, v) = self.get("/api/report").await;
        assert_eq!(code, 200, "{v}");
        (v["id"].clone(), v["text"].as_str().unwrap().to_string())
    }

    async fn stop(self) {
        self.app.quit();
        self.task.await.unwrap().unwrap();
    }
}

/// 資料夾裡的每個檔案與內容；資料庫除外，剛啟動時設定還會寫進去。
fn files(dir: &Path) -> BTreeMap<PathBuf, (u64, SystemTime)> {
    let mut out = BTreeMap::new();
    for e in std::fs::read_dir(dir).unwrap().flatten() {
        let p = e.path();
        if p.to_string_lossy().contains(".db") {
            continue;
        }
        let m = std::fs::metadata(&p).unwrap();
        if m.is_dir() {
            out.insert(p.clone(), (0, SystemTime::UNIX_EPOCH));
            out.extend(files(&p));
        } else {
            out.insert(p, (m.len(), m.modified().unwrap()));
        }
    }
    out
}

/// 記錄檔裡可能出現的各種內容；每一個都不能留在報告裡。
const SECRETS: &[&str] = &["SECRETUSER", "SECRETNAS", "SECRETSHARE", "秘密の歌詞", "ひみつのうた", "SECRET-PC", "192.168.77.88", "203.0.113.9", "fe80::dead:beef", "2001:db8::77", "SECRETQUERY", "SECRETLIST", "SECRETDEVICE", "SECRETPHONE",
    "9f86d081884c7d659a2feaa0c55ad015", "a3f1b2c4d5e6f7089", "XK7M2345", "K7QP-9RTW", "SECRETHOME", "0912345678", "secret@example.com", "%E7%A7%98%E5%AF%86", "SECRETENC", "SECRETTAIL"];

const LOG: &str = "\
1766500001 掃描失敗：C:\\Users\\SECRETUSER\\Music\\ひみつのうた.flac: 存取被拒。 (os error 5)
1766500002 已備份舊的音樂庫：\\\\SECRETNAS\\SECRETSHARE\\library-0.db
1766500003 外部資料 album：回應不能用：HTTP 418 https://example.com/search?q=SECRETQUERY&token=9f86d081884c7d659a2feaa0c55ad015
1766500004 寫入資料庫失敗：UNIQUE constraint failed: 秘密の歌詞
1766500005 SECRET-PC 的 SECRETUSER 從 192.168.77.88 與 [fe80::dead:beef]:7475 連線，配對碼 XK7M2345 K7QP-9RTW
1766500006 播放清單「SECRETLIST」已匯入，來源 2001:db8::77、203.0.113.9，手機 SECRETPHONE，0912345678
1766500007 預載下一首失敗：mpv loadfile: error running command
1766500008 手機遙控無法開啟：Address already in use (os error 98) file:///D:/SECRETHOME/x
1766500009 沒有這個輸出裝置
1766500010 SECRETDEVICE 的耳機 secret@example.com a3f1b2c4d5e6f7089 %E7%A7%98%E5%AF%86 C%3A%5CSECRETENC
1766500011 連不上外部網站：連不上：io: timed out
第二行 /home/SECRETHOME/ひみつのうた.flac
99999999999999 SECRETTAIL
0912345678 SECRETTAIL 掃描失敗：
";

#[tokio::test]
async fn nothing_personal_is_reported() {
    let tmp = tempfile::tempdir().unwrap();
    let (data, music) = (tmp.path().join("MARKDATA"), tmp.path().join("MARKROOT 音樂"));
    std::fs::create_dir_all(&data).unwrap();
    if common::mpv().is_none() {
        return;
    }
    make(&music.join("MARKFOLDER/MARKFILE.flac"), 1.0, 440, &[("title", "MARKTITLE 夜の歌"), ("artist", "MARKSINGER(CV.MARKVOICE)"), ("album", "MARKALBUM"), ("composer", "MARKCOMPOSER"), ("album_artist", "MARKBAND")]);
    make(&music.join("MARKFOLDER/MARKBAD.flac"), 1.0, 440, &[]);
    std::fs::write(music.join("MARKFOLDER/MARKBAD.flac"), b"fLaC broken").unwrap();
    // 這台電腦真正的名稱也混進去
    let mine: Vec<String> = ["USERNAME", "USER", "COMPUTERNAME", "HOME", "USERPROFILE"].iter().filter_map(|k| std::env::var(k).ok()).filter(|v| v.len() > 3).collect();
    std::fs::write(data.join("rondo.log"), format!("{LOG}1766500012 {} {}\n", mine.join(" "), music.display())).unwrap();

    let r = Rig::new(&data).await.unwrap();
    assert_eq!(r.post("/api/folders", json!({"folders": [music]})).await.0, 200);
    loop {
        let db = lib::connect(&data.join("library.db")).unwrap();
        if db.query_row("SELECT COUNT(*) FROM tracks", [], |r| r.get::<_, i64>(0)).unwrap() > 0 && r.get("/api/report").await.1["text"].as_str().unwrap().contains("掃描：") && !r.report().await.1.contains("這次開啟後沒有") {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    // 網址裡會變的部分
    for path in ["/api/search?q=MARKQUERY", "/api/albums/1", "/api/ext/work/MARKWORK", "/api/ids?kind=all&role=MARKROLE", "/MARKPATH", "/cover/MARKCOVER", "/api/albums/8877665"] {
        r.get(path).await;
    }
    assert_eq!(r.post("/api/eq", json!({"import": {"name": "MARKEQ", "text": "Filter 1: ON PK Fc 1000 Hz Gain 3 dB Q 1"}})).await.0, 200);
    let ids = r.get("/api/ids?kind=all").await.1;
    assert_eq!(r.post("/api/do/play", json!({"ids": ids})).await.0, 200);

    let (_, text) = r.report().await;
    println!("{text}");
    for x in SECRETS.iter().copied().chain(mine.iter().map(String::as_str)) {
        assert!(!text.to_lowercase().contains(&x.to_lowercase()), "{x}");
    }
    assert!(!text.contains("MARK") && !text.contains("8877665") && !text.contains("夜の歌") && !text.contains("SECRET"), "{text}");
    assert!(!text.contains(&*tmp.path().to_string_lossy()));

    // 查問題需要的都還在
    let stamp = regex::Regex::new(r"^\d{4}-\d\d-\d\d \d\d:\d\d:\d\d ").unwrap();
    let log: Vec<&str> = text.split("[記錄]\n").nth(1).unwrap().lines().map(|l| { assert!(stamp.is_match(l), "{l}"); &l[20..] }).collect();
    assert_eq!(log.len(), 12);
    assert_eq!(log[0], "掃描失敗：（略）os error 5");
    assert_eq!(log[1], "已備份舊的音樂庫：（略）");
    assert_eq!(log[2], "外部資料 album：回應不能用：HTTP 418（略）");
    assert_eq!(log[3], "寫入資料庫失敗：UNIQUE constraint failed（略）");
    assert_eq!(log[4], "其他訊息：（略）");
    assert_eq!(log[6], "預載下一首失敗：mpv loadfile: error running command");
    assert_eq!(log[7], "手機遙控無法開啟：Address already in use os error 98（略）");
    assert_eq!(log[8], "沒有這個輸出裝置");
    assert_eq!(log[10], "連不上外部網站：連不上：（略）timed out");
    for x in [concat!("Rondo：", env!("CARGO_PKG_VERSION")), "資料夾：1", "檔案：2", "錯誤 1", "版本 6", "輸出裝置：auto", "線上資料：開", "等化器：關", "/api/albums/{id}\n", "/api/ext/{kind}/{id}\n", "/api/search\n"] {
        assert!(text.contains(x), "{x}\n{text}");
    }
    assert!(regex::Regex::new(r"mpv：\d+\.\d+").unwrap().is_match(&text) && regex::Regex::new(r"啟動：\d+\.\d\d 秒").unwrap().is_match(&text));
    // `/api/albums/{id}` 開了兩次
    assert!(text.lines().any(|l| l.ends_with(" /api/albums/{id}") && l.trim_start().starts_with("2 ")), "{text}");
    r.stop().await;
}

#[tokio::test]
async fn a_long_or_odd_log_is_fine() {
    let tmp = tempfile::tempdir().unwrap();
    let mut log = vec![0xff, 0xfe, b'\n'];
    log.extend("1766500000 ".bytes().chain(std::iter::repeat_n(b'x', 300_000)).chain(*b"\n"));
    (0..5000).for_each(|i| log.extend(format!("{} 掃描失敗：(os error {i})\n", 1766500000 + i).bytes()));
    std::fs::write(tmp.path().join("rondo.log"), log).unwrap();
    let Some(r) = Rig::new(tmp.path()).await else { return };
    let text = r.report().await.1;
    let lines: Vec<&str> = text.split("[記錄]\n").nth(1).unwrap().lines().collect();
    assert!(lines.len() == 200 && lines[0].ends_with("os error 4800") && lines[199].ends_with("os error 4999"));
    r.stop().await;
}

#[derive(Default)]
struct Fake {
    /// 使用者選的位置；`None` 是取消
    to: Mutex<Option<PathBuf>>,
    asked: Mutex<Vec<String>>,
    shown: Mutex<Vec<PathBuf>>,
}

struct Window(Arc<Fake>);

impl Shell for Window {
    fn pick_folder(&self) -> Option<PathBuf> {
        None
    }
    fn save_as(&self, name: &str) -> Option<PathBuf> {
        self.0.asked.lock().unwrap().push(name.into());
        self.0.to.lock().unwrap().clone()
    }
    fn reveal(&self, path: &Path) {
        self.0.shown.lock().unwrap().push(path.into());
    }
}

#[tokio::test]
async fn saved_only_when_asked_and_exactly_as_shown() {
    let (tmp, out) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let Some(r) = Rig::new(tmp.path()).await else { return };
    let before = files(tmp.path());
    let (id, text) = r.report().await;
    assert_eq!(files(tmp.path()), before, "只看不存");
    for (bad, want) in [(json!({"id": id.as_u64().unwrap() ^ 1}), 404), (json!({}), 400), (json!({"id": "x"}), 400), (json!({"id": -1}), 400)] {
        assert_eq!(r.post("/api/report", bad).await.0, want);
    }
    assert_eq!(files(tmp.path()), before);

    // 沒有視窗：放在資料的資料夾；同一分鐘再存也不會蓋掉
    r.report().await; // 之後又產生別的，存的仍是看過的那一份
    for n in 1..=2 {
        assert_eq!(r.post("/api/report", json!({"id": id})).await, (200, json!({"saved": true})));
        let all: Vec<PathBuf> = std::fs::read_dir(tmp.path().join("reports")).unwrap().map(|e| e.unwrap().path()).collect();
        assert_eq!(all.len(), n);
        for p in all {
            assert!(p.file_name().unwrap().to_str().unwrap().starts_with("Rondo-問題報告-20") && p.extension().unwrap() == "txt");
            assert_eq!(std::fs::read(p).unwrap(), text.as_bytes());
        }
    }

    // 有視窗：取消就什麼都不寫
    let fake = Arc::new(Fake::default());
    assert!(r.app.shell.set(Box::new(Window(fake.clone()))).is_ok());
    let before = files(tmp.path());
    assert_eq!(r.post("/api/report", json!({"id": id})).await, (200, json!({"saved": false})));
    assert!(files(tmp.path()) == before && fake.shown.lock().unwrap().is_empty());
    let name = fake.asked.lock().unwrap()[0].clone();
    assert!(regex::Regex::new(r"^Rondo-問題報告-\d{8}-\d{4}\.txt$").unwrap().is_match(&name), "{name}");
    let to = out.path().join("a.txt");
    *fake.to.lock().unwrap() = Some(to.clone());
    assert_eq!(r.post("/api/report", json!({"id": id})).await, (200, json!({"saved": true})));
    assert!(std::fs::read(&to).unwrap() == text.as_bytes() && *fake.shown.lock().unwrap() == [to]);
    // 選到歌曲也不會蓋掉
    let song = out.path().join("song.flac");
    std::fs::write(&song, b"music").unwrap();
    *fake.to.lock().unwrap() = Some(song.clone());
    assert_eq!(r.post("/api/report", json!({"id": id})).await, (200, json!({"saved": true})));
    assert!(std::fs::read(&song).unwrap() == b"music" && std::fs::read(out.path().join("song.flac.txt")).unwrap() == text.as_bytes());
    // 寫不進去要說
    *fake.to.lock().unwrap() = Some(out.path().join("none/x.txt"));
    assert_eq!(r.post("/api/report", json!({"id": id})).await.0, 500);
    r.stop().await;
}
