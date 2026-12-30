//! 播到網路播放機時，畫面與手機用得到的：App 看得到的作曲與動畫、從手機移過去、播放體檢、封面給誰拿。
//! 播放機是模擬的（`lumin::fake`），其他都是真的 App。
mod common;
#[path = "common/server.rs"]
mod server;
use lumin::fake::{Config, Fake, Halt, Other};
use lumin::Transport;
use rondo_core::library as lib;
use serde_json::{json, Value};
use server::{until, Rig};
use std::net::IpAddr;
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpSocket, TcpStream};
use tokio::time::sleep;

const LONG: Duration = Duration::from_secs(60);
const NAME: &str = "祕密客廳";

struct Kit {
    r: Rig,
    fake: Fake,
    device: String,
    ids: Vec<i64>,
    dir: tempfile::TempDir,
}

impl Kit {
    /// 三首 60 秒的歌，第一首標籤有寫作曲；認得播放機，還沒選。
    async fn new(speed: f64) -> Option<Self> {
        common::mpv()?;
        let dir = tempfile::tempdir().unwrap();
        let (data, music) = (dir.path().join("資料"), dir.path().join("祕密資料夾"));
        std::fs::create_dir_all(&data).unwrap();
        for i in 1..=3u32 {
            let no = i.to_string();
            let mut tags = vec![("title", format!("祕密歌{i}")), ("artist", "祕密歌手".into()), ("album", "GO! GO!".into()), ("track", no)];
            if i == 1 {
                tags.push(("composer", "標籤的人".into()));
            }
            common::make(&music.join(format!("專輯/{i}.flac")), 60.0, 200 * i, &tags.iter().map(|(k, v)| (*k, &v[..])).collect::<Vec<_>>());
        }
        assert!(std::process::Command::new("ffmpeg").args(["-v", "error", "-f", "lavfi", "-i", "testsrc=s=300x300", "-frames:v", "1"]).arg(music.join("專輯/cover.png")).status().unwrap().success());
        let fake = Fake::start(Config { speed, name: NAME.into(), ..Config::default() }).unwrap();
        let r = Rig::new(&data, None).await?;
        r.app.player.far.pace(|x| {
            (x.rate, x.remote, x.search) = (speed, fake.remote(), fake.search());
            (x.tick, x.lag, x.grace, x.wait) = (Duration::from_millis(30), Duration::from_millis(80), Duration::from_millis(600), Duration::from_millis(600));
            x.back = [Duration::from_millis(50); 6];
        });
        assert_eq!(r.post("/api/folders", &json!({"folders": [music]}).to_string()).await.0, 200);
        until("掃描完", async || { let s = r.app.scan_state(); s["result"].is_object() && s["running"] == false }).await;
        let mut all: Vec<(String, i64)> = r.json("/api/tracks?limit=9").await.as_array().unwrap().iter().map(|t| (t["title"].as_str().unwrap().into(), t["id"].as_i64().unwrap())).collect();
        all.sort();
        let device = r.post("/api/outputs/at", &json!({"at": fake.url()}).to_string()).await.1["name"].as_str().unwrap().to_string();
        Some(Self { r, fake, device, ids: all.into_iter().map(|x| x.1).collect(), dir })
    }

    fn state(&self) -> Value {
        self.r.app.player.state()
    }

    async fn act(&self, name: &str, b: Value) -> u16 {
        self.r.post(&format!("/api/do/{name}"), &b.to_string()).await.0
    }

    /// 播放機清單裡每一首的資料。
    async fn told(&self) -> Vec<lumin::Track> {
        until("清單補齊", async || self.fake.uris().len() == self.ids.len()).await;
        let p = self.fake.player().await.unwrap();
        let mut out = Vec::new();
        for id in p.ids().await.unwrap().1 {
            out.push(lumin::Track::read(&p.read(id).await.unwrap().metadata).unwrap());
        }
        out
    }

    async fn stop(self) {
        self.r.stop().await;
    }
}

macro_rules! kit {
    ($speed:expr) => {
        match Kit::new($speed).await { Some(k) => k, None => return }
    };
}

