//! 整個程式播 SACD 的 ISO：掃描、換歌、拉進度、畫面說明、手機、網路播放機、音量與波形。
mod common;
#[path = "common/sacd.rs"]
mod maker;
#[path = "common/dst_encoder.rs"]
mod encoder;
use maker::{song, Disc, How, Tone};
use rondo_core::server::{App, Config};
use serde_json::{json, Value};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::time::sleep;

struct Rig {
    app: Arc<App>,
    port: u16,
    task: tokio::task::JoinHandle<Result<(), String>>,
    dir: tempfile::TempDir,
    iso: PathBuf,
}

async fn ask(port: u16, method: &str, path: &str, extra: &str, b: Value) -> (u16, String, Vec<u8>) {
    let body = if b.is_null() { String::new() } else { b.to_string() };
    let mut s = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
    s.write_all(format!("{method} {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nContent-Type: application/json\r\n{extra}Content-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).as_bytes()).await.unwrap();
    let mut all = Vec::new();
    s.read_to_end(&mut all).await.unwrap();
    let cut = all.windows(4).position(|w| w == b"\r\n\r\n").unwrap();
    let head = String::from_utf8_lossy(&all[..cut]).to_lowercase();
    (head[9..12].parse().unwrap(), head, all[cut + 4..].to_vec())
}

impl Rig {
    async fn new(d: &Disc) -> Option<Self> {
        let mpv = common::mpv()?;
        let dir = tempfile::Builder::new().prefix("碟").tempdir().unwrap();
        let iso = dir.path().join("音樂/某張 SACD/碟 #1.iso");
        let frames = Tone::new(440.0, 1000.0, 0.4).frames(d.frames());
        let coded = if d.how == How::Dst { frames.iter().enumerate().map(|(i, f)| maker::Coded { dst: true, data: encoder::encode(f, 2, i as u64) }).collect() } else { maker::plain(&frames) };
        maker::write(&iso, &maker::iso(d, &coded));
        let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = l.local_addr().unwrap().port();
        let app = App::start(Config { data: dir.path().join("資料"), mpv, null_audio: true, idle_exit: None, web: Arc::new(rondo_core::ext::net::Nowhere), remote_port: 0 }, port).await.unwrap();
        let me = app.clone();
        let task = tokio::spawn(async move { me.run(l).await });
        let r = Self { app, port, task, dir, iso };
        r.post("/api/folders", json!({"folders": [r.dir.path().join("音樂")]})).await;
        r.until("掃描完", || { let s = r.app.scan_state(); s["result"].is_object() && s["running"] == false }).await;
        Some(r)
    }

    async fn get(&self, path: &str) -> Value {
        let r = ask(self.port, "GET", path, "", Value::Null).await;
        assert_eq!(r.0, 200, "{path}");
        serde_json::from_slice(&r.2).unwrap()
    }

    async fn post(&self, path: &str, b: Value) -> Value {
        let r = ask(self.port, "POST", path, "", b).await;
        assert_eq!(r.0, 200, "{path} {}", String::from_utf8_lossy(&r.2));
        serde_json::from_slice(&r.2).unwrap_or_default()
    }

    async fn until(&self, what: &str, f: impl Fn() -> bool) {
        let end = Instant::now() + Duration::from_secs(60);
        while !f() {
            assert!(Instant::now() < end, "等不到「{what}」：{}", self.app.player.state());
            sleep(Duration::from_millis(20)).await;
        }
    }
}

fn disc() -> Disc {
    let mut d = Disc::new(How::ThreeIn14, vec![song("第一首", 0, 750).utf8(), song("第二首", 750, 750).utf8(), song("第三首", 1500, 450).utf8()]);
    d.langs = vec![3];
    d
}

trait Utf8 { fn utf8(self) -> Self; }
impl Utf8 for maker::Song {
    fn utf8(mut self) -> Self {
        self.text.iter_mut().flat_map(|t| &mut t.1).for_each(|b| *b = encoding_rs::SHIFT_JIS.encode(std::str::from_utf8(b).unwrap()).0.into_owned());
        self
    }
}

fn samples(wav: &[u8]) -> &[u8] {
    &wav[44..]
}

#[tokio::test]
async fn a_disc_from_scan_to_speakers() {
    for how in [How::ThreeIn14, How::Dst] {
        scan_to_speakers(how).await;
    }
}

async fn scan_to_speakers(how: How) {
    let Some(r) = Rig::new(&Disc { how, ..disc() }).await else { return };
    let l = r.get("/api/tracks?limit=100").await;
    let mut l: Vec<Value> = l.as_array().unwrap().clone();
    l.sort_by_key(|t| t["no"].as_i64());
    let ids: Vec<i64> = l.iter().map(|t| t["id"].as_i64().unwrap()).collect();
    assert_eq!(l.iter().map(|t| (t["title"].as_str().unwrap(), t["dur"].as_f64().unwrap(), t["ext"].as_str().unwrap(), t["rate"].as_i64().unwrap())).collect::<Vec<_>>(),
        [("第一首", 10.0, "iso", 2_822_400), ("第二首", 10.0, "iso", 2_822_400), ("第三首", 6.0, "iso", 2_822_400)]);
    assert_eq!(l[0]["album"], "Test Album");

    // 從第二首開始，拉到 5 秒，再自己接到第三首
    let state = || r.app.player.state();
    r.post("/api/do/play", json!({"ids": ids, "start": ids[1]})).await;
    r.until("第二首在播", || { let s = state(); s["index"] == 1 && s["pos"].as_f64().unwrap() > 0.3 && s["playing"] == true }).await;
    assert!(state()["pos"].as_f64().unwrap() < 5.0 && (state()["dur"].as_f64().unwrap() - 10.0).abs() < 0.05, "{}", state());
    r.post("/api/do/seek", json!({"to": 7.5})).await;
    r.until("跳到後面", || state()["pos"].as_f64().unwrap() > 7.6).await;
    assert_eq!(state()["index"], 1);
    r.until("自己換到第三首", || { let s = state(); s["index"] == 2 && s["pos"].as_f64().unwrap() > 0.2 }).await;
    r.post("/api/do/prev", json!({})).await;
    r.until("回到第二首", || { let s = state(); s["index"] == 1 && s["pos"].as_f64().unwrap() > 0.1 }).await;
    r.post("/api/do/next", json!({})).await;
    r.until("下一首", || { let s = state(); s["index"] == 2 && s["idle"] == false && ["track", "in", "out"].iter().all(|k| s["out"][*k].is_object()) }).await;
    assert!(state()["error"].is_null(), "{}", state());

    // 畫面說的是 DSD，不是中間換成的 PCM
    let mut s = state();
    s["track"] = l[2].clone();
    let path = rondo_core::signal::path(&s, Some(1), &Value::Null);
    assert_eq!(path["steps"][0], json!({"kind": "file", "codec": "sacd", "rate": 2_822_400, "bits": 1, "channels": 2, "dsd": 64}), "{path}");
    assert_eq!((&path["steps"][1]["kind"], &path["exact"]), (&json!("dsd"), &json!(false)));
    assert_eq!(s["out"]["out"]["samplerate"], 176_400);

    // 波形與音量，每首各量各的
    r.post("/api/loudness", json!({"mode": "track"})).await;
    let db = rondo_core::library::connect(&r.dir.path().join("資料/library.db")).unwrap();
    let done = || db.query_row("SELECT count(*),min(lufs),max(lufs) FROM au_loud WHERE lufs IS NOT NULL", [], |x| Ok((x.get::<_, i64>(0)?, x.get::<_, Option<f64>>(1)?, x.get::<_, Option<f64>>(2)?))).unwrap();
    r.until("音量都量好", || done().0 == 3).await;
    // 兩個聲道都是 0.4 的弦波：約 -8 LUFS
    assert!((-10.0..-6.5).contains(&done().1.unwrap()) && done().2.unwrap() - done().1.unwrap() < 0.3, "{:?}", done());

    // 沒有在硬碟上留下解開的東西；原檔沒有動
    let used: u64 = std::fs::read_dir(r.dir.path().join("資料")).unwrap().map(|f| f.unwrap().metadata().unwrap()).filter(|m| m.is_file()).map(|m| m.len()).sum();
    assert!(used < 5 << 20, "{used}");
    r.app.quit();
    r.task.await.unwrap().unwrap();
}

#[tokio::test]
async fn phones_and_network_players_get_it_too() {
    let Some(r) = Rig::new(&disc()).await else { return };
    let mut l: Vec<Value> = r.get("/api/tracks?limit=100").await.as_array().unwrap().clone();
    l.sort_by_key(|t| t["no"].as_i64());
    // 網路播放機：換成 WAV，前後兩首剛好接得上
    let to = "127.0.0.1".parse().unwrap();
    r.app.feed.open(&r.app, to, &["http-get:*:audio/wav:*".into()]).await.unwrap();
    let mut parts = Vec::new();
    for t in &l {
        let f = r.app.feed.song(&r.app, t["id"].as_i64().unwrap()).await.unwrap();
        assert_eq!((f.sent.converted, f.sent.source, f.sent.rate, f.sent.bits, rondo_core::signal::reason(&f.sent, true)), (true, "SACD", 176_400, 24, Some("dsd")));
        let (port, path) = f.url.strip_prefix("http://127.0.0.1:").unwrap().split_once('/').unwrap();
        let x = ask(port.parse().unwrap(), "GET", &format!("/{path}"), "", Value::Null).await;
        assert_eq!((x.0, Some(x.2.len() as u64)), (200, f.size));
        parts.push(samples(&x.2).to_vec());
    }
    assert_eq!(parts.iter().map(Vec::len).collect::<Vec<_>>(), [10 * 176_400 * 6, 10 * 176_400 * 6, 6 * 176_400 * 6]);
    let all = parts.concat();
    let at = |i: usize| f64::from(i32::from_le_bytes([0, all[i * 6], all[i * 6 + 1], all[i * 6 + 2]])) / 2f64.powi(31);
    // 440 Hz 的弦波在接點也是連續的
    for join in [10 * 176_400, 20 * 176_400] {
        for i in join - 40..join + 40 {
            assert!((at(i + 1) - at(i)).abs() < 0.03, "{} {}", i, at(i + 1) - at(i));
        }
    }
    assert!((0..all.len() / 6).step_by(7).map(at).fold(0.0, f64::max) > 0.3);

    // 播得了 DSD 的：每個位元都和光碟上的相同，從中間拿也一樣
    r.app.feed.open(&r.app, to, &["audio/x-dsf,audio/wav".into()]).await.unwrap();
    let frames = Tone::new(440.0, 1000.0, 0.4).frames(1950);
    for (i, (a, b)) in [(0, 750), (750, 1500), (1500, 1950)].into_iter().enumerate() {
        let f = r.app.feed.song(&r.app, l[i]["id"].as_i64().unwrap()).await.unwrap();
        assert_eq!((f.mime, f.sent.exact, f.sent.codec, f.sent.rate, f.dur, rondo_core::signal::reason(&f.sent, true)), ("audio/x-dsf", true, "DSF", 2_822_400, (b - a) as f64 / 75.0, Some("cue")));
        let mut want = maker::dsf(&frames[a..b]);
        // 最後不滿一塊的，對照檔補的是無聲，這裡補 0
        let (left, whole) = ((b - a) * 4704 % 4096, want.len() - 8192);
        if left > 0 {
            want[whole + left..whole + 4096].fill(0);
            want[whole + 4096 + left..].fill(0);
        }
        let (port, path) = f.url.strip_prefix("http://127.0.0.1:").unwrap().split_once('/').unwrap();
        let x = ask(port.parse().unwrap(), "GET", &format!("/{path}"), "", Value::Null).await;
        assert!(x.0 == 200 && f.size == Some(want.len() as u64) && x.2 == want, "{} {}", x.2.len(), want.len());
        let x = ask(port.parse().unwrap(), "GET", &format!("/{path}"), "Range: bytes=3000001-3500000\r\n", Value::Null).await;
        assert!(x.0 == 206 && x.2[..] == want[3_000_001..=3_500_000]);
    }

    // 手機
    r.post("/api/remote", json!({"on": true})).await;
    let phone = r.get("/api/remote").await["port"].as_u64().unwrap() as u16;
    let code = r.post("/api/remote/invite", json!({})).await["code"].clone();
    let x = ask(phone, "POST", "/pair", "", json!({"code": code, "app": true})).await;
    let who = format!("Authorization: Bearer {}\r\n", serde_json::from_slice::<Value>(&x.2).unwrap()["token"].as_str().unwrap());
    let id = r.get("/api/remote").await["phones"][0]["id"].clone();
    r.post("/api/remote/allow", json!({"id": id, "play": true, "download": true})).await;
    for (more, kind) in [(json!({"quality": "original"}), "audio/wav"), (json!({"quality": "low"}), "audio/mpeg"), (json!({"quality": "original", "download": true}), "audio/flac")] {
        let mut b = more;
        b["id"] = l[1]["id"].clone();
        let x = ask(phone, "POST", "/api/stream", &who, b).await;
        let v: Value = serde_json::from_slice(&x.2).unwrap();
        assert_eq!((x.0, &v["type"], &v["dur"]), (200, &json!(kind), &json!(10.0)), "{v}");
        let f = loop {
            let f = ask(phone, "GET", v["url"].as_str().unwrap(), "", Value::Null).await;
            if f.0 != 503 { break f }
        };
        assert!(f.0 == 200 && f.2.len() > 100_000, "{} {}", f.0, f.2.len());
        assert!(!String::from_utf8_lossy(&x.2).contains("碟"));
    }
    r.app.quit();
    r.task.await.unwrap().unwrap();
}

/// 播到一半檔案不見了：跳過，不會停住整個程式；檔案回來又能播。
#[tokio::test]
async fn a_disc_that_vanishes() {
    let Some(r) = Rig::new(&disc()).await else { return };
    let l = r.get("/api/tracks?limit=100").await;
    let ids: Vec<i64> = l.as_array().unwrap().iter().map(|t| t["id"].as_i64().unwrap()).collect();
    let away = r.iso.with_extension("away");
    std::fs::rename(&r.iso, &away).unwrap();
    r.post("/api/do/play", json!({"ids": ids})).await;
    r.until("說讀不到", || !r.app.player.state()["error"].is_null() || r.app.player.state()["idle"] == true).await;
    std::fs::rename(&away, &r.iso).unwrap();
    r.post("/api/do/play", json!({"ids": ids})).await;
    r.until("又能播", || { let s = r.app.player.state(); s["playing"] == true && s["pos"].as_f64().unwrap() > 0.2 }).await;
    r.app.quit();
    r.task.await.unwrap().unwrap();
}

/// 給 mpv 的位址：別人猜不到，也讀不到別的檔案。
#[test]
fn the_address_is_private() {
    use std::io::{Read, Write};
    let dir = tempfile::tempdir().unwrap();
    let p = dir.path().join("a.iso");
    maker::write(&p, &maker::iso(&disc(), &maker::plain(&Tone::new(440.0, 440.0, 0.1).frames(disc().frames()))));
    let url = rondo_core::sacd::url(&p.to_string_lossy()).unwrap();
    assert!(rondo_core::sacd::url("/etc/passwd").is_none() && url == rondo_core::sacd::url(&p.to_string_lossy()).unwrap());
    let (host, path) = url.strip_prefix("http://").unwrap().split_once('/').unwrap();
    let get = |text: &str| {
        let mut s = std::net::TcpStream::connect(host).unwrap();
        let _ = s.write_all(text.as_bytes());
        let mut b = Vec::new();
        let _ = s.read_to_end(&mut b);
        String::from_utf8_lossy(&b[..b.len().min(200)]).into_owned()
    };
    assert!(host.starts_with("127.0.0.1:"));
    assert!(get(&format!("GET /{path} HTTP/1.1\r\nRange: bytes=0-9\r\n\r\n")).starts_with("HTTP/1.1 206"));
    let len: u64 = get(&format!("HEAD /{path} HTTP/1.1\r\n\r\n")).lines().find_map(|l| l.strip_prefix("Content-Length: ")?.parse().ok()).unwrap();
    assert_eq!(len, 104 + 1950 * 37632);
    assert!(get(&format!("GET /{path} HTTP/1.1\r\nRange: bytes={len}-\r\n\r\n")).starts_with("HTTP/1.1 416"));
    let key = path.split('/').next().unwrap();
    for bad in [format!("/{}/0.w64", "0".repeat(32)), format!("/{key}/9999.w64"), format!("/{key}/../../etc/passwd"), format!("/{key}/0"), "/".into(), String::new()] {
        assert!(get(&format!("GET {bad} HTTP/1.1\r\n\r\n")).starts_with("HTTP/1.1 404"), "{bad}");
    }
    assert!(get(&format!("POST /{path} HTTP/1.1\r\n\r\n")).starts_with("HTTP/1.1 404"));
    get(&"x".repeat(100_000));
}

/// 播放機第一次就要很後面的內容：和從頭轉的那份同一個位置，內容要一樣。
#[tokio::test]
async fn a_network_player_starting_far_in() {
    let mut d = disc();
    d.songs = vec![song("a", 0, 75), song("b", 75, 12_000)];
    let Some(r) = Rig::new(&d).await else { return };
    let to = "127.0.0.1".parse().unwrap();
    let id = r.get("/api/tracks?limit=100").await.as_array().unwrap().iter().find(|t| t["no"] == 2).unwrap()["id"].as_i64().unwrap();
    for kind in ["audio/x-dsf", "audio/wav"] {
        let mut far = Vec::new();
        let get = |url: &str, range: String| {
            let (port, path) = url.strip_prefix("http://127.0.0.1:").unwrap().split_once('/').unwrap();
            let (port, path) = (port.parse().unwrap(), format!("/{path}"));
            async move { ask(port, "GET", &path, &range, Value::Null).await }
        };
        for at in [90_000_001usize, 60_000_000] {
            r.app.feed.open(&r.app, to, &[kind.into()]).await.unwrap();
            let f = r.app.feed.song(&r.app, id).await.unwrap();
            let x = get(&f.url, format!("Range: bytes={at}-{}\r\n", at + 299_999)).await;
            assert_eq!((x.0, x.2.len()), (206, 300_000));
            far.push((at, x.2));
            // 關掉再開，下一次又是從頭
            r.app.feed.close();
        }
        r.app.feed.open(&r.app, to, &[kind.into()]).await.unwrap();
        let f = r.app.feed.song(&r.app, id).await.unwrap();
        let all = get(&f.url, String::new()).await.2;
        assert_eq!(Some(all.len() as u64), f.size);
        for (at, b) in far {
            if kind == "audio/x-dsf" {
                assert!(all[at..at + b.len()] == b[..], "{at}");
            } else {
                let v = |x: &[u8], i: usize| i32::from_le_bytes([0, x[i], x[i + 1], x[i + 2]]) >> 8;
                let skip = (6 - (at - 44) % 6) % 6;
                assert!((skip..b.len() - 3).step_by(3).all(|i| (v(&b, i) - v(&all, at + i)).abs() <= 1 << 12), "{at}");
            }
        }
    }
    r.app.quit();
    r.task.await.unwrap().unwrap();
}
