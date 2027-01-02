//! 手機播放：權限、串流範圍、轉檔中跳轉、撤銷中斷、移轉、離線紀錄、暫存上限、惡意檔案。
mod common;
use common::make;
use rondo_core::library as lib;
use rondo_core::server::{App, Config};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::task::JoinHandle;
use tokio::time::{sleep, timeout};

struct Rig {
    app: Arc<App>,
    port: u16,
    phone: u16,
    task: JoinHandle<Result<(), String>>,
    ids: std::collections::HashMap<String, i64>,
    _dir: tempfile::TempDir,
    music: PathBuf,
}

struct Reply {
    code: u16,
    head: String,
    body: Vec<u8>,
}

impl Reply {
    fn json(&self) -> Value {
        serde_json::from_slice(&self.body).unwrap_or_else(|_| panic!("{} {}", self.head, String::from_utf8_lossy(&self.body)))
    }
    fn header(&self, k: &str) -> Option<&str> {
        self.head.lines().find_map(|l| l.strip_prefix(k)?.strip_prefix(": "))
    }
}

async fn send(port: u16, method: &str, path: &str, extra: &str, body: &str) -> Reply {
    let mut s = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
    let host = if extra.contains("Host:") { String::new() } else { format!("Host: 127.0.0.1:{port}\r\n") };
    let kind = if method == "POST" { "Content-Type: application/json\r\n" } else { "" };
    s.write_all(format!("{method} {path} HTTP/1.1\r\n{host}{kind}{extra}Content-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).as_bytes()).await.unwrap();
    let mut all = Vec::new();
    let _ = timeout(Duration::from_secs(60), s.read_to_end(&mut all)).await.unwrap();
    let cut = all.windows(4).position(|w| w == b"\r\n\r\n").expect("沒有回覆");
    let head = String::from_utf8_lossy(&all[..cut]).to_lowercase();
    Reply { code: head[9..12].parse().unwrap(), head, body: all[cut + 4..].to_vec() }
}

async fn until(what: &str, f: impl AsyncFn() -> bool) {
    let end = Instant::now() + Duration::from_secs(60);
    while !f().await {
        assert!(Instant::now() < end, "等不到「{what}」");
        sleep(Duration::from_millis(20)).await;
    }
}

fn ffmpeg(args: &[&str], to: &Path) {
    std::fs::create_dir_all(to.parent().unwrap()).unwrap();
    assert!(Command::new("ffmpeg").args(["-v", "error", "-y"]).args(args).arg(to).stdin(std::process::Stdio::null()).status().unwrap().success());
}

impl Rig {
    async fn new(fill: impl FnOnce(&Path)) -> Option<Self> {
        let mpv = common::mpv()?;
        let dir = tempfile::Builder::new().prefix("手機").tempdir().unwrap();
        let (data, music) = (dir.path().join("資料"), dir.path().join("秘密資料夾"));
        std::fs::create_dir_all(&music).unwrap();
        fill(&music);
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let app = App::start(Config { data, mpv, null_audio: true, idle_exit: None, web: Arc::new(rondo_core::ext::net::Nowhere), remote_port: 0 }, port).await.unwrap();
        let me = app.clone();
        let task = tokio::spawn(async move { me.run(listener).await });
        let mut r = Self { app, port, phone: 0, task, ids: Default::default(), _dir: dir, music };
        assert_eq!(r.post("/api/folders", json!({"folders": [r.music]})).await.code, 200);
        until("掃描完", async || { r.app.scan_state()["result"].is_object() && r.app.scan_state()["running"] == false }).await;
        for t in r.get("/api/tracks?limit=1000").await.json().as_array().unwrap() {
            r.ids.insert(t["title"].as_str().unwrap().into(), t["id"].as_i64().unwrap());
        }
        assert_eq!(r.post("/api/remote", json!({"on": true})).await.code, 200);
        r.phone = r.get("/api/remote").await.json()["port"].as_u64().unwrap() as u16;
        Some(r)
    }

    async fn get(&self, path: &str) -> Reply {
        send(self.port, "GET", path, "", "").await
    }

    async fn post(&self, path: &str, b: Value) -> Reply {
        send(self.port, "POST", path, "", &b.to_string()).await
    }

    /// 配對一支手機；回傳編號與之後每次要帶的標頭。
    async fn pair(&self, can: &[&str]) -> (i64, String) {
        let code = self.post("/api/remote/invite", json!({})).await.json()["code"].clone();
        let r = send(self.phone, "POST", "/pair", "", &json!({"code": code}).to_string()).await;
        assert_eq!(r.code, 200);
        let cookie = r.header("set-cookie").unwrap().split(';').next().unwrap().to_string();
        let id = self.get("/api/remote").await.json()["phones"].as_array().unwrap().iter().map(|p| p["id"].as_i64().unwrap()).max().unwrap();
        let mut b = json!({"id": id});
        can.iter().for_each(|c| b[c] = json!(true));
        assert_eq!(self.post("/api/remote/allow", b).await.code, 200);
        (id, format!("Cookie: {cookie}\r\n"))
    }

    async fn ask(&self, who: &str, method: &str, path: &str, b: Value) -> Reply {
        let body = if b.is_null() { String::new() } else { b.to_string() };
        send(self.phone, method, path, who, &body).await
    }

    async fn stream(&self, who: &str, title: &str, more: Value) -> Value {
        let mut b = json!({"id": self.ids[title]});
        b.as_object_mut().unwrap().extend(more.as_object().unwrap().clone());
        let r = self.ask(who, "POST", "/api/stream", b).await;
        assert_eq!(r.code, 200, "{title} {}", String::from_utf8_lossy(&r.body));
        r.json()
    }

    /// 播放器抓媒體時沒有 Cookie，只有網址。
    async fn fetch(&self, url: &Value, range: &str) -> Reply {
        let h = if range.is_empty() { String::new() } else { format!("Range: {range}\r\n") };
        send(self.phone, "GET", url.as_str().unwrap(), &h, "").await
    }

    async fn stop(self) {
        self.app.quit();
        self.task.await.unwrap().unwrap();
    }

    fn cache(&self) -> (u64, usize) {
        let dir = self._dir.path().join("資料/stream");
        std::fs::read_dir(dir).unwrap().fold((0, 0), |(a, n), f| (a + f.unwrap().metadata().map_or(0, |m| m.len()), n + 1))
    }
}

macro_rules! rig {
    ($f:expr) => {
        match Rig::new($f).await { Some(r) => r, None => return }
    };
}

fn few(dir: &Path) {
    for i in 1..=3u32 {
        make(&dir.join(format!("專輯/曲{i}.flac")), 6.0, 300 * i, &[("title", &format!("曲{i}")), ("album", "專輯"), ("artist", "歌手"), ("track", &i.to_string())]);
    }
}

#[tokio::test]
async fn nothing_works_without_permission() {
    let r = rig!(few);
    let id = r.ids["曲1"];
    let (a, who) = r.pair(&[]).await;
    // 沒有配對：新的網址全部拒絕
    for (m, path) in [("GET", "/api/phone"), ("GET", "/api/zone"), ("POST", "/api/zone"), ("GET", "/api/zone/ws"), ("GET", "/api/zones"), ("POST", "/api/zones/move"), ("POST", "/api/stream"), ("POST", "/api/plays"), ("POST", "/api/keys"), ("POST", "/api/radio"),
                      ("GET", "/phone.js"), ("GET", "/phone-engine.js"), ("GET", "/phone-sw.js")] {
        assert_eq!(send(r.phone, m, path, "", if m == "POST" { "{}" } else { "" }).await.code, 401, "{path}");
    }
    for path in ["/stream/", "/stream/x", "/stream/00000000000000000000000000000000", "/stream/..%2Flibrary.db"] {
        assert_eq!(send(r.phone, "GET", path, "", "").await.code, 404, "{path}");
    }
    // 配對了但電腦沒有開放：看得到自己不能做什麼，其他不行
    let me = r.ask(&who, "GET", "/api/phone", Value::Null).await.json();
    assert_eq!((&me["play"], &me["download"], &me["near"], &me["secure"]), (&json!(false), &json!(false), &json!(true), &json!(false)));
    for (path, b) in [("/api/stream", json!({"id": id})), ("/api/stream", json!({"id": id, "download": true})), ("/api/zone", json!({"rev": 0})), ("/api/plays", json!({"plays": []})), ("/api/keys", json!({"ids": [id]})), ("/api/radio", json!({"track": id})),
                      ("/api/zones/move", json!({"from": "computer", "to": a}))] {
        assert_eq!(r.ask(&who, "POST", path, b).await.code, 403, "{path}");
    }
    // 手機不能自己升級，也碰不到電腦的設定
    for (path, b) in [("/api/remote/allow", json!({"id": a, "play": true})), ("/api/remote/host", json!({"host": "a.b.ts.net"})), ("/api/power", json!({"awake": true})), ("/api/reveal", json!({"track": id}))] {
        assert_eq!(r.ask(&who, "POST", path, b).await.code, 404, "{path}");
    }
    assert_eq!(r.ask(&who, "GET", "/api/power", Value::Null).await.code, 404);
    // 兩個權限分開
    assert_eq!(r.post("/api/remote/allow", json!({"id": a, "play": true})).await.code, 200);
    assert_eq!(r.ask(&who, "POST", "/api/stream", json!({"id": id, "download": true})).await.code, 403);
    let url = r.stream(&who, "曲1", json!({})).await["url"].clone();
    assert_eq!(r.fetch(&url, "").await.code, 200);
    // 收回之後，拿過的網址也沒用
    assert_eq!(r.post("/api/remote/allow", json!({"id": a, "play": false, "download": true})).await.code, 200);
    assert_eq!(r.fetch(&url, "").await.code, 404);
    assert_eq!(r.ask(&who, "POST", "/api/stream", json!({"id": id})).await.code, 403);
    assert_eq!(r.ask(&who, "POST", "/api/stream", json!({"id": id, "download": true})).await.code, 200);
    // 另一支手機的身分不能動它的播放位置
    let (b, other) = r.pair(&["play"]).await;
    assert_eq!(r.ask(&other, "POST", "/api/zones/move", json!({"from": a, "to": b})).await.code, 404);
    assert_eq!(r.ask(&other, "GET", "/api/zones", Value::Null).await.json().as_array().unwrap().len(), 2, "只看得到電腦和自己");
    r.stop().await;
}

#[tokio::test]
async fn app_tokens_and_tailscale() {
    let r = rig!(few);
    // 以後的 App：權杖放在標頭，不經過 Cookie
    let code = r.post("/api/remote/invite", json!({})).await.json()["code"].clone();
    let reply = send(r.phone, "POST", "/pair", "", &json!({"code": code, "app": true}).to_string()).await;
    assert!(reply.header("set-cookie").is_none());
    let token = reply.json()["token"].as_str().unwrap().to_string();
    assert_eq!(r.ask(&format!("Authorization: Bearer {token}\r\n"), "GET", "/api/phone", Value::Null).await.code, 200);
    assert_eq!(r.ask(&format!("Authorization: Basic {token}\r\n"), "GET", "/api/phone", Value::Null).await.code, 401);

    let through = |host: &str, from: &str, more: &str| format!("Host: {host}\r\nX-Forwarded-For: {from}\r\nX-Forwarded-Proto: https\r\n{more}");
    let mine = "pc.tail1234.ts.net";
    assert_eq!(send(r.phone, "GET", "/", &through(mine, "100.90.1.2", ""), "").await.code, 403, "還沒設定");
    for bad in ["evil.com", "x.ts.net", "a b.c.ts.net", "*.tail1234.ts.net"] {
        assert_eq!(r.post("/api/remote/host", json!({"host": bad})).await.code, 400, "{bad}");
    }
    assert_eq!(r.post("/api/remote/host", json!({"host": format!("https://{mine}/")})).await.json()["host"], mine);
    let v = r.post("/api/remote/invite", json!({})).await.json();
    assert_eq!((&v["links"][0]["kind"], &v["links"][0]["url"]), (&json!("HTTPS"), &json!(format!("https://{mine}"))));
    for (want, head) in [(200, through(mine, "100.90.1.2", "")), (200, through(mine, "100.90.1.2", &format!("Origin: https://{mine}\r\n"))), (403, through("evil.example", "100.90.1.2", "")), (403, through(&format!("{mine}:{}", r.phone), "100.90.1.2", "")),
                         (403, through(mine, "8.8.8.8", "")), (403, through(mine, "100.90.1.2", "Tailscale-Funnel-Request: ?1\r\n")), (403, through(mine, "100.90.1.2", "Origin: https://evil.example\r\n")), (403, format!("Host: {mine}\r\n"))] {
        assert_eq!(send(r.phone, "GET", "/", &head, "").await.code, want, "{head}");
    }
    // 本機的連接埠不收這個名稱
    assert_eq!(send(r.port, "GET", "/api/albums", &through(mine, "100.90.1.2", ""), "").await.code, 403);
    // 經過 HTTPS 配對的 Cookie 不會用 HTTP 送出去
    let reply = send(r.phone, "POST", "/pair", &through(mine, "100.90.1.2", ""), &json!({"code": v["code"]}).to_string()).await;
    let cookie = reply.header("set-cookie").unwrap();
    assert!(cookie.ends_with("; secure"), "{cookie}");
    let who = through(mine, "100.90.1.2", &format!("Cookie: {}\r\n", cookie.split(';').next().unwrap()));
    assert_eq!(r.ask(&who, "GET", "/api/phone", Value::Null).await.json()["secure"], true);
    assert!(r.ask(&who, "GET", "/", Value::Null).await.head.contains("media-src 'self' blob:"));
    // 改掉名稱之後，舊的立刻不能用
    assert_eq!(r.post("/api/remote/host", json!({"host": ""})).await.json()["host"], Value::Null);
    assert_eq!(r.ask(&who, "GET", "/api/phone", Value::Null).await.code, 403);
    r.stop().await;
}

/// 清單壓縮後送，解開要一樣；封面與串流不壓，Range 才對得上。
#[tokio::test]
async fn lists_are_compressed() {
    let r = rig!(|d| for i in 0..12 { make(&d.join(format!("{i}.flac")), 1.0, 300, &[("title", &format!("很長的曲名 {i}")), ("album", "專輯")]) });
    let (_, who) = r.pair(&["play"]).await;
    for path in ["/api/tracks", "/app.js"] {
        let plain = send(r.phone, "GET", path, &who, "").await;
        assert!(plain.header("content-encoding").is_none());
        let small = send(r.phone, "GET", path, &format!("{who}Accept-Encoding: gzip, br\r\n"), "").await;
        assert_eq!((small.code, small.header("content-encoding"), small.header("content-length")), (200, Some("gzip"), Some(&*small.body.len().to_string())), "{path}");
        let mut out = Vec::new();
        std::io::Read::read_to_end(&mut flate2::read::GzDecoder::new(&small.body[..]), &mut out).unwrap();
        assert!(out == plain.body, "{path} 解開後不一樣");
        // 手機已經有一樣的就不重送；沒有配對的還是什麼都問不到
        // `head` 都是小寫，記號開頭的 W 要還原
        let tag = small.header("etag").unwrap().replacen('w', "W", 1);
        let again = |who: &str| send(r.phone, "GET", path, Box::leak(format!("{who}Accept-Encoding: gzip\r\nIf-None-Match: \"x\", {tag}\r\n").into_boxed_str()), "");
        let same = again(&who).await;
        assert!(same.code == 304 && same.body.is_empty() && same.header("content-encoding").is_none() && same.header("content-security-policy").is_some(), "{path} {}", same.head);
        assert_eq!(again("").await.code, 401, "{path}");
        assert!(small.body.len() * if path == "/api/tracks" { 3 } else { 1 } < out.len(), "{path} {} → {}", out.len(), small.body.len());
    }
    // 首頁裡有全部檔案的記號，手機看它就知道有沒有換版
    let home = String::from_utf8(send(r.phone, "GET", "/", &who, "").await.body).unwrap();
    let mark = home.split("name=\"files\" content=\"").nth(1).unwrap().split('"').next().unwrap();
    assert!(mark.len() == 16 && mark.bytes().all(|b| b.is_ascii_hexdigit()), "{mark}");
    // 內容變了，記號就不同
    let list = || async { send(r.phone, "GET", "/api/tracks", &format!("{who}Accept-Encoding: gzip\r\n"), "").await.header("etag").unwrap().to_string() };
    let was = list().await;
    assert_eq!(r.post("/api/do/like", json!({"id": r.ids["很長的曲名 1"], "on": true})).await.code, 200);
    assert_ne!(list().await, was);
    let s = r.stream(&who, "很長的曲名 1", json!({"quality": "original", "can": ["flac"], "rate": 96000})).await;
    let part = send(r.phone, "GET", s["url"].as_str().unwrap(), "Accept-Encoding: gzip\r\nRange: bytes=0-99\r\n", "").await;
    assert_eq!((part.code, part.header("content-encoding"), part.body.len()), (206, None, 100));
    let no = send(r.phone, "GET", "/api/tracks", "Accept-Encoding: gzip\r\n", "").await;
    assert_eq!(no.code, 401);
    r.stop().await;
}

#[tokio::test]
async fn originals_and_ranges() {
    let r = rig!(few);
    let (_, who) = r.pair(&["play", "download"]).await;
    let v = r.stream(&who, "曲1", json!({"quality": "original"})).await;
    let file = std::fs::read(r.music.join("專輯/曲1.flac")).unwrap();
    let n = file.len();
    assert_eq!((&v["type"], &v["size"], &v["format"]["codec"], &v["format"]["converted"]), (&json!("audio/flac"), &json!(n), &json!("FLAC"), &json!(false)));
    let text = v.to_string();
    assert!(!text.contains("秘密") && !text.contains("曲1") && !text.contains(who.trim().split('=').nth(1).unwrap()), "網址不能有路徑和權杖：{text}");
    let url = &v["url"];
    let whole = r.fetch(url, "").await;
    assert!(whole.code == 200 && whole.body == file && whole.header("accept-ranges") == Some("bytes") && whole.header("cache-control") == Some("no-store") && !whole.head.contains("%e7"));
    for (range, code, a, b) in [("bytes=0-1", 206, 0, 2), ("bytes=0-", 206, 0, n), ("bytes=5-5", 206, 5, 6), (&format!("bytes={}-", n - 1), 206, n - 1, n), ("bytes=-3", 206, n - 3, n), (&format!("bytes=-{}", n * 2), 206, 0, n),
                                (&format!("bytes=10-{}", n * 9), 206, 10, n), ("bytes=9-3", 200, 0, n), ("bytes=0-0,4-5", 200, 0, n), ("lines=1-2", 200, 0, n)] {
        let x = r.fetch(url, range).await;
        assert!(x.code == code && x.body == file[a..b] && x.header("content-length") == Some(&(b - a).to_string()), "{range} {}", x.head);
        assert_eq!(x.header("content-range"), (code == 206).then(|| format!("bytes {a}-{}/{n}", b - 1)).as_deref(), "{range}");
    }
    for range in [format!("bytes={n}-"), "bytes=-0".into(), "bytes=99999999999999999999999-".into()] {
        let x = r.fetch(url, &range).await;
        assert!(x.code == 416 && x.header("content-range") == Some(&format!("bytes */{n}")) && x.body.is_empty(), "{range} {}", x.head);
    }
    let etag = whole.header("etag").unwrap();
    let with = async |tag: &str| send(r.phone, "GET", url.as_str().unwrap(), &format!("Range: bytes=0-1\r\nIf-Range: {tag}\r\n"), "").await.code;
    assert_eq!((with(etag).await, with("\"other\"").await), (206, 200));
    let head = send(r.phone, "HEAD", url.as_str().unwrap(), "", "").await;
    assert!(head.code == 200 && head.body.is_empty() && head.header("content-length") == Some(&n.to_string()));
    // 找不到的歌、編號換成別首的歌
    let (id, key) = (r.ids["曲1"], v["key"].clone());
    assert_eq!(r.ask(&who, "POST", "/api/stream", json!({"id": 99999})).await.code, 404);
    assert_eq!(r.ask(&who, "POST", "/api/stream", json!({"id": id, "key": key})).await.code, 200);
    assert_eq!(r.ask(&who, "POST", "/api/stream", json!({"id": r.ids["曲2"], "key": key})).await.code, 404);
    assert_eq!(r.ask(&who, "POST", "/api/stream", json!({"id": id, "quality": "best"})).await.code, 400);
    // 內容換過、檔案不見
    std::fs::write(r.music.join("專輯/曲1.flac"), &file[..n / 2]).unwrap();
    assert_eq!(r.fetch(url, "").await.code, 404);
    std::fs::remove_file(r.music.join("專輯/曲1.flac")).unwrap();
    assert_eq!(r.fetch(url, "").await.code, 404);
    assert_eq!(r.ask(&who, "POST", "/api/stream", json!({"id": id})).await.code, 404);
    r.stop().await;
}

/// 解成 8 kHz 單聲道，算每一小段的過零次數來估頻率。
fn pitch(bytes: &[u8], ext: &str, dir: &Path) -> Vec<u32> {
    let f = dir.join(format!("量.{ext}"));
    std::fs::write(&f, bytes).unwrap();
    let out = Command::new("ffmpeg").args(["-v", "quiet", "-i"]).arg(&f).args(["-ac", "1", "-ar", "8000", "-f", "s16le", "-"]).output().unwrap().stdout;
    let pcm: Vec<i16> = out.as_chunks::<2>().0.iter().map(|c| i16::from_le_bytes(*c)).collect();
    pcm.as_chunks::<4000>().0.iter().map(|c| c.windows(2).filter(|w| (w[0] < 0) != (w[1] < 0)).count() as u32).collect()
}

#[tokio::test]
async fn converts_and_jumps_before_it_is_done() {
    // 每 60 秒換一個頻率，跳到哪裡聽得出來；取樣率高到手機不能播
    let r = rig!(|d: &Path| {
        ffmpeg(&["-f", "lavfi", "-i", "aevalsrc='0.4*sin(2*PI*t*(300+100*floor(t/60)))':s=8000:d=1500", "-af", "aresample=192000", "-ac", "2", "-sample_fmt", "s32", "-compression_level", "0"], &d.join("長/長.flac"));
        ffmpeg(&["-f", "lavfi", "-i", "sine=f=500:r=44100:d=8", "-ac", "2"], &d.join("短/短.wav"));
        ffmpeg(&["-f", "lavfi", "-i", "sine=f=500:r=44100:d=8", "-ac", "2", "-b:a", "256k"], &d.join("短/壓縮.mp3"));
    });
    let tmp = tempfile::tempdir().unwrap();
    let (_, who) = r.pair(&["play", "download"]).await;
    let v = r.stream(&who, "長", json!({"quality": "original"})).await;
    let total = v["size"].as_u64().unwrap();
    assert_eq!((&v["format"]["codec"], &v["format"]["rate"], total), (&json!("PCM"), &json!(96000), 44 + 1500 * 96000 * 6));
    // 還沒轉完就跳到第 1450 秒（第 24 段，2700 Hz）
    let at = 44 + 1450 * 96000 * 6 + 1;
    let begin = Instant::now();
    let x = r.fetch(&v["url"], &format!("bytes={at}-{}", at + 96000 * 6 * 5)).await;
    assert!(x.code == 206 && x.header("content-range").unwrap().ends_with(&format!("/{total}")), "{}", x.head);
    assert_eq!(r.app.streams.usage().1, 2, "從中間另外開始轉，不是等前面轉完");
    eprintln!("跳轉花了 {:?}", begin.elapsed());
    let mut wav = r.fetch(&v["url"], "bytes=0-43").await.body;
    assert_eq!(&wav[..4], b"RIFF");
    wav.extend(&x.body[5..]); // 對齊取樣
    let p = pitch(&wav, "wav", tmp.path());
    assert!(p.len() >= 9 && p[1..9].iter().all(|n| n.abs_diff(2700) < 60), "{p:?}");
    // 開頭、結尾、超出範圍
    let x = r.fetch(&v["url"], &format!("bytes=0-{}", 96000 * 6 * 3)).await;
    assert!(pitch(&x.body, "wav", tmp.path())[1..4].iter().all(|n| n.abs_diff(300) < 20));
    assert_eq!(r.fetch(&v["url"], "bytes=-128").await.body.len(), 128);
    assert_eq!(r.fetch(&v["url"], &format!("bytes={total}-")).await.code, 416);
    // 沒開放的品質改用固定位元率：位元組和時間對得上
    let v = r.stream(&who, "長", json!({"quality": "low"})).await;
    assert_eq!((&v["format"]["codec"], &v["format"]["kbps"], &v["type"]), (&json!("MP3"), &json!(160), &json!("audio/mpeg")));
    let x = r.fetch(&v["url"], &format!("bytes={}-{}", 20000 * 610, 20000 * 616 - 1)).await;
    let p = pitch(&x.body, "mp3", tmp.path());
    assert!(p.len() >= 10 && p[1..10].iter().all(|n| n.abs_diff(1300) < 40), "{p:?}");
    // 一次讀完整首：長度剛好，解得開，每一格都完整
    let v = r.stream(&who, "短", json!({"quality": "high"})).await;
    let x = r.fetch(&v["url"], "").await;
    assert_eq!((x.body.len() as u64, x.body.len() % 960), (v["size"].as_u64().unwrap(), 0));
    assert!(x.body.chunks(960).all(|c| c[..2] == [0xff, 0xfb]));
    let p = pitch(&x.body, "mp3", tmp.path());
    assert!((15..=17).contains(&p.len()) && p[1..15].iter().all(|n| n.abs_diff(500) < 20), "{p:?}");
    // 長度是估的：等轉完才送，還是有正確的總長度；下載也一樣
    for (title, more, kind) in [("壓縮", json!({"quality": "low"}), "audio/mpeg"), ("長", json!({"quality": "original", "download": true}), "audio/flac")] {
        let v = r.stream(&who, title, more).await;
        assert!(v["size"].is_null());
        if title == "長" {
            // 還在轉的時候很快回覆，不讓手機以為壞了
            r.app.streams.hurry(0);
            assert_eq!(r.fetch(&v["url"], "bytes=0-999").await.code, 503);
            r.app.streams.hurry(60_000);
        }
        let x = r.fetch(&v["url"], "bytes=0-999").await;
        let n: usize = x.header("content-range").unwrap().rsplit('/').next().unwrap().parse().unwrap();
        assert!(x.code == 206 && x.header("content-type") == Some(kind) && x.body.len() == 1000 && n > 50_000);
    }
    r.stop().await;
}

fn dsf(seconds: u32) -> Vec<u8> {
    let rate = 2_822_400u32;
    let blocks = (rate / 8 * seconds).div_ceil(4096) as usize;
    let data = vec![0x69u8; blocks * 4096 * 2];
    let mut b = b"DSD ".to_vec();
    [28u64, 28 + 52 + 12 + data.len() as u64, 0].iter().for_each(|x| b.extend_from_slice(&x.to_le_bytes()));
    b.extend_from_slice(b"fmt ");
    b.extend_from_slice(&52u64.to_le_bytes());
    [1, 0, 2, 2, rate, 1].iter().for_each(|x: &u32| b.extend_from_slice(&x.to_le_bytes()));
    b.extend_from_slice(&u64::from(rate * seconds).to_le_bytes());
    [4096u32, 0].iter().for_each(|x| b.extend_from_slice(&x.to_le_bytes()));
    b.extend_from_slice(b"data");
    b.extend_from_slice(&(12 + data.len() as u64).to_le_bytes());
    b.extend(data);
    b
}

#[tokio::test]
async fn dsd_and_hostile_files() {
    let hits = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let trap = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let web = trap.local_addr().unwrap().port();
    let h = hits.clone();
    std::thread::spawn(move || trap.incoming().for_each(|_| { h.fetch_add(1, std::sync::atomic::Ordering::SeqCst); }));
    let r = rig!(|d: &Path| {
        std::fs::write(d.join("dsd.dsf"), dsf(3)).unwrap();
        let real = d.join("真.wav");
        ffmpeg(&["-f", "lavfi", "-i", "sine=d=2"], &real);
        // 偽裝成音檔的播放清單：不能連網，也不能把別的檔案讀出來
        std::fs::write(d.join("清單.flac"), format!("#EXTM3U\nhttp://127.0.0.1:{web}/a.mp3\n")).unwrap();
        std::fs::write(d.join("串接.wav"), format!("ffconcat version 1.0\nfile '{}'\n", real.display())).unwrap();
        std::fs::write(d.join("亂碼.mp3"), b"secret secret secret").unwrap();
        // 標頭說有很長，實際沒有內容
        let mut w = std::fs::read(&real).unwrap();
        w.truncate(44);
        std::fs::write(d.join("空.wav"), w).unwrap();
    });
    let (_, who) = r.pair(&["play", "download"]).await;
    let v = r.stream(&who, "dsd", json!({})).await;
    assert_eq!((&v["format"]["codec"], &v["format"]["rate"], &v["format"]["converted"]), (&json!("PCM"), &json!(88200), &json!(true)));
    let x = r.fetch(&v["url"], "").await;
    assert_eq!((x.code, x.body.len() as u64), (200, v["size"].as_u64().unwrap()));
    for title in ["清單", "串接", "亂碼", "空"] {
        for more in [json!({}), json!({"quality": "low"}), json!({"download": true})] {
            let b = { let mut b = json!({"id": r.ids[title]}); b.as_object_mut().unwrap().extend(more.as_object().unwrap().clone()); b };
            let a = r.ask(&who, "POST", "/api/stream", b).await;
            if a.code != 200 {
                continue;
            }
            let x = r.fetch(&a.json()["url"], "bytes=0-").await;
            assert!((x.code == 415 || title == "空") && !x.body.windows(6).any(|w| w == b"secret") && !String::from_utf8_lossy(&x.body).contains("秘密"), "{title} {more} {}", x.head);
        }
    }
    assert_eq!(hits.load(std::sync::atomic::Ordering::SeqCst), 0, "連網了");
    r.stop().await;
}

#[tokio::test]
async fn revoking_cuts_the_stream_at_once() {
    let r = rig!(|d: &Path| {
        // 很大的檔案，才送不完
        let mut w = b"RIFF\xff\xff\xff\x0fWAVEfmt \x10\0\0\0\x01\0\x02\0\x44\xac\0\0\x10\xb1\x02\0\x04\0\x10\0data\xff\xff\xff\x0f".to_vec();
        w.resize(200 << 20, 0);
        std::fs::write(d.join("大.wav"), w).unwrap();
    });
    let (a, first) = r.pair(&["play"]).await;
    let (_, second) = r.pair(&["play"]).await;
    let begin = async |who: &str| {
        let url = r.stream(who, "大", json!({})).await["url"].as_str().unwrap().to_string();
        let mut s = TcpStream::connect(("127.0.0.1", r.phone)).await.unwrap();
        s.write_all(format!("GET {url} HTTP/1.1\r\nHost: 127.0.0.1:{}\r\n\r\n", r.phone).as_bytes()).await.unwrap();
        let mut b = vec![0; 100_000];
        s.read_exact(&mut b).await.unwrap();
        (s, url)
    };
    // 三條：正在收的、停著不收的（播放器緩衝滿了）、別支手機的
    // 網址換一種寫法就認不出主人，撤銷時會切不到
    let url = r.stream(&first, "大", json!({})).await["url"].as_str().unwrap().to_string();
    let odd = format!("/stream/%{:02x}{}", url.as_bytes()[8], &url[9..]);
    assert_eq!((r.fetch(&json!(odd), "bytes=0-9").await.code, r.fetch(&json!(url), "bytes=0-9").await.code), (404, 206));
    let ((mut busy, url), (mut idle, _), (mut other, _)) = (begin(&first).await, begin(&first).await, begin(&second).await);
    let drain = tokio::spawn(async move {
        let (mut n, mut b) = (0usize, vec![0; 1 << 16]);
        loop {
            match busy.read(&mut b).await {
                Ok(0) | Err(_) => return n,
                Ok(k) => n += k,
            }
            sleep(Duration::from_millis(5)).await;
        }
    });
    sleep(Duration::from_millis(300)).await;
    assert_eq!(r.post("/api/remote/revoke", json!({"id": a})).await.code, 200);
    let n = timeout(Duration::from_secs(5), drain).await.expect("撤銷後還在送").unwrap();
    assert!(n < 150 << 20, "{n}");
    let mut rest = Vec::new();
    let _ = timeout(Duration::from_secs(5), idle.read_to_end(&mut rest)).await.expect("停著的連線也要中斷");
    assert!(rest.len() < 150 << 20);
    assert_eq!(r.fetch(&json!(url), "").await.code, 404);
    assert_eq!(r.ask(&first, "GET", "/api/zone", Value::Null).await.code, 401);
    let mut b = vec![0; 60 << 20];
    timeout(Duration::from_secs(20), other.read_exact(&mut b)).await.unwrap().expect("別支手機不受影響");
    // 整個關掉也一樣
    assert_eq!(r.post("/api/remote", json!({"on": false})).await.code, 200);
    let _ = timeout(Duration::from_secs(5), other.read_to_end(&mut b)).await.expect("關掉後要中斷");
    r.stop().await;
}

async fn socket(r: &Rig, who: &str) -> TcpStream {
    socket_at(r, who, "/api/zone/ws").await
}

async fn socket_at(r: &Rig, who: &str, path: &str) -> TcpStream {
    let mut s = TcpStream::connect(("127.0.0.1", r.phone)).await.unwrap();
    s.write_all(format!("GET {path} HTTP/1.1\r\nHost: 127.0.0.1:{0}\r\nOrigin: http://127.0.0.1:{0}\r\n{who}Connection: Upgrade\r\nUpgrade: websocket\r\nSec-WebSocket-Version: 13\r\nSec-WebSocket-Key: AAAAAAAAAAAAAAAAAAAAAA==\r\n\r\n", r.phone).as_bytes()).await.unwrap();
    let mut head = Vec::new();
    while !head.ends_with(b"\r\n\r\n") {
        head.push(s.read_u8().await.unwrap());
    }
    assert!(head.starts_with(b"HTTP/1.1 101"));
    s
}

async fn frame(s: &mut TcpStream) -> Value {
    timeout(Duration::from_secs(10), async {
        let _ = s.read_u8().await.unwrap();
        let n = match s.read_u8().await.unwrap() { 126 => usize::from(s.read_u16().await.unwrap()), n => usize::from(n) };
        let mut b = vec![0; n];
        s.read_exact(&mut b).await.unwrap();
        serde_json::from_slice(&b).unwrap()
    }).await.expect("沒有收到通知")
}

#[tokio::test]
async fn queues_move_between_places() {
    let r = rig!(few);
    let ids: Vec<i64> = (1..=3).map(|i| r.ids[&format!("曲{i}")]).collect();
    let (a, who) = r.pair(&["play"]).await;
    let (b, other) = r.pair(&["play"]).await;
    let zone = async |who: &str| r.ask(who, "GET", "/api/zone", Value::Null).await.json();
    let mv = async |from: Value, to: Value| r.post("/api/zones/move", json!({"from": from, "to": to})).await.code;
    assert_eq!(mv(json!("computer"), json!(a)).await, 409, "手機不在線上");
    let mut s = socket(&r, &who).await;
    until("手機上線", async || r.get("/api/zones").await.json()[1]["online"] == true).await;
    assert_eq!(mv(json!("computer"), json!(a)).await, 409, "佇列是空的");
    // 電腦播到第二首的中間，移到手機
    assert_eq!(r.post("/api/do/play", json!({"ids": ids, "start": ids[1]})).await.code, 200);
    until("開始播", async || r.app.player.position().0 > 0.3).await;
    assert_eq!(r.post("/api/do/seek", json!({"to": 3})).await.code, 200);
    // 移走之後「播完這首」沒有意義，不能留給電腦之後播的歌
    assert_eq!(r.ask(&who, "POST", "/api/do/sleep", json!({"mode": "track"})).await.code, 200);
    assert_eq!(r.app.player.state()["sleep"]["mode"], "track");
    assert_eq!(mv(json!("computer"), json!(a)).await, 200);
    assert_eq!(r.app.player.state()["sleep"], Value::Null);
    assert_eq!(r.ask(&who, "POST", "/api/do/sleep", json!({"mode": "track"})).await.code, 200);
    assert_eq!(r.app.player.state()["sleep"], Value::Null, "電腦上沒有歌");
    let m = frame(&mut s).await;
    assert!(m["type"] == "zone" && m["zone"]["ids"] == json!(ids) && m["zone"]["index"] == 1 && m["zone"]["playing"] == true && m["zone"]["pos"].as_f64().unwrap() >= 3.0 && m["zone"]["rev"] == 1, "{m}");
    assert_eq!(r.app.player.queue(), (vec![], -1));
    until("交出去的佇列也記得", async || r.get("/api/queues").await.json()[0]["n"] == 3).await;
    // 手機拿舊的來存會被擋下，並拿到新的
    let x = r.ask(&who, "POST", "/api/zone", json!({"rev": 0, "ids": [], "index": -1})).await;
    assert!(x.code == 409 && x.json()["zone"]["ids"] == json!(ids));
    assert_eq!(zone(&who).await["ids"], json!(ids));
    // 各有各的：另一支手機、電腦都不受影響
    assert_eq!(r.ask(&other, "POST", "/api/zone", json!({"rev": 0, "ids": [ids[2]], "index": 0, "pos": 1.5, "volume": 20})).await.code, 200);
    assert_eq!(r.ask(&who, "POST", "/api/zone", json!({"rev": 1, "index": 2, "pos": 2.5, "dur": 6, "playing": false, "counted": true, "volume": 70, "repeat": "all", "format": {"codec": "FLAC", "rate": 44100}})).await.code, 200);
    assert_eq!((zone(&other).await["ids"].clone(), zone(&other).await["volume"].clone(), zone(&who).await["volume"].clone()), (json!([ids[2]]), json!(20.0), json!(70.0)));
    let all = r.get("/api/zones").await.json();
    assert!(all.as_array().unwrap().len() == 3 && all[1]["track"]["title"] == "曲3" && all[1]["format"]["codec"] == "FLAC" && all[2]["online"] == false, "{all}");
    // 移回電腦：同一首、同一個位置、一樣是暫停，手機變空的；由手機自己要求
    assert_eq!(r.ask(&who, "POST", "/api/zones/move", json!({"from": a, "to": "computer"})).await.code, 200);
    until("電腦接手", async || r.app.player.state()["dur"].as_f64() > Some(5.0)).await;
    sleep(Duration::from_millis(200)).await;
    let st = r.app.player.state();
    assert!(r.app.player.queue() == (ids.clone(), 2) && st["playing"] == false && st["repeat"] == "all" && (st["pos"].as_f64().unwrap() - 2.5).abs() < 0.3, "{st}");
    let m = frame(&mut s).await;
    assert!(m["zone"]["ids"] == json!([]) && m["zone"]["index"] == -1 && m["zone"]["volume"] == 70.0);
    // 暫停中接手的歌，按播放後從同一個位置開始；下一首從頭
    assert_eq!(r.post("/api/do/toggle", json!({})).await.code, 200);
    until("繼續播", async || r.app.player.position().0 > 3.4).await;
    sleep(Duration::from_millis(300)).await;
    assert_eq!(r.get(&format!("/api/rows?ids={}", ids[2])).await.json()[0]["plays"], 0, "手機算過的不再算一次");
    assert_eq!(r.post("/api/do/goto", json!({"index": 0})).await.code, 200);
    until("換第一首", async || { let s = r.app.player.state(); s["index"] == 0 && s["pos"].as_f64().unwrap() > 0.1 }).await;
    assert!(r.app.player.position().0 < 2.0);
    // 沒連著的手機不動它；不在音樂庫的歌不帶過去
    assert_eq!(mv(json!(b), json!("computer")).await, 409);
    assert_eq!(r.ask(&who, "POST", "/api/zone", json!({"rev": 2, "ids": [88888, ids[0], 99999, ids[1]], "index": 3, "pos": 1})).await.code, 200);
    assert_eq!(r.ask(&who, "POST", "/api/zones/move", json!({"from": a, "to": "computer"})).await.code, 200);
    assert_eq!(r.app.player.queue(), (vec![ids[0], ids[1]], 1));
    // 接手之前的佇列還回得去
    assert_eq!(r.post("/api/do/undo", json!({})).await.code, 200);
    assert_eq!(r.app.player.queue(), (ids.clone(), 0));
    for bad in [json!({"from": "computer", "to": "computer"}), json!({"from": "x", "to": a}), json!({})] {
        assert_eq!(r.post("/api/zones/move", bad).await.code, 400);
    }
    assert_eq!(mv(json!("computer"), json!(12345)).await, 404);
    // 手機上的電台
    let t = r.ask(&who, "POST", "/api/radio", json!({"track": ids[0], "queue": [ids[0]]})).await.json();
    assert!(t["title"] == "曲1" && t["ids"].as_array().unwrap().len() == 2 && !t["ids"].as_array().unwrap().contains(&json!(ids[0])), "{t}");
    // 權限變了會通知；重新啟動後手機的佇列還在
    assert_eq!(r.post("/api/remote/allow", json!({"id": b, "play": false})).await.code, 200);
    let rows: i64 = lib::connect(&r._dir.path().join("資料/library.db")).unwrap().query_row("SELECT COUNT(*) FROM ph_zone WHERE phone=? AND ids LIKE '[%'", [b], |r| r.get(0)).unwrap();
    assert_eq!(rows, 1);
    r.stop().await;
}

#[tokio::test]
async fn offline_plays_count_once() {
    let r = rig!(few);
    let (_, who) = r.pair(&["download"]).await;
    let v = r.stream(&who, "曲1", json!({"download": true})).await;
    let (id, key) = (r.ids["曲1"], v["key"].clone());
    let play = |uid: &str, id: i64, key: &Value, ago: f64| json!({"uid": uid, "id": id, "key": key, "ago": ago});
    let post = async |list: Value| r.ask(&who, "POST", "/api/plays", json!({"plays": list})).await.code;
    let count = async || r.get(&format!("/api/rows?ids={id}")).await.json()[0]["plays"].as_i64().unwrap();
    assert_eq!(r.ask(&who, "POST", "/api/keys", json!({"ids": [id, 99999]})).await.json(), json!({id.to_string(): key}));
    assert_eq!(r.ask(&who, "POST", "/api/keys", json!({"ids": vec![1; 401]})).await.code, 400);
    assert_eq!(r.post("/api/pl/later", json!({"ids": [id, r.ids["曲2"]]})).await.code, 200);
    let left = async || r.get("/api/pl").await.json()["lists"][0]["n"].as_i64().unwrap();
    assert_eq!(left().await, 2);
    let (a, b) = (play("aaaaaaaaaaaaaaaa", id, &key, 3600.0), play("bbbbbbbbbbbbbbbb", id, &key, 60.0));
    assert_eq!(post(json!([a, a, b])).await, 200);
    assert_eq!(post(json!([a, b])).await, 200, "沒收到回覆又送一次");
    let (x, y) = tokio::join!(post(json!([a, b])), post(json!([b, a])));
    assert_eq!((x, y, count().await), (200, 200, 2));
    assert_eq!(left().await, 1, "在手機上聽過的也從稍後播放拿掉");
    // 編號變了用代號找得到；代號不對的不算；時間亂寫
    assert_eq!(post(json!([play("cccccccccccccccc", r.ids["曲2"], &key, 1.0), play("dddddddddddddddd", -1, &key, 1.0), play("ffffffffffffffff", id, &json!("別首"), 1.0), play("eeeeeeeeeeeeeeee", id, &key, -1e12)])).await, 200);
    assert_eq!(count().await, 5);
    assert_eq!(r.ask(&who, "POST", "/api/keys", json!({"keys": [key, "沒有"]})).await.json(), json!({key.as_str().unwrap(): id}));
    assert_eq!(r.ask(&who, "POST", "/api/keys", json!({"keys": vec!["x"; 401]})).await.code, 400);
    assert_eq!(r.get(&format!("/api/rows?ids={}", r.ids["曲2"])).await.json()[0]["plays"], 0);
    for bad in [json!([{"uid": "x", "id": 1, "key": "k", "ago": 1}]), json!([{"uid": "aaaaaaaaaaaaaaaa"}]), json!(3)] {
        assert_eq!(post(bad).await, 400);
    }
    let db = lib::connect(&r._dir.path().join("資料/library.db")).unwrap();
    let (min, max): (f64, f64) = db.query_row("SELECT MIN(at),MAX(at) FROM plays", [], |r| Ok((r.get(0)?, r.get(1)?))).unwrap();
    assert!((lib::now() - min - 3600.0).abs() < 30.0 && max <= lib::now());
    r.stop().await;
}

/// 離線要用的曲名、專輯、讀音與歌詞：沒變的不再送，改了才送；檔案讀不到時不能說成沒有歌詞。
#[tokio::test]
async fn offline_data_is_sent_once_and_again_when_it_changes() {
    let r = rig!(|d: &Path| {
        few(d);
        make(&d.join("專輯/曲4.flac"), 6.0, 300, &[("title", "さくら"), ("album", "專輯"), ("artist", "歌手"), ("track", "4")]);
        std::fs::write(d.join("專輯/曲1.lrc"), "[00:01.00]第一行\n[00:02.00]第二行").unwrap();
    });
    let (_, who) = r.pair(&["download"]).await;
    let ids: Vec<i64> = ["曲1", "曲2", "さくら"].iter().map(|t| r.ids[*t]).collect();
    let keys = r.ask(&who, "POST", "/api/keys", json!({"ids": ids})).await.json();
    let key = |i: usize| keys[ids[i].to_string()].as_str().unwrap().to_string();
    let get = async |was: [&str; 3]| r.ask(&who, "POST", "/api/offline", json!({"songs": [[key(0), was[0]], [key(1), was[1]], [key(2), was[2]], ["沒有的", ""]]})).await.json();
    let v = get(["", "", ""]).await;
    assert_eq!(v.as_object().unwrap().len(), 3);
    let one = &v[key(0)];
    assert_eq!((&one["track"], &one["album"]["title"], &one["words"]["lines"]), (&r.get(&format!("/api/rows?ids={}", ids[0])).await.json()[0], &json!("專輯"), &json!([[1.0, "第一行"], [2.0, "第二行"]])));
    assert!(v[key(1)]["words"].is_object() && v[key(1)]["words"]["lines"].is_null(), "確定沒有歌詞的要說");
    assert_eq!(v[key(2)]["read"]["t"], json!(["sakura"]));
    let stamps: Vec<String> = (0..3).map(|i| v[key(i)]["stamp"].as_str().unwrap().to_string()).collect();
    let was = [stamps[0].as_str(), &stamps[1], &stamps[2]];
    assert_eq!(get(was).await, json!({}));
    // 播過一次不算有變
    let uid = "aaaaaaaaaaaaaaaa";
    assert_eq!(r.ask(&who, "POST", "/api/plays", json!({"plays": [{"uid": uid, "id": ids[0], "key": key(0), "ago": 1}]})).await.code, 200);
    assert_eq!(get(was).await, json!({}));
    // 改歌詞只送歌詞那首；改曲名時沒變的歌詞不再送
    std::fs::write(r.music.join("專輯/曲1.lrc"), "[00:01.00]改過的歌詞").unwrap();
    let v = get(was).await;
    assert_eq!((v.as_object().unwrap().len(), &v[key(0)]["words"]["lines"]), (1, &json!([[1.0, "改過的歌詞"]])));
    let edit = r.post("/api/edit", json!({"kind": "track", "ids": [ids[1]], "set": {"title": "新的名字"}})).await;
    assert_eq!(edit.code, 200, "{}", String::from_utf8_lossy(&edit.body));
    let first = v[key(0)]["stamp"].as_str().unwrap();
    until("曲名改好", async || get([first, was[1], was[2]]).await[key(1)]["track"]["title"] == "新的名字").await;
    let v = get([first, was[1], was[2]]).await;
    assert!(v[key(1)].get("words").is_none(), "{v}");
    // 硬碟沒接：不說有沒有歌詞，手機留著原來的
    std::fs::rename(r.music.join("專輯"), r.music.join("拿走")).unwrap();
    let v = get(["", "", ""]).await;
    assert!(v[key(0)]["track"]["title"] == "曲1" && v[key(0)].get("words").is_none(), "{v}");
    assert_eq!(r.ask(&who, "POST", "/api/offline", json!({"songs": vec![json!(["x", ""]); 101]})).await.code, 400);
    assert_eq!(r.ask(&who, "POST", "/api/offline", json!({"songs": [1]})).await.code, 400);
    r.stop().await;
}

#[tokio::test]
async fn the_cache_stays_small() {
    let r = rig!(|d: &Path| {
        for i in 0..6 {
            ffmpeg(&["-f", "lavfi", "-i", &format!("sine=f={}:d=60", 300 + i)], &d.join(format!("歌{i}.flac")));
        }
    });
    let (_, who) = r.pair(&["play"]).await;
    let cap = 8 << 20; // 一首約 2.4 MB
    r.app.streams.limit(cap);
    for i in 0..6 {
        let v = r.stream(&who, &format!("歌{i}"), json!({"quality": "high"})).await;
        let x = r.fetch(&v["url"], "").await;
        assert_eq!((x.code, x.body.len() as u64), (200, v["size"].as_u64().unwrap()));
        let (used, n) = r.app.streams.usage();
        assert!(used <= cap && r.cache().0 <= cap && n <= 3, "{used} {n}");
    }
    // 清掉之後再要，會重新轉
    let v = r.stream(&who, "歌0", json!({"quality": "high"})).await;
    assert_eq!(r.fetch(&v["url"], "bytes=100-199").await.body.len(), 100);
    // 正在讀的不能清掉；空間真的不夠就說清楚
    let mut held = Vec::new();
    for i in 0..3 {
        let url = r.stream(&who, &format!("歌{i}"), json!({"quality": "high"})).await["url"].as_str().unwrap().to_string();
        let mut s = TcpStream::connect(("127.0.0.1", r.phone)).await.unwrap();
        s.write_all(format!("GET {url} HTTP/1.1\r\nHost: 127.0.0.1:{}\r\n\r\n", r.phone).as_bytes()).await.unwrap();
        s.read_u8().await.unwrap();
        held.push(s);
    }
    r.app.streams.limit(1 << 20);
    let b = r.ask(&who, "POST", "/api/stream", json!({"id": r.ids["歌5"], "quality": "high"})).await;
    assert!(b.code == 413 || b.code == 507, "{}", b.code);
    // 沒有人要的轉檔會停掉，撤銷後不留東西在跑
    drop(held);
    r.app.streams.limit(cap);
    r.stop().await;
}

#[tokio::test]
async fn power_is_off_until_asked() {
    let r = rig!(|_: &Path| {});
    assert_eq!(r.get("/api/power").await.json(), json!({"awake": false, "startup": null}));
    assert_eq!(r.post("/api/power", json!({"awake": true})).await.json()["awake"], true);
    assert_eq!(r.post("/api/power", json!({"startup": true})).await.code, 404, "沒有視窗外殼");
    let flag = Arc::new(std::sync::Mutex::new(false));
    let f = flag.clone();
    let _ = r.app.power.startup.set(Box::new(move |on| { let mut x = f.lock().unwrap(); if let Some(on) = on { *x = on } Ok(*x) }));
    assert_eq!(r.get("/api/power").await.json(), json!({"awake": true, "startup": false}));
    assert_eq!(r.post("/api/power", json!({"startup": true, "awake": false})).await.json(), json!({"awake": false, "startup": true}));
    r.stop().await;
}

/// 「多播這類」在手機上的電台也算。
#[tokio::test]
async fn phone_radio_follows_more_like_this() {
    let r = rig!(|music: &Path| for i in 0..70 {
        // 甲、乙各八首，其他每首都是不同的人
        let who = match i { 0..8 => "甲".to_string(), 8..16 => "乙".to_string(), _ => format!("別人{i}") };
        common::wav(&music.join(format!("{i}.wav")), 1.0, i as u8, &[("title", &format!("歌{i}")), ("artist", &who), ("composer", &who), ("album", &format!("專輯{i}"))]);
    });
    let (_, who) = r.pair(&["play"]).await;
    let id = |i: usize| r.ids[&format!("歌{i}")];
    let near: Vec<i64> = (9..16).map(id).collect();
    let count = async |queue: Vec<i64>| {
        let mut n = 0;
        for _ in 0..12 {
            let t = r.ask(&who, "POST", "/api/radio", json!({"track": id(0), "queue": queue})).await.json();
            n += t["ids"].as_array().unwrap().iter().filter(|x| near.contains(&x.as_i64().unwrap())).count();
        }
        n
    };
    assert_eq!(r.post("/api/do/taste", json!({"id": id(8), "v": 1})).await.code, 200);
    // 整體的喜好兩邊都有；說的那首在這個電台裡，才會往那邊靠
    let (apart, here) = (count(vec![id(0), id(20)]).await, count(vec![id(0), id(8)]).await);
    assert!(here > apart + 25, "{apart} → {here}");
    r.stop().await;
}

/// 主要版本所在的磁碟沒接上：電台（電腦與手機）、第一首與很久沒聽都換成放得出來的那一份；接回來又換回去。
#[tokio::test]
async fn unplugged_main_editions_give_way() {
    let r = rig!(|near: &Path| for a in 0..12u8 {
        for (k, (dir, album)) in [(near.to_path_buf(), format!("碟{a}")), (near.with_file_name("外接"), format!("碟{a} [Hi-Res]"))].into_iter().enumerate() {
            for n in 1..=3u8 {
                common::wav(&dir.join(format!("{a:02}/{n}.wav")), 30.0, a * 8 + n * 2 + k as u8, &[("title", &format!("曲{a}之{n}")), ("artist", &format!("演者{}", a % 4)), ("album", &album), ("track", &n.to_string())]);
            }
        }
    });
    let (far, away) = (r.music.with_file_name("外接"), r.music.with_file_name("拔掉"));
    assert_eq!(r.post("/api/folders", json!({"folders": [r.music, far]})).await.code, 200);
    until("兩個資料夾都掃描完", async || r.get("/api/tracks?limit=100").await.json().as_array().unwrap().len() == 72 && r.get("/api/library").await.json()["scanning"] == false).await;
    // 主要的都選外接的那張；內建的那張以前常聽
    let db = || lib::connect(&r._dir.path().join("資料/library.db")).unwrap();
    db().execute_batch("INSERT INTO lb_edition(key,main) SELECT key,1 FROM albums WHERE title LIKE '%Hi-Res%'; WITH n(i) AS (VALUES(300),(301),(302),(303)) INSERT INTO plays SELECT path,strftime('%s','now')-86400*i FROM tracks,n WHERE path NOT LIKE '%外接%' AND no<3").unwrap();
    let one: i64 = db().query_row("SELECT id FROM albums WHERE title='碟0 [Hi-Res]'", [], |x| x.get(0)).unwrap();
    assert_eq!(r.post("/api/editions", json!({"do": "main", "ids": [one]})).await.code, 200);
    assert_eq!(db().query_row("SELECT COUNT(*) FROM lb_same e JOIN albums a ON a.id=e.main WHERE e.main<>e.album_id AND a.title LIKE '%Hi-Res%'", [], |x| x.get::<_, i64>(0)).unwrap(), 12);
    let (_, who) = r.pair(&["play"]).await;
    let person: i64 = db().query_row("SELECT id FROM people WHERE name='演者1'", [], |x| x.get(0)).unwrap();
    // 各選到外接的幾首
    let count = async || {
        let far = |l: Vec<i64>| { let db = db(); (l.iter().filter(|i| db.query_row("SELECT path LIKE '%外接%' FROM tracks WHERE id=?", [i], |x| x.get::<_, bool>(0)).unwrap()).count(), l.len()) };
        let ids = |v: &Value| v.as_array().unwrap().iter().map(|t| t["id"].as_i64().unwrap()).collect::<Vec<_>>();
        assert_eq!(r.post("/api/do/radio", json!({"person": person})).await.code, 200);
        until("電台補歌", async || r.app.player.queue().0.len() >= 9).await;
        let q = r.app.player.queue().0;
        let phone = r.ask(&who, "POST", "/api/radio", json!({"person": person, "queue": []})).await.json();
        let daily = r.get("/api/daily").await.json();
        [("第一首", far(q[..1].to_vec())), ("電腦", far(q[1..].to_vec())), ("手機", far(serde_json::from_value(phone["ids"].clone()).unwrap())), ("很久沒聽", far(ids(&daily["old"])))]
    };
    let all = |l: [(&str, (usize, usize)); 4]| l.iter().all(|x| x.1 .0 == x.1 .1 && x.1 .1 > 0);
    let (before, _) = (count().await, common::mv(&far, &away));
    let gone = async || !r.get("/api/library").await.json()["away"].as_array().unwrap().is_empty();
    until("離線", gone).await;
    // 拔掉之前已經排好的也要換
    let far_ahead = || { let db = db(); r.app.player.queue().0.iter().skip(1).filter(|i| db.query_row("SELECT path LIKE '%外接%' FROM tracks WHERE id=?", [i], |x| x.get::<_, bool>(0)).unwrap()).count() };
    until("排好的換成放得出來的", async || far_ahead() == 0).await;
    let (without, _) = (count().await, common::mv(&away, &far));
    until("接回來", async || !gone().await).await;
    let after = count().await;
    assert!(all(before) && without.iter().all(|x| x.1 .0 == 0 && x.1 .1 > 0) && all(after), "外接的幾首／全部\n接著時 {before:?}\n沒接上 {without:?}\n接回來 {after:?}");
    r.stop().await;
}

/// 電腦按少播：手機的佇列由手機自己管，所以告訴它是哪一首（含其他版本）；電台排的歌說不出理由時也要列出來，手機才知道是電台排的。
#[tokio::test]
async fn less_of_this_reaches_the_phone() {
    let r = rig!(|music: &Path| for i in 0..20u8 {
        for (k, title) in [format!("歌{i}"), format!("歌{i} (Live)")].iter().enumerate() {
            common::wav(&music.join(format!("{i}-{k}.wav")), 1.0, i * 2 + k as u8, &[("title", title), ("artist", &format!("演者{i}")), ("album", &format!("專輯{i}-{k}"))]);
        }
    });
    let (_, who) = r.pair(&["play"]).await;
    let mut s = socket(&r, &who).await;
    until("手機上線", async || r.get("/api/zones").await.json()[1]["online"] == true).await;
    let d = r.ask(&who, "POST", "/api/radio", json!({"track": r.ids["歌0"], "queue": []})).await.json();
    let ids: Vec<i64> = serde_json::from_value(d["ids"].clone()).unwrap();
    assert!(ids.len() > 8 && ids[0] == r.ids["歌0"] && ids[1..].iter().all(|i| d["why"].get(i.to_string()).is_some()) && d["why"].get(ids[0].to_string()).is_none(), "{d}");
    assert_eq!(r.post("/api/do/taste", json!({"id": r.ids["歌5"], "v": -1})).await.code, 200);
    let m = frame(&mut s).await;
    let mut got: Vec<i64> = serde_json::from_value(m["ids"].clone()).unwrap();
    got.sort_unstable();
    let mut want = vec![r.ids["歌5"], r.ids["歌5 (Live)"]];
    want.sort_unstable();
    assert!(m["type"] == "less" && got == want, "{m}");
    // 不播某張專輯、某個人也一樣，是裡面的每一首
    let one = |sql: &str| lib::ids(&lib::connect(&r._dir.path().join("資料/library.db")).unwrap(), sql, vec![]).unwrap()[0];
    let (album, person) = (one("SELECT album_id FROM tracks WHERE title='歌6'"), one("SELECT id FROM people WHERE name='演者7'"));
    for (kind, id, songs) in [("album", album, vec!["歌6"]), ("person", person, vec!["歌7", "歌7 (Live)"])] {
        assert_eq!(r.post("/api/do/mute", json!({"kind": kind, "id": id, "on": true})).await.code, 200);
        let m = frame(&mut s).await;
        let got: Vec<i64> = serde_json::from_value(m["ids"].clone()).unwrap();
        assert!(m["type"] == "less" && songs.iter().all(|t| got.contains(&r.ids[*t])) && !got.contains(&r.ids["歌8"]), "{kind} {m}");
    }
    r.stop().await;
}

/// 整軌裡的一首：手機只拿得到那一段，不論品質、跳轉或下載；清單匯出後別的播放器也播得到。
#[tokio::test]
async fn songs_inside_an_image() {
    let r = rig!(|d: &Path| {
        // 每 5 秒一首，頻率不同，越後面越大聲
        ffmpeg(&["-f", "lavfi", "-i", "aevalsrc='0.1*(1+2*floor(t/5))*sin(2*PI*t*(300+500*floor(t/5)))':s=44100:d=15", "-ac", "2"], &d.join("整軌/全.flac"));
        std::fs::write(d.join("整軌/全.cue"), "FILE \"全.wav\" WAVE\nTRACK 01 AUDIO\nTITLE \"一\"\nINDEX 01 00:00:00\nTRACK 02 AUDIO\nTITLE \"二\"\nINDEX 01 00:05:00\nTRACK 03 AUDIO\nTITLE \"三\"\nINDEX 01 00:10:00\n").unwrap();
    });
    let tmp = tempfile::tempdir().unwrap();
    let (_, who) = r.pair(&["play", "download"]).await;
    for (title, hz) in [("一", 300), ("二", 800), ("三", 1300)] {
        for (more, ext) in [(json!({"quality": "original"}), "wav"), (json!({"quality": "low"}), "mp3"), (json!({"quality": "original", "download": true}), "flac")] {
            let v = r.stream(&who, title, more).await;
            assert_eq!((&v["format"]["converted"], &v["dur"]), (&json!(true), &json!(5.0)));
            let p = pitch(&r.fetch(&v["url"], "").await.body, ext, tmp.path());
            assert!((9..=11).contains(&p.len()) && p[1..9].iter().all(|n| n.abs_diff(hz) < hz / 20), "{title} {ext} {p:?}");
        }
    }
    // 從中間開始
    let v = r.stream(&who, "二", json!({"quality": "original"})).await;
    let mut wav = r.fetch(&v["url"], "bytes=0-43").await.body;
    wav.extend(r.fetch(&v["url"], &format!("bytes={}-", 44 + 44100 * 6 * 4)).await.body);
    let p = pitch(&wav, "wav", tmp.path());
    assert!((1..=2).contains(&p.len()) && p[0].abs_diff(800) < 40, "{p:?}");

    // 響度各量各的
    assert_eq!(r.post("/api/loudness", json!({"mode": "track"})).await.code, 200);
    let read = || -> Vec<(String, f64)> {
        let db = lib::connect(&r._dir.path().join("資料/library.db")).unwrap();
        let mut q = db.prepare("SELECT t.title,a.lufs FROM au_loud a JOIN tracks t ON t.path=a.path WHERE a.lufs IS NOT NULL ORDER BY t.no").unwrap();
        q.query_map([], |x| Ok((x.get(0)?, x.get(1)?))).unwrap().map(Result::unwrap).collect()
    };
    until("三首都量好", async || read().len() == 3).await;
    let v = read();
    assert!(v[1].1 - v[0].1 > 6.0 && v[2].1 - v[1].1 > 2.0, "{v:?}");

    let id = r.post("/api/pl", json!({"name": "整軌", "add": {"ids": [r.ids["二"]]}})).await.json()["id"].clone();
    let text = String::from_utf8(r.get(&format!("/api/pl/{id}/m3u8")).await.body).unwrap();
    assert!(text.contains(&format!("#EXTVLCOPT:start-time=5.000\n#EXTVLCOPT:stop-time=10.000\n{}\n", r.music.join("整軌").join("全.flac").display())), "{text}");
    r.stop().await;
}

/// 每一條路由對手機的規矩。`Any`：配對就能用，`Play`、`Down`、`Lists`、`Either`（前兩個之一）：另外要那個權限。
#[derive(Clone, Copy, PartialEq)]
enum Need {
    Any,
    Play,
    Down,
    Either,
    Lists,
    /// 點歌的客人才行，見 `a_guest_can_only_ask`
    Guest,
}

/// 手機能用的全部路由。沒列在這裡的，配對而且權限全開也不能用。
fn phone_routes(r: &Rig, album: i64, list: i64, tag: i64, person: i64, cover: &str) -> Vec<(&'static str, &'static str, String, Value, Need)> {
    let id = r.ids["曲1"];
    // 給這張專輯一個貼紙代號，才問得到
    let sticker = "ABCD2345";
    lib::connect(&r._dir.path().join("資料/library.db")).unwrap().execute("INSERT OR IGNORE INTO lb_edit SELECT 'album',key,'sticker','\"ABCD2345\"',1 FROM albums WHERE id=?", [album]).unwrap();
    // 給它兩頁掃圖
    std::fs::create_dir_all(r.music.join("專輯/Scans")).unwrap();
    (1..=2).for_each(|i| image::RgbImage::new(9, 9).save(r.music.join(format!("專輯/Scans/{i}.png"))).unwrap());
    let get = |route, path: String| ("GET", route, path, Value::Null, Need::Any);
    let mut all = vec![
        get("/api/albums", "/api/albums".into()), get("/api/albums/{id}", format!("/api/albums/{album}")), get("/api/people", "/api/people".into()), get("/api/people/{id}", format!("/api/people/{person}")),
        get("/api/people/{id}/tracks", format!("/api/people/{person}/tracks")), get("/api/tracks", "/api/tracks".into()), get("/api/search", "/api/search?q=%E6%9B%B2".into()), get("/api/say", "/api/say?q=%E6%9B%B2".into()), get("/api/queue", "/api/queue".into()),
        get("/api/home", "/api/home".into()), get("/api/stats", "/api/stats".into()), get("/api/daily", "/api/daily".into()), get("/api/browse/albums", "/api/browse/albums".into()), get("/api/browse/people", "/api/browse/people".into()),
        get("/api/browse/yomi", "/api/browse/yomi".into()), get("/api/browse/works", "/api/browse/works".into()), get("/api/missing", "/api/missing".into()), get("/api/sticker/{code}", format!("/api/sticker/{sticker}")), get("/api/tints", "/api/tints".into()), get("/api/ids", "/api/ids?kind=all".into()), get("/api/rows", format!("/api/rows?ids={id}")), get("/api/wave/{id}", format!("/api/wave/{id}")), get("/api/versions/{id}", format!("/api/versions/{id}")), get("/api/scans/{id}", format!("/api/scans/{album}")), get("/api/scans/{id}/{n}", format!("/api/scans/{album}/0")), get("/api/outputs", "/api/outputs".into()),
        get("/api/pl", "/api/pl".into()), get("/api/pl/{id}", format!("/api/pl/{list}")), get("/api/tags", "/api/tags".into()), get("/api/tags/{id}", format!("/api/tags/{tag}")), get("/api/editions/{id}", format!("/api/editions/{album}")),
        get("/cover/{name}", format!("/cover/{cover}_s.jpg")), get("/api/phone", "/api/phone".into()), get("/api/zone", "/api/zone".into()), get("/api/zones", "/api/zones".into()),
        ("POST", "/api/do/{action}", "/api/do/repeat".into(), json!({"mode": "off"}), Need::Any),
        ("POST", "/api/zone", "/api/zone".into(), json!({"rev": -1}), Need::Either),
        ("POST", "/api/plays", "/api/plays".into(), json!({"plays": []}), Need::Either),
        ("POST", "/api/phone/log", "/api/phone/log".into(), json!({"list": [[1, "playing", ""]]}), Need::Any),
        ("POST", "/api/guest/add", "/api/guest/add".into(), json!({"id": id}), Need::Guest),
        ("POST", "/api/keys", "/api/keys".into(), json!({"ids": [id]}), Need::Either),
        ("POST", "/api/offline", "/api/offline".into(), json!({"songs": []}), Need::Down),
        ("POST", "/api/radio", "/api/radio".into(), json!({"track": id, "queue": [id]}), Need::Play),
        ("POST", "/api/stream", "/api/stream".into(), json!({"id": id}), Need::Play),
        ("POST", "/api/stream", "/api/stream".into(), json!({"id": id, "download": true}), Need::Down),
        ("POST", "/api/zones/move", "/api/zones/move".into(), json!({"from": "computer", "to": 0}), Need::Play),
        ("POST", "/api/pl", "/api/pl".into(), json!({"name": "手機的"}), Need::Lists),
        ("POST", "/api/pl/{id}", format!("/api/pl/{list}"), json!({"add": {"ids": [id]}, "dup": "skip"}), Need::Lists),
        ("POST", "/api/pl/{id}", format!("/api/pl/{list}"), json!({"name": "清單"}), Need::Lists),
        ("POST", "/api/pl/{id}", format!("/api/pl/{list}"), json!({"move": [], "before": null}), Need::Lists),
        ("POST", "/api/pl/later", "/api/pl/later".into(), json!({"ids": [id]}), Need::Lists),
        ("POST", "/api/tags/{id}", format!("/api/tags/{tag}"), json!({"kind": "track", "ids": [id], "on": true}), Need::Lists),
    ];
    for (kind, n) in [("album", album.to_string()), ("person", person.to_string()), ("lyrics", id.to_string()), ("song", id.to_string()), ("crew", "00000000-0000-4000-8000-000000000001".into())] {
        all.push(get("/api/ext/{kind}/{id}", format!("/api/ext/{kind}/{n}")));
    }
    all
}

/// 從原始碼找出所有的路由，新加的忘了想手機就會在這裡失敗。
fn every_route() -> Vec<(String, bool, bool)> {
    let mut all = Vec::new();
    for f in std::fs::read_dir(Path::new(env!("CARGO_MANIFEST_DIR")).join("src")).unwrap() {
        let f = f.unwrap().path();
        if f.extension().is_none_or(|e| e != "rs") {
            continue;
        }
        let text = std::fs::read_to_string(&f).unwrap();
        for part in text.split(".route(\"").skip(1) {
            let (path, rest) = part.split_once('"').unwrap();
            let rest = rest.split('\n').next().unwrap();
            all.push((path.to_string(), rest.contains("get("), rest.contains("post(")));
        }
    }
    all
}

async fn rich(r: &Rig) -> (i64, i64, i64, i64, String) {
    let row = r.get(&format!("/api/rows?ids={}", r.ids["曲1"])).await.json()[0].clone();
    let album = row["album_id"].as_i64().unwrap();
    let list = r.post("/api/pl", json!({"name": "清單", "add": {"album": album}})).await.json()["id"].as_i64().unwrap();
    let tag = r.post("/api/tags", json!({"name": "標籤"})).await.json()["id"].as_i64().unwrap();
    let person = r.get("/api/people").await.json()[0]["id"].as_i64().unwrap();
    (album, list, tag, person, "0".repeat(20))
}

#[tokio::test]
async fn every_route_checks_the_phone() {
    let r = rig!(few);
    let (album, list, tag, person, cover) = rich(&r).await;
    let _ = std::fs::create_dir_all(r._dir.path().join("資料/covers"));
    let list = phone_routes(&r, album, list, tag, person, &cover);
    let (gone, revoked) = r.pair(&["play", "download", "lists"]).await;
    assert_eq!(r.post("/api/remote/revoke", json!({"id": gone})).await.code, 200);
    let mut who = Vec::new();
    for can in [&[][..], &["play"], &["download"], &["lists"], &["play", "download", "lists"]] {
        who.push((can, r.pair(can).await));
    }
    for (m, _, path, b, need) in &list {
        for stranger in ["", &revoked, "Cookie: rondo=x\r\n", "Authorization: Bearer x\r\n"] {
            assert_eq!(r.ask(stranger, m, path, b.clone()).await.code, 401, "{m} {path} {stranger}");
        }
        for (can, (id, head)) in &who {
            let ok = match need {
                Need::Any => true,
                Need::Play => can.contains(&"play"),
                Need::Down => can.contains(&"download"),
                Need::Either => can.contains(&"play") || can.contains(&"download"),
                Need::Lists => can.contains(&"lists"),
                Need::Guest => false,
            };
            let mut b = b.clone();
            if b["to"] == 0 {
                b["to"] = json!(id);
            }
            let code = r.ask(head, m, path, b).await.code;
            // 封面沒有這張、佇列是空的、`rev` 對不上：過了權限才會走到
            let fine = matches!(code, 200 | 409) || path.starts_with("/cover/") && code == 404;
            assert_eq!((fine, code == 403), (ok, !ok), "{m} {path} {can:?} {code}");
        }
    }
    // 其他的路由：權限全開也沒有
    let all = who[4].1.1.clone();
    let mut checked = 0;
    for (route, get, post) in every_route() {
        for (m, has) in [("GET", get), ("POST", post)] {
            if !has || list.iter().any(|x| (x.0, x.1) == (m, route.as_str())) || matches!((m, route.as_str()), ("GET", "/" | "/ws" | "/api/zone/ws" | "/stream/{id}") | ("POST", "/pair")) {
                continue;
            }
            let path = route.replace("{kind}", "album").replace("{id}", "1").replace("{n}", "0").replace("{job}", "1");
            let b = if m == "POST" { json!({}) } else { Value::Null };
            for stranger in ["", &revoked] {
                assert_eq!(r.ask(stranger, m, &path, b.clone()).await.code, 401, "{m} {path}");
            }
            let code = r.ask(&all, m, &path, b).await.code;
            assert!(matches!(code, 404 | 405), "{m} {path} {code}");
            checked += 1;
        }
    }
    assert!(checked > 50, "{checked}");
    // 即時連線
    for path in ["/ws", "/api/zone/ws"] {
        assert_eq!(r.ask(&revoked, "GET", path, Value::Null).await.code, 401);
    }
    r.stop().await;
}

/// 點歌的客人：只能搜尋、看佇列、加到最後面；一組碼很多人能用，收回之後馬上全部不能用。
#[tokio::test]
async fn a_guest_can_only_ask() {
    let r = rig!(|dir: &Path| for i in 1..=7u32 {
        make(&dir.join(format!("專輯/曲{i}.flac")), 6.0, 300 * i, &[("title", &format!("曲{i}")), ("album", "專輯"), ("artist", "歌手"), ("track", &i.to_string())]);
    });
    let (album, list, tag, person, cover) = rich(&r).await;
    let _ = std::fs::create_dir_all(r._dir.path().join("資料/covers"));
    let (_, control) = r.pair(&["play", "lists"]).await;
    let all: Vec<i64> = { let mut l: Vec<i64> = r.ids.values().copied().collect(); l.sort_unstable(); l };
    assert!(all.len() >= 7, "{}", all.len());
    assert_eq!(r.post("/api/do/play", json!({"ids": [all[0]]})).await.code, 200);
    assert_eq!(r.post("/api/do/volume", json!({"to": 37})).await.code, 200);
    let party = r.post("/api/remote/party", json!({"on": true})).await.json();
    let code = party["code"].clone();
    assert_eq!(r.post("/api/remote/party", json!({"on": true})).await.json()["code"], code, "再打開一次還是同一組");
    let enter = async |head: &str| send(r.phone, "POST", "/pair", head, &json!({"code": code}).to_string()).await;
    let mut who = Vec::new();
    for _ in 0..2 {
        let reply = enter("").await;
        assert_eq!(reply.code, 200, "同一組碼可以很多人用");
        who.push(format!("Cookie: {}\r\n", reply.header("set-cookie").unwrap().split(';').next().unwrap()));
    }
    // 自己的手機掃了也沒關係，還是原來能做的事
    let own = enter(&control).await;
    assert!(own.code == 200 && own.header("set-cookie").is_none());
    assert_eq!(r.ask(&control, "POST", "/api/do/volume", json!({"to": 37})).await.code, 200);
    let v = r.get("/api/remote").await.json();
    assert_eq!((v["phones"].as_array().unwrap().len(), &v["party"], &v["guests"]), (1, &json!(true), &json!(2)));

    let may = ["/ws", "/cover/{name}", "/api/search", "/api/queue"];
    let phone_list = phone_routes(&r, album, list, tag, person, &cover);
    let (a, b) = (&who[0], &who[1]);
    assert!(r.ask(a, "GET", "/", Value::Null).await.body.windows(9).any(|w| w == b"/guest.js"));
    for path in ["/guest.js", "/guest.css", "/look.js", "/lang-ja.js", "/icon.svg", "/api/queue", "/api/search?q=%E6%9B%B2"] {
        assert_eq!(r.ask(a, "GET", path, Value::Null).await.code, 200, "{path}");
    }
    for (m, route, path, b, _) in &phone_list {
        if !may.contains(route) && *route != "/api/guest/add" {
            assert_eq!(r.ask(a, m, path, b.clone()).await.code, 401, "{m} {path}");
        }
    }
    for action in ["play", "toggle", "next", "prev", "seek", "goto", "volume", "clear", "add", "move", "remove", "undo", "like", "sleep", "radio", "radio_off", "shuffle", "repeat", "output", "auto"] {
        assert_eq!(r.ask(a, "POST", &format!("/api/do/{action}"), json!({"to": 1, "id": all[1], "ids": [all[1]], "on": true, "mode": "all"})).await.code, 401, "{action}");
    }
    let mut checked = 0;
    for (route, ..) in every_route() {
        let path = route.replace("{kind}", "album").replace("{id}", "1").replace("{job}", "1").replace("{action}", "toggle").replace("{code}", "AAAAAAAA").replace("{name}", "x");
        for m in ["GET", "POST", "PUT", "DELETE"] {
            if m == "GET" && (route == "/" || may.contains(&route.as_str())) || m == "POST" && route == "/api/guest/add" {
                continue;
            }
            let code = r.ask(a, m, &path, if m == "POST" { json!({}) } else { Value::Null }).await.code;
            assert!(code == 401 || code == 404 && route == "/stream/{id}", "{m} {path} {code}");
            checked += 1;
        }
    }
    assert!(checked > 400, "{checked}");

    // 排在最後面；已經在排的不重複；一個人最多五首，別人還可以點
    let ask = async |who: &str, id: i64| r.ask(who, "POST", "/api/guest/add", json!({"id": id})).await.code;
    assert_eq!((ask(a, all[1]).await, ask(b, all[1]).await, ask(a, 999_999).await), (200, 409, 404));
    for id in &all[2..6] {
        assert_eq!(ask(a, *id).await, 200);
    }
    assert_eq!((ask(a, all[6]).await, ask(b, all[6]).await), (409, 200));
    assert_eq!(r.ask(a, "POST", "/api/guest/add", json!({"id": "x"})).await.code, 400);
    assert_eq!((r.app.player.queue(), r.app.player.state()["volume"].as_f64()), ((all[..7].to_vec(), 0), Some(37.0)));
    // 播過了就能再點
    assert_eq!(r.post("/api/do/goto", json!({"index": 3})).await.code, 200);
    assert_eq!(ask(a, all[1]).await, 200);

    // 不存進資料庫
    let kept = lib::kv_get(&lib::connect(&r._dir.path().join("資料/library.db")).unwrap(), "remote").unwrap();
    assert_eq!(kept["phones"].as_array().unwrap().len(), 1);
    // 收回：連著的馬上斷，碼也不能再用；自己的手機照舊
    let mut live = socket_at(&r, a, "/ws").await;
    assert_eq!(r.post("/api/remote/party", json!({"on": false})).await.json()["guests"], 0);
    let _ = timeout(Duration::from_secs(5), live.read_to_end(&mut Vec::new())).await.expect("沒有切斷");
    assert_eq!((ask(a, all[0]).await, ask(b, all[0]).await, enter("").await.code), (401, 401, 403));
    assert_eq!(r.ask(&control, "GET", "/api/queue", Value::Null).await.code, 200);
    // 下一次是新的碼；猜錯太多次的裝置不收，舊的客人也不會回來
    let new = r.post("/api/remote/party", json!({"on": true})).await.json()["code"].clone();
    assert_ne!(new, code);
    assert_eq!(ask(a, all[0]).await, 401);
    // 關掉手機遙控也是收回
    assert_eq!(r.post("/api/remote", json!({"on": false})).await.code, 200);
    assert_eq!(r.get("/api/remote").await.json()["party"], false);
    r.stop().await;
}

/// 只顯示正在播的螢幕：看得到這幾樣，其他路由和沒有配對的一樣；從電腦開關時馬上生效，沒有動到別台手機。
#[tokio::test]
async fn a_screen_can_only_look() {
    let r = rig!(few);
    let (album, list, tag, person, cover) = rich(&r).await;
    let _ = std::fs::create_dir_all(r._dir.path().join("資料/covers"));
    let id = r.ids["曲1"];
    let see = |s: &Value, n: i64| s["phones"].as_array().unwrap().iter().find(|p| p["id"] == n).unwrap().clone();
    // 用螢幕的配對碼配對：從頭到尾都沒有控制權
    let code = r.post("/api/remote/invite", json!({"screen": true})).await.json()["code"].clone();
    let reply = send(r.phone, "POST", "/pair", "User-Agent: Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) Version/15.6 Safari/605.1.15\r\n", &json!({"code": code, "pad": true}).to_string()).await;
    let born = format!("Cookie: {}\r\n", reply.header("set-cookie").unwrap().split(';').next().unwrap());
    let p = r.get("/api/remote").await.json()["phones"][0].clone();
    assert_eq!((&p["name"], &p["screen"], &p["play"]), (&json!("iPad"), &json!(true), &json!(false)));
    // 下一組配對碼是給手機的，不會跟著變成螢幕
    let (phone, control) = r.pair(&["play", "download", "lists"]).await;
    assert_eq!(see(&r.get("/api/remote").await.json(), phone)["screen"], false);
    // 權限全開的手機改成螢幕：連著的馬上斷，拿過的音檔網址也沒用
    let (other, turned) = r.pair(&["play", "download", "lists"]).await;
    let url = r.stream(&turned, "曲1", json!({})).await["url"].clone();
    let mut live = socket_at(&r, &turned, "/ws").await;
    assert_eq!(see(&r.post("/api/remote/allow", json!({"id": other, "screen": true})).await.json(), other), {
        let mut p = see(&r.get("/api/remote").await.json(), other);
        (p["screen"], p["play"], p["download"], p["lists"]) = (json!(true), json!(false), json!(false), json!(false));
        p
    });
    let _ = timeout(Duration::from_secs(5), live.read_to_end(&mut Vec::new())).await.expect("沒有切斷");
    assert_eq!(r.fetch(&url, "").await.code, 404);
    // 已經是螢幕的，不能再加別的權限
    assert_eq!(see(&r.post("/api/remote/allow", json!({"id": other, "play": true})).await.json(), other)["play"], false);

    let shows = ["/ws", "/cover/{name}", "/api/ext/{kind}/{id}"];
    let phone_list = phone_routes(&r, album, list, tag, person, &cover);
    assert_eq!(r.post("/api/do/play", json!({"ids": [id]})).await.code, 200);
    assert_eq!(r.post("/api/do/volume", json!({"to": 37})).await.code, 200);
    let mut checked = 0;
    for who in [&born, &turned] {
        assert!(r.ask(who, "GET", "/", Value::Null).await.body.windows(10).any(|w| w == b"/screen.js"));
        for path in ["/screen.js", "/screen.css", "/air.js", "/look.js", "/lang-ja.js", "/lang.css", "/icon.svg"] {
            assert_eq!(r.ask(who, "GET", path, Value::Null).await.code, 200, "{path}");
        }
        for kind in ["lyrics", "song"] {
            assert_eq!(r.ask(who, "GET", &format!("/api/ext/{kind}/{id}"), Value::Null).await.code, 200);
        }
        assert_eq!(r.ask(who, "GET", &format!("/api/ext/album/{album}"), Value::Null).await.code, 200);
        assert_eq!(r.ask(who, "GET", &format!("/cover/{cover}_l.jpg"), Value::Null).await.code, 404, "過了權限，只是沒有這張");
        for (m, route, path, b, _) in &phone_list {
            if !shows.contains(route) {
                assert_eq!(r.ask(who, m, path, b.clone()).await.code, 401, "{m} {path}");
            }
        }
        for path in [format!("/api/ext/person/{person}"), "/api/ext/work/x".into(), "/phone.js".into(), "/phone-sw.js".into(), "/app.js".into()] {
            assert_eq!(r.ask(who, "GET", &path, Value::Null).await.code, 401, "{path}");
        }
        for action in ["play", "toggle", "next", "prev", "seek", "goto", "volume", "clear", "add", "move", "remove", "undo", "like", "sleep", "radio", "radio_off", "shuffle", "repeat", "output", "auto"] {
            assert_eq!(r.ask(who, "POST", &format!("/api/do/{action}"), json!({"to": 1, "id": id, "ids": [id], "on": true, "mode": "all"})).await.code, 401, "{action}");
        }
        assert_eq!(r.ask(who, "POST", "/pair", json!({"code": "AAAAAAAA"})).await.code, 401, "不能自己換成別的權限");
        // 原始碼裡的每一條路由，不論哪一種方法
        for (route, ..) in every_route() {
            let path = route.replace("{kind}", "album").replace("{id}", "1").replace("{job}", "1").replace("{action}", "toggle");
            for m in ["GET", "POST", "PUT", "DELETE"] {
                if route == "/" && m == "GET" || shows.contains(&route.as_str()) && m == "GET" {
                    continue;
                }
                let code = r.ask(who, m, &path, if m == "POST" { json!({}) } else { Value::Null }).await.code;
                assert!(matches!(code, 401 | 404) && (code == 401 || route == "/stream/{id}"), "{m} {path} {code}");
                checked += 1;
            }
        }
        assert_eq!(r.ask(who, "GET", "/api/zone/ws", Value::Null).await.code, 401);
        // 即時連線看得到正在播的；往裡面送東西沒有作用
        let mut s = socket_at(&r, who, "/ws").await;
        let first = frame(&mut s).await;
        assert_eq!((&first["type"], &first["state"]["track"]["title"]), (&json!("state"), &json!("曲1")));
        s.write_all(&[0x81, 0x84, 0, 0, 0, 0, b'n', b'e', b'x', b't']).await.unwrap();
    }
    assert!(checked > 400, "{checked}");
    let now = r.app.player.state();
    assert_eq!((now["volume"].as_f64(), r.app.player.queue().0, r.app.player.queue().1), (Some(37.0), vec![id], 0), "什麼都沒有被動到");
    // 開頭是手機時送的、內容慢慢來：送完之前變成螢幕了，不能生效
    let (late, slow) = r.pair(&[]).await;
    let mut s = TcpStream::connect(("127.0.0.1", r.phone)).await.unwrap();
    s.write_all(format!("POST /api/do/volume HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nContent-Type: application/json\r\n{slow}Content-Length: 9\r\n\r\n", r.phone).as_bytes()).await.unwrap();
    sleep(Duration::from_millis(200)).await;
    assert_eq!(r.post("/api/remote/allow", json!({"id": late, "screen": true})).await.code, 200);
    let _ = s.write_all(b"{\"to\":99}").await;
    sleep(Duration::from_millis(200)).await;
    assert_eq!(r.app.player.state()["volume"].as_f64(), Some(37.0));

    // 別台手機照舊
    assert_eq!(r.ask(&control, "POST", "/api/do/volume", json!({"to": 40})).await.code, 200);
    assert_eq!(r.ask(&control, "POST", "/api/stream", json!({"id": id})).await.code, 200);
    assert_eq!(r.ask(&control, "GET", "/api/phone", Value::Null).await.json()["lists"], true);
    // 存的內容：螢幕沒有 control，0.10 只認 control，退回去時它就是沒有配對
    let kept = {
        let db = lib::connect(&r._dir.path().join("資料/library.db")).unwrap();
        lib::kv_get(&db, "remote").unwrap()
    };
    for p in kept["phones"].as_array().unwrap() {
        let can: Vec<&str> = p["can"].as_array().unwrap().iter().map(|c| c.as_str().unwrap()).collect();
        assert_eq!(can.contains(&"control"), p["id"] == phone, "{can:?}");
    }
    // 關掉就變回原來的手機；撤銷和手機一樣
    let back = see(&r.post("/api/remote/allow", json!({"id": other, "screen": false})).await.json(), other);
    assert_eq!((&back["screen"], &back["play"], &back["lists"]), (&json!(false), &json!(true), &json!(true)));
    assert_eq!(r.ask(&turned, "POST", "/api/do/volume", json!({"to": 41})).await.code, 200);
    let mut s = socket_at(&r, &born, "/ws").await;
    assert_eq!(r.post("/api/remote/revoke", json!({"id": p["id"]})).await.code, 200);
    let _ = timeout(Duration::from_secs(5), s.read_to_end(&mut Vec::new())).await.expect("沒有切斷");
    assert_eq!(r.ask(&born, "GET", &format!("/api/ext/lyrics/{id}"), Value::Null).await.code, 401);
    r.stop().await;
}

/// 手機拿到的任何內容、任何錯誤，都不能有檔案放在哪裡。
#[tokio::test]
async fn phones_never_see_where_files_are() {
    let r = rig!(|d: &Path| {
        few(d);
        make(&d.join("專輯 [Hi-Res]/曲1.flac"), 6.0, 300, &[("title", "曲1b"), ("album", "專輯"), ("artist", "歌手"), ("track", "1")]);
        make(&d.join("散曲/沒有標籤.flac"), 6.0, 300, &[]);
        ffmpeg(&["-f", "lavfi", "-i", "sine=300:d=15", "-ac", "2"], &d.join("整軌/全.flac"));
        std::fs::write(d.join("整軌/全.cue"), "FILE \"全.wav\" WAVE\nTRACK 01 AUDIO\nTITLE \"一\"\nINDEX 01 00:00:00\nTRACK 02 AUDIO\nTITLE \"二\"\nINDEX 01 00:05:00\n").unwrap();
    });
    let (album, list, tag, person, cover) = rich(&r).await;
    let (a, who) = r.pair(&["play", "download"]).await;
    let home = r._dir.path().to_str().unwrap().to_string();
    let clean = |what: &str, b: &[u8]| {
        let t = String::from_utf8_lossy(b);
        for bad in ["秘密資料夾", "資料/", "\"path\"", "\"folder", "library.db", home.as_str()] {
            assert!(!t.contains(bad), "{what} 有 {bad}：{t}");
        }
    };
    let mut ws = {
        let mut s = TcpStream::connect(("127.0.0.1", r.phone)).await.unwrap();
        s.write_all(format!("GET /ws HTTP/1.1\r\nHost: 127.0.0.1:{}\r\n{who}Connection: Upgrade\r\nUpgrade: websocket\r\nSec-WebSocket-Version: 13\r\nSec-WebSocket-Key: AAAAAAAAAAAAAAAAAAAAAA==\r\n\r\n", r.phone).as_bytes()).await.unwrap();
        s
    };
    let heard = tokio::spawn(async move {
        let mut all = Vec::new();
        let _ = ws.read_to_end(&mut all).await;
        all
    });
    let keys: Vec<Value> = r.ask(&who, "POST", "/api/keys", json!({"ids": r.ids.values().collect::<Vec<_>>()})).await.json().as_object().unwrap().values().map(|k| json!([k, ""])).collect();
    // 正常、檔案不見了、連資料庫都壞了
    for state in 0..3 {
        if state == 1 {
            // 正在播或轉檔的檔案，在 Windows 上要等放開才刪得掉
            assert_eq!(r.ask(&who, "POST", "/api/do/clear", json!({})).await.code, 200);
            for d in ["專輯", "整軌"].map(|d| r.music.join(d)) {
                until("刪掉", async || std::fs::remove_dir_all(&d).is_ok() || !d.exists()).await;
            }
        }
        if state == 2 {
            assert_eq!(r.post("/api/scan", json!({})).await.code, 200);
            until("掃完", async || r.app.scan_state()["running"] == false).await;
            assert_eq!(r.post("/api/folders", json!({"folders": []})).await.code, 200);
            until("掃完", async || r.app.scan_state()["running"] == false).await;
        }
        for t in ["曲1", "二", "沒有標籤"] {
            let id = r.ids[t];
            for (path, b) in [("/api/do/play", json!({"ids": [id]})), ("/api/do/add", json!({"ids": [id]})), ("/api/do/radio", json!({"track": id})), ("/api/do/radio_off", json!({})), ("/api/do/next", json!({})), ("/api/stream", json!({"id": id})), ("/api/stream", json!({"id": id, "download": true, "quality": "low"})),
                              ("/api/keys", json!({"ids": [id]})), ("/api/offline", json!({"songs": keys})), ("/api/zones/move", json!({"from": "computer", "to": a})), ("/api/zones/move", json!({"from": a, "to": "computer"})), ("/api/do/output", json!({"device": "/etc/x"})), ("/api/do/play", json!({"list": list}))] {
                let x = r.ask(&who, "POST", path, b).await;
                clean(path, &x.body);
                if path == "/api/stream" && x.code == 200 {
                    let f = r.fetch(&x.json()["url"], "bytes=0-9").await;
                    clean("串流的標頭", f.head.as_bytes());
                }
            }
            sleep(Duration::from_millis(400)).await;
            clean("ext", &r.ask(&who, "GET", &format!("/api/ext/lyrics/{id}"), Value::Null).await.body);
        }
        for (m, _, path, b, _) in phone_routes(&r, album, list, tag, person, &cover) {
            clean(&path, &r.ask(&who, m, &path, b).await.body);
        }
        // 看不懂的內容
        for path in ["/api/rows?ids=x", "/api/ids?list=x", "/api/ids?kind=%2Fetc", "/api/stats?from=x", "/api/tracks?limit=x", "/api/pl/..%2F..%2Flibrary.db", "/cover/..%2Flibrary.db", "/api/ext/work/..%2F..", "/api/people?role=%27", "/api/%00"] {
            let x = r.ask(&who, "GET", path, Value::Null).await;
            clean(path, &x.body);
            assert!(x.code < 500, "{path} {}", x.code);
        }
    }
    r.stop().await;
    clean("即時連線", &heard.await.unwrap());
}

/// 只有遙控權限的手機，不能一直把佇列加倍，把電腦的記憶體用完。
#[tokio::test]
async fn a_phone_cannot_grow_the_queue_without_end() {
    let r = rig!(few);
    let (_, who) = r.pair(&[]).await;
    assert_eq!(r.ask(&who, "POST", "/api/do/play", json!({"kind": "all"})).await.code, 200);
    for _ in 0..19 {
        r.ask(&who, "POST", "/api/do/add", json!({"queue": true})).await;
    }
    let n = r.app.player.queue().0.len();
    assert!(n <= 200_000, "{n} 首");
    // 一般的加入不受影響
    assert_eq!(r.ask(&who, "POST", "/api/do/clear", json!({})).await.code, 200);
    assert_eq!(r.ask(&who, "POST", "/api/do/add", json!({"kind": "all"})).await.code, 200);
    assert_eq!(r.app.player.queue().0.len(), 3);
    r.stop().await;
}

/// 連接埠可以改；占不到時維持原樣，重新啟動後記得。
#[tokio::test]
async fn the_port_can_be_changed() {
    let r = rig!(few);
    let (_, who) = r.pair(&[]).await;
    for bad in [json!({"port": 80}), json!({"port": 70000}), json!({"port": "7475"}), json!({})] {
        assert_eq!(r.post("/api/remote/port", bad.clone()).await.code, 400, "{bad}");
    }
    let taken = TcpListener::bind("0.0.0.0:0").await.unwrap();
    let (busy, old) = (taken.local_addr().unwrap().port(), r.phone);
    let no = r.post("/api/remote/port", json!({"port": busy})).await;
    assert_eq!((no.code, no.json()["error"].clone()), (409, json!(format!("連接埠 {busy} 已被使用"))));
    assert_eq!(r.post("/api/remote/port", json!({"port": r.port})).await.code, 409, "本機介面自己的");
    assert_eq!(r.ask(&who, "GET", "/api/phone", Value::Null).await.code, 200, "占不到時手機不能斷");
    assert_eq!(r.get("/api/remote").await.json()["port"], old);
    // 讓出來之後再試一次就好
    drop(taken);
    let v = r.post("/api/remote/port", json!({"port": busy})).await.json();
    assert_eq!((&v["port"], &v["wanted"], v["phones"].as_array().unwrap().len()), (&json!(busy), &json!(busy), 1));
    assert_eq!(send(busy, "GET", "/api/phone", &who, "").await.code, 200, "配對還在");
    assert!(TcpStream::connect(("127.0.0.1", old)).await.is_err(), "舊的要關掉");
    // 關掉再開，被占走時改用下一個，並說得出原因
    assert_eq!(r.post("/api/remote", json!({"on": false})).await.code, 200);
    let taken = TcpListener::bind(("0.0.0.0", busy)).await.unwrap();
    let v = r.post("/api/remote", json!({"on": true})).await.json();
    assert_eq!(v["wanted"], busy);
    assert_ne!(v["port"], busy);
    drop(taken);
    // 手機看不到也改不了
    for (m, p) in [("POST", "/api/remote/port"), ("GET", "/api/remote/away")] {
        assert_eq!(send(v["port"].as_u64().unwrap() as u16, m, p, &who, if m == "POST" { "{}" } else { "" }).await.code, 404);
    }
    let steps = r.get("/api/remote/away").await.json()["steps"].clone();
    assert_eq!((&steps[0]["what"], &steps[0]["ok"]), (&json!("連接埠"), &json!(true)));
    r.stop().await;
}

/// 手機改播放清單要另外開；開了也只能做准許的那幾樣。
#[tokio::test]
async fn phones_change_lists_only_when_allowed() {
    let r = rig!(few);
    let (one, two) = (r.ids["曲1"], r.ids["曲2"]);
    let list = r.post("/api/pl", json!({"name": "通勤", "add": {"ids": [one]}})).await.json()["id"].clone();
    let at = format!("/api/pl/{list}");
    let (id, who) = r.pair(&["play", "download"]).await;
    assert_eq!(r.ask(&who, "GET", "/api/phone", Value::Null).await.json()["lists"], false);
    for (path, b) in [("/api/pl", json!({"name": "新的"})), (at.as_str(), json!({"add": {"ids": [two]}})), ("/api/pl/later", json!({"ids": [two]}))] {
        assert_eq!(send(r.phone, "POST", path, "", &b.to_string()).await.code, 401, "{path}");
        assert_eq!(r.ask(&who, "POST", path, b).await.code, 403, "{path}");
    }
    assert_eq!(r.post("/api/remote/allow", json!({"id": id, "lists": true})).await.json()["phones"][0]["lists"], true);
    assert_eq!(r.ask(&who, "POST", &at, json!({"add": {"ids": [two]}})).await.json()["added"], 1);
    let items = r.get(&at).await.json()["items"].clone();
    assert_eq!(items.as_array().unwrap().len(), 2);
    assert_eq!(r.ask(&who, "POST", &at, json!({"remove": [items[0]]})).await.code, 200);
    assert_eq!(r.get(&at).await.json()["ids"], json!([two]));
    assert_eq!(r.ask(&who, "POST", &at, json!({"restore": [items[0]]})).await.code, 200);
    assert_eq!(r.ask(&who, "POST", "/api/pl/later", json!({"ids": [one]})).await.json()["added"], 1);
    assert_eq!(r.ask(&who, "POST", "/api/pl", json!({"name": "新的", "add": {"ids": [one]}})).await.code, 200);
    // 其他的改法一律不行，混在准許的裡面也一樣
    for b in [json!({"delete": true}), json!({"delete": false}), json!({"sort": "title"}), json!({"order": []}), json!({"rule": {}}), json!({"add": {"ids": [one]}, "delete": true})] {
        assert_eq!(r.ask(&who, "POST", &at, b.clone()).await.code, 403, "{b}");
    }
    assert_eq!(r.ask(&who, "POST", "/api/pl", json!({"name": "智慧", "rule": {}})).await.code, 403);
    for path in ["/api/pl/import", "/api/pl/preview", "/api/tags"] {
        assert!([404, 405].contains(&r.ask(&who, "POST", path, json!({})).await.code), "{path}");
    }
    assert_eq!(r.post("/api/remote/allow", json!({"id": id, "lists": false})).await.code, 200);
    assert_eq!(r.ask(&who, "POST", &at, json!({"add": {"ids": [two]}})).await.code, 403, "收回後立刻不行");
    r.stop().await;
}

/// 改名、換順序、貼標籤也在「清單」這個權限裡；刪掉整份、改條件、動標籤本身都不行，混在准許的裡面也一樣。
#[tokio::test]
async fn phones_tidy_lists_but_never_delete_them() {
    let r = rig!(few);
    let (one, two, three) = (r.ids["曲1"], r.ids["曲2"], r.ids["曲3"]);
    let (album, _, tag, person, _) = rich(&r).await;
    // 同一首出現兩次
    let list = r.post("/api/pl", json!({"name": "通勤", "add": {"ids": [one, two, one, three]}})).await.json()["id"].clone();
    let smart = r.post("/api/pl", json!({"name": "智慧", "rule": {"all": true, "rules": [], "sort": "title", "desc": false, "limit": null}})).await.json()["id"].clone();
    assert!(list.is_i64() && smart.is_i64());
    let (at, wise, label) = (format!("/api/pl/{list}"), format!("/api/pl/{smart}"), format!("/api/tags/{tag}"));
    let look = async || (r.get("/api/pl").await.json(), r.get(&at).await.json(), r.get(&wise).await.json()["rule"].clone(), r.get("/api/tags").await.json());
    let i: Vec<i64> = serde_json::from_value(r.get(&at).await.json()["items"].clone()).unwrap();
    let good = [(&at, json!({"name": "上班"})), (&at, json!({"move": [i[2]], "before": i[0]})), (&wise, json!({"name": "聰明"})), (&label, json!({"kind": "track", "ids": [one], "on": true})), (&label, json!({"kind": "album", "ids": [album], "on": true})), (&label, json!({"kind": "person", "ids": [person], "on": true}))];
    let before = look().await;
    let (_, none) = r.pair(&["play", "download"]).await;
    let (_, who) = r.pair(&["lists"]).await;
    for (path, b) in &good {
        assert_eq!(send(r.phone, "POST", path, "", &b.to_string()).await.code, 401, "{path} {b}");
        assert_eq!(r.ask(&none, "POST", path, b.clone()).await.code, 403, "{path} {b}");
    }
    let rule = json!({"all": true, "rules": [], "sort": "added", "desc": true, "limit": 3});
    let bad = [
        (&at, json!({"delete": true})), (&at, json!({"name": "改", "delete": true})), (&at, json!({"move": [i[0]], "before": null, "delete": true})), (&at, json!({"order": [i[1], i[0]]})), (&at, json!({"move": [i[0]], "order": [i[1]]})), (&at, json!({"sort": "title"})),
        // 一次只做一件事：不能有一半沒做卻說成功
        (&at, json!({"name": "改", "move": [i[0]]})), (&at, json!({"add": {"ids": [one]}, "remove": [i[0]]})),
        (&wise, json!({"rule": rule})), (&wise, json!({"name": "改", "rule": rule})), (&wise, json!({"delete": true})),
        (&label, json!({"delete": true})), (&label, json!({"name": "改"})), (&label, json!({"kind": "track", "ids": [one], "name": "改"})), (&label, json!({"kind": "track", "ids": [one], "delete": true})),
    ];
    for (path, b) in &bad {
        for h in [&none, &who] {
            assert_eq!(r.ask(h, "POST", path, b.clone()).await.code, 403, "{path} {b}");
        }
    }
    for (path, b) in [("/api/tags", json!({"name": "新標籤"})), ("/api/pl/import", json!({})), ("/api/edit", json!({})), ("/api/pl/batch/1", json!({"undo": true}))] {
        assert!([404, 405].contains(&r.ask(&who, "POST", path, b).await.code), "{path}");
    }
    assert_eq!(look().await, before, "拒絕的一樣都不能動到");
    for (path, b) in &good {
        assert_eq!(r.ask(&who, "POST", path, b.clone()).await.code, 200, "{path} {b}");
    }
    let v = r.get(&at).await.json();
    assert_eq!((&v["name"], &v["ids"], &v["items"]), (&json!("上班"), &json!([one, one, two, three]), &json!([i[2], i[0], i[1], i[3]])));
    let v = r.get(&wise).await.json();
    assert_eq!((&v["name"], &v["rule"]), (&json!("聰明"), &before.2));
    let t = r.get(&label).await.json();
    assert_eq!((&t["ids"], &t["albums"][0]["id"], &t["people"][0]["id"]), (&json!([one]), &json!(album), &json!(person)));
    // 移回原處就是復原；移到最後；對方不在這份清單裡時不能亂放
    assert_eq!(r.ask(&who, "POST", &at, json!({"move": [i[2]], "before": i[3]})).await.code, 200);
    assert_eq!(r.get(&at).await.json()["items"], json!(i));
    assert_eq!(r.ask(&who, "POST", &at, json!({"move": [i[0]], "before": null})).await.code, 200);
    assert_eq!(r.get(&at).await.json()["items"], json!([i[1], i[2], i[3], i[0]]));
    assert_eq!(r.ask(&who, "POST", &at, json!({"move": [i[1]], "before": 999_999})).await.code, 409);
    assert_eq!(r.ask(&who, "POST", &wise, json!({"move": [i[1]], "before": null})).await.code, 400);
    // 撕掉
    for (k, id) in [("track", one), ("album", album), ("person", person)] {
        assert_eq!(r.ask(&who, "POST", &label, json!({"kind": k, "ids": [id], "on": false})).await.code, 200);
    }
    let t = r.get(&label).await.json();
    assert_eq!((&t["name"], &t["n"]), (&json!("標籤"), &json!(0)));
    r.stop().await;
}

/// 電腦和兩支手機同時改同一份清單，各拿著已經過時的畫面：加的一首不丟、不重複，拿掉的不會回來。
#[tokio::test]
async fn a_list_changed_from_everywhere_loses_nothing() {
    use std::collections::{BTreeMap, BTreeSet};
    let r = rig!(few);
    let songs: Vec<i64> = ["曲1", "曲2", "曲3"].iter().map(|t| r.ids[*t]).collect();
    let list = r.post("/api/pl", json!({"name": "一起改", "add": {"ids": (0..30).map(|n| songs[n % 3]).collect::<Vec<_>>()}})).await.json()["id"].clone();
    let at = format!("/api/pl/{list}");
    let first: Vec<i64> = serde_json::from_value(r.get(&at).await.json()["items"].clone()).unwrap();
    let hands = [String::new(), r.pair(&["lists"]).await.1, r.pair(&["lists"]).await.1];
    let mut all = tokio::task::JoinSet::new();
    for (n, who) in hands.into_iter().enumerate() {
        let port = if who.is_empty() { r.port } else { r.phone };
        let (at, songs) = (at.clone(), songs.clone());
        // 每一邊只拿掉自己分到的，最後才算得出該剩幾首
        let mut mine: Vec<i64> = first.iter().skip(n).step_by(3).copied().collect();
        all.spawn(async move {
            let mut rng = fastrand::Rng::with_seed(71 + n as u64);
            let (mut seen, mut added, mut gone) = (Vec::<i64>::new(), 0, BTreeSet::new());
            for turn in 0..60 {
                if turn % 7 == 0 {
                    seen = serde_json::from_value(send(port, "GET", &at, &who, "").await.json()["items"].clone()).unwrap();
                }
                let b = match rng.u32(0..10) {
                    0..=5 => json!({"move": [seen[rng.usize(..seen.len())]], "before": if rng.u32(0..6) == 0 { Value::Null } else { json!(seen[rng.usize(..seen.len())]) }}),
                    6 | 7 => { added += 1; json!({"add": {"ids": [songs[rng.usize(..3)]]}, "dup": "all"}) }
                    8 if !mine.is_empty() => { let x = mine.swap_remove(rng.usize(..mine.len())); gone.insert(x); json!({"remove": [x]}) }
                    _ => match gone.pop_first() { Some(x) => json!({"restore": [x]}), None => continue },
                };
                let x = send(port, "POST", &at, &who, &b.to_string()).await;
                assert_eq!(x.code, 200, "{b} {}", String::from_utf8_lossy(&x.body));
            }
            (added, gone)
        });
    }
    let (mut added, mut gone) = (0, BTreeSet::new());
    while let Some(x) = all.join_next().await {
        let (a, g) = x.unwrap();
        added += a;
        gone.extend(g);
    }
    let v = r.get(&at).await.json();
    let (items, ids): (Vec<i64>, Vec<i64>) = (serde_json::from_value(v["items"].clone()).unwrap(), serde_json::from_value(v["ids"].clone()).unwrap());
    let set: BTreeSet<i64> = items.iter().copied().collect();
    assert_eq!(set.len(), items.len(), "同一項出現兩次");
    assert!(added > 10 && !gone.is_empty(), "{added} {gone:?}");
    assert_eq!(items.len(), first.len() + added - gone.len());
    assert!(first.iter().all(|i| set.contains(i) != gone.contains(i)));
    // 項目和歌的對應沒有錯開
    let of: BTreeMap<i64, i64> = items.iter().copied().zip(ids).collect();
    assert!(first.iter().enumerate().all(|(n, i)| of.get(i).is_none_or(|t| *t == songs[n % 3])));
    r.stop().await;
}

/// 手機可以換電腦佇列的順序。手機看到的位置過時了，就照那兩首歌來放；找不到時不動。
#[tokio::test]
async fn phones_move_songs_in_the_computers_queue() {
    let r = rig!(few);
    let (one, two, three) = (r.ids["曲1"], r.ids["曲2"], r.ids["曲3"]);
    let (_, who) = r.pair(&[]).await;
    let queue = async |b: Value| assert_eq!(r.post("/api/do/play", b).await.code, 200);
    let shift = async |b: Value| r.ask(&who, "POST", "/api/do/move", b).await.code;
    let now = || r.app.player.queue();
    queue(json!({"ids": [one, two, one, three], "start": two})).await;
    assert_eq!(send(r.phone, "POST", "/api/do/move", "", "{}").await.code, 401);
    // 第二個曲1移到最前面，正在播的還是曲2
    assert_eq!(shift(json!({"index": 2, "id": one, "to": 0, "before": one})).await, 200);
    assert_eq!(now(), (vec![one, one, two, three], 2));
    assert_eq!(shift(json!({"index": 0, "id": one, "to": 4, "before": null})).await, 200);
    assert_eq!(now(), (vec![one, two, three, one], 1));
    // 電腦先拿掉了第一首：手機還以為曲3在第 2 個、曲2在第 1 個
    assert_eq!(r.post("/api/do/remove", json!({"index": 0, "id": one})).await.code, 200);
    assert_eq!(shift(json!({"index": 2, "id": three, "to": 1, "before": two})).await, 200);
    assert_eq!(now(), (vec![three, two, one], 1));
    assert_eq!(shift(json!({"index": 0, "id": three, "to": 1, "before": 999_999})).await, 409);
    assert_eq!(now(), (vec![three, two, one], 1));
    // 沿用現有的復原
    assert_eq!(r.ask(&who, "POST", "/api/do/undo", json!({})).await.code, 200);
    assert_eq!(now(), (vec![two, three, one], 0));
    // 其他整理佇列的動作還是只有電腦能用
    for a in ["switch", "auto", "taste", "mute"] {
        assert_eq!(r.ask(&who, "POST", &format!("/api/do/{a}"), json!({"id": 1, "on": true, "v": -1})).await.code, 403, "{a}");
    }
    r.stop().await;
}

/// 打錯太多次之後，照著電腦畫面打對也不算：要說得出原因，換了新的碼就好。
#[tokio::test]
async fn too_many_wrong_codes_say_why() {
    let r = rig!(few);
    let invite = async || r.post("/api/remote/invite", json!({})).await.json()["code"].clone();
    let pair = async |code: Value| { let x = send(r.phone, "POST", "/pair", "", &json!({"code": code}).to_string()).await; (x.code, x.json()["error"].as_str().unwrap_or_default().to_string()) };
    let code = invite().await;
    for _ in 0..4 {
        assert_eq!(pair(json!("AAAAAAAA")).await, (403, "配對碼不正確或已過期".into()));
    }
    assert!(pair(json!("AAAAAAAA")).await.1.starts_with("打錯太多次"));
    let (n, why) = pair(code).await;
    assert!(n == 403 && why.starts_with("打錯太多次"), "{why}");
    assert_eq!(pair(invite().await).await.0, 200);
}