/// 播放機 App 看得到的：標籤空的作曲用線上補的、專輯後面帶出自哪部；整張都一樣，關掉就是標籤原樣。
#[tokio::test]
async fn the_players_app_sees_what_was_filled_in() {
    let k = kit!(1.0);
    let db = lib::connect(&k.dir.path().join("資料/library.db")).unwrap();
    let key: String = db.query_row("SELECT key FROM albums", [], |r| r.get(0)).unwrap();
    let raw = rusqlite::Connection::open(k.dir.path().join("資料/external.db")).unwrap();
    let who = "00000000-0000-4000-8000-000000000001";
    let track = |n: i64| json!({"no": n, "title": format!("祕密歌{n}"), "dur": 60.0, "by": {"composer": [who]}});
    let sheet = json!({"who": {who: ["補上的人", []]}, "media": [{"no": 1, "video": false, "tracks": [track(1), track(2), track(3)]}]});
    for (kind, data) in [("album", json!({})), ("credit", sheet)] {
        raw.execute("INSERT OR REPLACE INTO x_item(kind,key,state,ref,by,data,options,at,due) VALUES(?,?,'ok','ref','auto',?,'[]',0,9e18)", rusqlite::params![kind, key, data.to_string()]).unwrap();
    }
    let theme = |title: &str, work: &str, usage: i64| {
        raw.execute("INSERT INTO x_song(path,title,artist,key,name,year,use,whole) SELECT path,title,artist,?2,?2,2010,?3,?2 FROM (SELECT ?1 title, '祕密歌手' artist, ?4 path)",
            rusqlite::params![title, work, usage, db.query_row("SELECT path FROM tracks WHERE title=?", [title], |r| r.get::<_, String>(0)).unwrap()]).unwrap();
    };
    theme("祕密歌1", "けいおん!!", 0);
    theme("祕密歌3", "けいおん!!", 1);
    assert_eq!(k.act("output", json!({"device": k.device})).await, 200);
    assert_eq!(k.act("play", json!({"ids": k.ids})).await, 200);
    let t = k.told().await;
    let composers: Vec<_> = t.iter().map(|t| t.composers.join("、")).collect();
    assert_eq!(composers, ["標籤的人", "補上的人", "補上的人"], "標籤有寫的不換");
    assert!(t.iter().all(|t| t.album == "GO! GO!（けいおん!! 片頭曲、片尾曲）" && t.artists == ["祕密歌手"]), "同一張專輯不能拆開：{t:?}");
    assert_eq!(t.iter().map(|t| &t.title[..]).collect::<Vec<_>>(), ["祕密歌1", "祕密歌2", "祕密歌3"], "歌名不動");

    // 名稱裡已經寫了的、好幾部的合輯：不接
    theme("祕密歌2", "GO! GO!", 2);
    k.act("play", json!({"ids": k.ids})).await;
    k.fake.until(LONG, |n| n.transport == Transport::Playing).await;
    // 關掉：只有標籤
    assert_eq!(k.r.json("/api/outputs").await["more"], true);
    assert_eq!(k.act("output", json!({"more": false})).await, 200);
    assert_eq!(k.r.json("/api/outputs").await["more"], false);
    assert_eq!(k.act("clear", json!({})).await, 200);
    until("清空", async || k.fake.uris().is_empty()).await;
    k.act("play", json!({"ids": k.ids})).await;
    let t = k.told().await;
    assert_eq!(t.iter().map(|t| t.composers.len()).collect::<Vec<_>>(), [1, 0, 0]);
    assert!(t.iter().all(|t| t.album == "GO! GO!"));
    k.act("output", json!({"more": true})).await;
    k.act("clear", json!({})).await;
    until("清空", async || k.fake.uris().is_empty()).await;
    k.act("play", json!({"ids": k.ids})).await;
    assert!(k.told().await.iter().all(|t| t.album == "GO! GO!"), "其中一部的名稱已經在專輯名稱裡");
    k.stop().await;
}

async fn send(port: u16, method: &str, path: &str, extra: &str, b: &Value) -> (u16, String, Value) {
    let mut s = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
    let body = if b.is_null() { String::new() } else { b.to_string() };
    s.write_all(format!("{method} {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nContent-Type: application/json\r\n{extra}Content-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).as_bytes()).await.unwrap();
    let mut all = Vec::new();
    s.read_to_end(&mut all).await.unwrap();
    let text = String::from_utf8_lossy(&all).into_owned();
    let (head, body) = text.split_once("\r\n\r\n").unwrap();
    (head[9..12].parse().unwrap(), head.into(), serde_json::from_str(body).unwrap_or_default())
}

/// 手機聽到一半移到還沒選的播放機：一次選好，從同一秒接著，手機停下來，電腦的喇叭沒有出聲，次數不多算；再移回來。
#[tokio::test]
async fn a_phone_hands_over_to_the_player_and_back() {
    let k = kit!(1.0);
    let (r, id) = (&k.r, k.ids[1]);
    r.post("/api/remote/port", &json!({"port": 0}).to_string()).await;
    r.post("/api/remote", r#"{"on": true}"#).await;
    let port = r.json("/api/remote").await["port"].as_u64().unwrap() as u16;
    let code = r.post("/api/remote/invite", "{}").await.1["code"].clone();
    let (_, head, _) = send(port, "POST", "/pair", "", &json!({"code": code})).await;
    let who = format!("Cookie: {}\r\n", head.lines().find_map(|l| l.strip_prefix("set-cookie: ").or(l.strip_prefix("Set-Cookie: "))).unwrap().split(';').next().unwrap());
    let me = r.json("/api/remote").await["phones"][0]["id"].as_i64().unwrap();
    let ask = async |m: &str, p: &str, b: Value| send(port, m, p, &who, &b).await;
    let mv = json!({"from": me, "to": "computer", "output": k.device});
    assert_eq!(ask("POST", "/api/zones/move", mv.clone()).await.0, 403, "沒有播放的權限");
    r.post("/api/remote/allow", &json!({"id": me, "play": true}).to_string()).await;

    // 看得到、能選；加播放機、改設定只有電腦可以
    let list = ask("GET", "/api/outputs", Value::Null).await.2;
    assert!(list["devices"].as_array().unwrap().iter().any(|d| d["name"] == json!(k.device) && d["far"] == true));
    for (path, b) in [("/api/outputs/at", json!({"at": k.fake.url()})), ("/api/outputs/at", json!({"forget": k.device}))] {
        assert!(matches!(ask("POST", path, b).await.0, 401 | 404), "{path}");
    }
    for b in [json!({"rest": false}), json!({"more": false}), json!({"device": k.device, "rest": false})] {
        assert_eq!(ask("POST", "/api/do/output", b).await.0, 403);
    }
    // 手機是空的：不換輸出
    assert_eq!(ask("POST", "/api/zones/move", mv.clone()).await.0, 409);
    assert_eq!(r.app.player.device(), "auto");

    let plays = || { let db = lib::connect(&k.dir.path().join("資料/library.db")).unwrap(); db.query_row("SELECT COUNT(*) FROM plays", [], |r| r.get::<_, i64>(0)).unwrap() };
    let zone = json!({"rev": 0, "ids": k.ids, "index": 1, "pos": 41.0, "dur": 60.0, "playing": false, "counted": true, "repeat": "all"});
    assert_eq!(ask("POST", "/api/zone", zone.clone()).await.0, 200);
    let mut now = zone;
    now["playing"] = json!(true);
    assert_eq!(ask("POST", "/api/zone", now).await.0, 200);
    let mut wrong = mv.clone();
    wrong["output"] = json!("lumin/uuid:nobody");
    assert_ne!(ask("POST", "/api/zones/move", wrong).await.0, 200);
    assert_eq!((r.app.player.device().as_str(), ask("GET", "/api/zone", Value::Null).await.2["ids"].as_array().unwrap().len()), ("auto", 3), "找不到就什麼都不動");

    assert_eq!(ask("POST", "/api/zones/move", mv).await.0, 200);
    assert!(k.fake.until(LONG, |n| n.transport == Transport::Playing && n.seconds >= 41.0).await);
    until("接著播", async || { let s = k.state(); s["playing"] == true && s["index"] == 1 && s["pos"].as_f64().unwrap() >= 41.0 }).await;
    assert!(k.fake.now().uri.contains(&format!("/{id}.")) && k.fake.played().iter().all(|p| p.uri.contains(&format!("/{id}."))), "沒有先播別首");
    let z = ask("GET", "/api/zones", Value::Null).await.2;
    assert_eq!((&z[0]["far"], &z[1]["count"], &z[1]["playing"], k.state()["repeat"].as_str()), (&json!(NAME), &json!(0), &json!(false), Some("all")));
    assert_eq!((k.state()["out"].clone(), k.fake.count("SetVolume")), (json!({}), 0));
    sleep(Duration::from_millis(300)).await;
    assert_eq!(plays(), 0, "在手機算過了");

    // 移回手機
    assert_eq!(ask("POST", "/api/zones/move", json!({"from": "computer", "to": me})).await.0, 200);
    assert!(k.fake.until(LONG, |n| n.transport == Transport::Stopped).await);
    let z = ask("GET", "/api/zone", Value::Null).await.2;
    assert!(z["pos"].as_f64().unwrap() >= 41.0 && z["index"] == 1 && z["counted"] == true && z["playing"] == true, "{z}");
    assert_eq!((k.state()["count"].as_i64(), r.app.player.device() == k.device, plays()), (Some(0), true, 0));
    k.stop().await;
}

/// 電腦的設定在選了播放機時看得到、不變；訊號路徑說的是送給播放機的。
#[tokio::test]
async fn the_computers_settings_stay_put() {
    let k = kit!(1.0);
    let r = &k.r;
    r.post("/api/do/volume", r#"{"to": 30}"#).await;
    r.post("/api/do/output", r#"{"fixed": true}"#).await;
    r.post("/api/eq", r#"{"cross": 2}"#).await;
    let set = r.post("/api/eq", r#"{"save": {"name": "耳機", "preamp": null, "bands": [{"on": true, "kind": "peak", "f": 100, "g": 3, "q": 1}]}}"#).await.1["id"].clone();
    r.post("/api/eq", &json!({"use": set, "on": true}).to_string()).await;
    let before = (r.json("/api/eq").await, r.json("/api/settings").await["fixed"].clone());
    k.act("output", json!({"device": k.device})).await;
    k.act("play", json!({"ids": k.ids})).await;
    assert_eq!((r.json("/api/eq").await, r.json("/api/settings").await["fixed"].clone()), before);
    // 這時改的也是電腦的
    r.post("/api/eq", r#"{"cross": 1}"#).await;
    until("在播", async || k.fake.now().transport == Transport::Playing && k.state()["far"]["details"]["rate"] == 44100).await;
    let mut ws = r.ws().await;
    let s = first(&mut ws).await["state"].clone();
    assert_eq!((&s["eq"], &s["cross"], &s["fixed"], &s["far"]["home"], &s["far"]["blocked"], &s["far"]["rest"]), (&Value::Null, &json!(0), &json!(false), &json!("auto"), &json!(false), &json!(true)));
    // 拖著音量時換過來的：那個數字是給電腦的，不能送給播放機。反過來也一樣
    let vol = k.fake.now().volume;
    r.post("/api/do/volume", r#"{"to": 95, "on": "auto"}"#).await;
    sleep(Duration::from_millis(300)).await;
    assert_eq!(k.fake.now().volume, vol);
    let steps: Vec<&str> = s["signal"]["steps"].as_array().unwrap().iter().map(|x| x["kind"].as_str().unwrap()).collect();
    assert_eq!((&s["signal"]["sent"], &s["signal"]["exact"], steps), (&json!("raw"), &Value::Null, vec!["file", "send", "got"]));
    k.act("output", json!({"device": "auto"})).await;
    r.post("/api/do/volume", &json!({"to": 5, "on": k.device}).to_string()).await;
    let eq = r.json("/api/eq").await;
    assert_eq!((&eq["device"], &eq["cross"], r.app.player.volume(), r.json("/api/settings").await["fixed"].as_bool()), (&json!("auto"), &json!(1), 100.0, Some(true)));
    k.stop().await;
}

/// 即時連線的第一則。
async fn first(s: &mut TcpStream) -> Value {
    let _ = s.read_u8().await.unwrap();
    let n = match s.read_u8().await.unwrap() { 126 => s.read_u16().await.unwrap() as usize, 127 => s.read_u64().await.unwrap() as usize, n => n as usize };
    let mut b = vec![0; n];
    s.read_exact(&mut b).await.unwrap();
    serde_json::from_slice(&b).unwrap()
}

/// 播放體檢：斷線、停住、別人插手都有一句；沒有歌名、路徑、位址、播放機的名字；存下來的就是看到的；照介面的語言。
#[tokio::test]
async fn the_checkup_says_what_happened_and_nothing_personal() {
    let k = kit!(10.0);
    let r = &k.r;
    let empty = r.json("/api/report?of=play").await["text"].as_str().unwrap().to_string();
    assert!(empty.contains("還沒有播到播放機") && !r.json("/api/report").await["text"].as_str().unwrap().contains("[播到播放機]"));
    k.act("output", json!({"device": k.device})).await;
    k.act("play", json!({"ids": k.ids})).await;
    until("第一首", async || k.state()["pos"].as_f64().unwrap() > 1.0).await;
    k.fake.refuse(Duration::from_millis(700));
    let has = |kind: &str| r.app.player.far.log().iter().any(|e| e.kind == kind);
    until("斷線又接回", async || has("back")).await;
    k.fake.faults(|f| f.halt = Some(Halt::End));
    until("停住又接下去", async || has("kick")).await;
    k.fake.faults(|f| f.halt = None);
    until("第二首", async || { let s = k.state(); s["playing"] == true && s["pos"].as_f64().unwrap() > 5.0 && k.fake.now().seconds > 5.0 }).await;
    sleep(Duration::from_millis(200)).await;
    k.fake.others(Other::Stop);
    until("別人按停止", async || has("stopped")).await;
    let v = r.json("/api/report?of=play").await;
    let text = v["text"].as_str().unwrap();
    println!("{text}");
    let whole = r.json("/api/report").await["text"].as_str().unwrap().to_string();
    for x in ["播放機有 ", "秒沒有回應，自己接回來了", "播完一首停住，Rondo 自己接下第 2 首", "，停了 1 次，", "在別的地方按了停止或待機", "LUMIN U2"] {
        assert!(text.contains(x) && whole.contains(x), "{x}\n{text}\n{whole}");
    }
    assert!(text.starts_with("Rondo 播放體檢\n") && text.contains(concat!("\nRondo ", env!("CARGO_PKG_VERSION"), "\n")) && whole.contains("[播到播放機]"));
    let ip = k.fake.url();
    let udn = k.fake.udn().to_string();
    for t in [text, &whole] {
        for bad in ["祕密", NAME, "GO!", "127.0.0", "http", "uuid", &ip[..], &udn[..], ".flac", &*k.dir.path().to_string_lossy()] {
            assert!(!t.contains(bad), "{bad}\n{t}");
        }
    }
    assert_eq!(r.post("/api/report", &json!({"id": v["id"]}).to_string()).await, (200, json!({"saved": true})));
    let f = std::fs::read_dir(k.dir.path().join("資料/reports")).unwrap().next().unwrap().unwrap().path();
    assert!(f.file_name().unwrap().to_str().unwrap().starts_with("Rondo-播放體檢-") && std::fs::read_to_string(&f).unwrap() == text);
    // 換語言
    r.post("/api/window", r#"{"lang": "en"}"#).await;
    let en = r.json("/api/report?of=play").await["text"].as_str().unwrap().to_string();
    assert!(en.starts_with("Rondo playback check\n") && en.contains("then reconnected by itself") && !en.chars().any(|c| ('\u{4e00}'..='\u{9fff}').contains(&c)), "{en}");
    k.stop().await;
}

async fn from(ip: IpAddr, url: &str, method: &str) -> Option<(u16, Vec<u8>)> {
    let (host, path) = url.strip_prefix("http://")?.split_once('/')?;
    let s = TcpSocket::new_v4().ok()?;
    s.bind((ip, 0).into()).ok()?;
    let mut s = tokio::time::timeout(Duration::from_secs(3), s.connect(host.parse().unwrap())).await.ok()?.ok()?;
    // 分兩次送：手機的要求不一定一次到
    s.write_all(format!("{method} /{path} HTTP/1.1\r\n").as_bytes()).await.unwrap();
    sleep(Duration::from_millis(50)).await;
    let _ = s.write_all(b"Host: x\r\nConnection: close\r\n\r\n").await;
    let mut all = Vec::new();
    let _ = s.read_to_end(&mut all).await;
    let cut = all.windows(4).position(|w| w == b"\r\n\r\n")? + 4;
    Some((std::str::from_utf8(&all[9..12]).ok()?.parse().ok()?, all[cut..].to_vec()))
}

/// 手機上的 LUMIN App 自己來拿封面：區域網路的位址、代號對的才有；音檔還是只有播放機。
/// 要有一張私有網段的網卡才測得到，沒有就略過；位址的規則另外在 `feed.rs` 測。
#[tokio::test]
async fn covers_for_the_same_network_only() {
    let near: Option<IpAddr> = if_addrs_v4().into_iter().find(|ip| ip.is_private()).map(IpAddr::V4);
    let Some(near) = near else { return eprintln!("略過：沒有私有網段的網卡") };
    let k = kit!(1.0);
    k.act("output", json!({"device": k.device})).await;
    k.act("play", json!({"ids": k.ids})).await;
    let t = k.told().await.remove(0);
    let ok = from("127.0.0.1".parse().unwrap(), &t.art, "GET").await.unwrap();
    let asked = k.r.app.feed.asked();
    let Some(got) = from(near, &t.art, "GET").await else { return eprintln!("略過：這台電腦的網卡互相連不到") };
    assert!(got.0 == 200 && got == ok && got.1.starts_with(&[0xff, 0xd8]));
    assert_eq!(from(near, &t.art, "HEAD").await, Some((200, vec![])));
    let (head, file) = t.art.rsplit_once('/').unwrap();
    let (base, token) = head.rsplit_once('/').unwrap();
    let other: String = token.chars().rev().collect();
    for url in [t.url.clone(), format!("{base}/{other}/{file}"), format!("{head}/{}.jpg", "a".repeat(20)), format!("{base}/api/albums"), format!("{base}/"), format!("{head}/../library.db")] {
        assert_eq!(from(near, &url, "GET").await, Some((404, vec![])), "{url}");
    }
    assert_eq!(from(near, &t.art, "POST").await, Some((404, vec![])));
    assert_eq!(k.r.app.feed.asked(), asked, "別人來拿的不能當成播放機來過，防火牆的提醒靠它");
    k.stop().await;
}

/// 這台電腦的 IPv4 位址。只問系統要從哪裡送出去，不會真的送。
fn if_addrs_v4() -> Vec<std::net::Ipv4Addr> {
    ["10.255.255.255:9", "192.168.255.255:9", "172.31.255.255:9", "1.1.1.1:9"].iter().filter_map(|to| {
        let s = std::net::UdpSocket::bind("0.0.0.0:0").ok()?;
        s.connect(to).ok()?;
        match s.local_addr().ok()?.ip() { IpAddr::V4(ip) => Some(ip), IpAddr::V6(_) => None }
    }).chain(std::env::var("NEAR").ok().and_then(|x| x.parse().ok())).collect()
}

/// 第一次掃描時資料庫一直在寫，要存的東西得排隊；選播放機、從那裡出聲不能跟著等，不然畫面會說找不到它。
#[tokio::test]
async fn choosing_does_not_wait_for_the_library() {
    let Some(k) = Kit::new(1.0).await else { return };
    let busy = rusqlite::Connection::open(k.dir.path().join("資料/library.db")).unwrap();
    busy.execute_batch("BEGIN IMMEDIATE").unwrap();
    let play = async {
        assert_eq!(k.act("output", json!({"device": k.device})).await, 200);
        assert_eq!(k.act("play", json!({"ids": k.ids})).await, 200);
        until("在播放機出聲", async || k.fake.now().transport == Transport::Playing).await;
    };
    assert!(tokio::time::timeout(Duration::from_secs(3), play).await.is_ok(), "{}", k.state()["far"]);
    busy.execute_batch("COMMIT").unwrap();
    // 之後有存下來：重開後播放機手上的網址還能用
    let kept = async || rusqlite::Connection::open(k.dir.path().join("資料/library.db")).unwrap().query_row("SELECT count(*) FROM kv WHERE k IN ('feed','far')", [], |r| r.get::<_, i64>(0)).unwrap() == 2;
    until("存下來", kept).await;
    k.stop().await;
}
