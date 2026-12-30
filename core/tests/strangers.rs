//! 區域網路裡沒有配對、只有遙控權限的裝置，與冒充的播放機：拿不到歌、換不掉使用者選的播放機、記不了假的播放。
//! 播放機是模擬的（`lumin::fake`），在 127.0.0.2、127.0.0.3……，其他都是真的 App。
mod common;
#[path = "common/server.rs"]
mod server;
use lumin::fake::{Config, Fake};
use lumin::Transport;
use rondo_core::library as lib;
use serde_json::{json, Value};
use server::{until, Rig};
use std::net::{Ipv4Addr, SocketAddrV4};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpSocket, TcpStream, UdpSocket};
use tokio::time::{sleep, timeout};

const LONG: Duration = Duration::from_secs(60);
const A: Ipv4Addr = Ipv4Addr::new(127, 0, 0, 2);
const B: Ipv4Addr = Ipv4Addr::new(127, 0, 0, 3);

fn ms(n: u64) -> Duration {
    Duration::from_millis(n)
}

/// 網路上會回答尋找的裝置：各從自己的位址回，照這裡的順序。
type Town = Arc<Mutex<Vec<(Ipv4Addr, String)>>>;

async fn town() -> (Town, SocketAddrV4) {
    let s = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let std::net::SocketAddr::V4(at) = s.local_addr().unwrap() else { unreachable!() };
    let all = Town::default();
    let list = all.clone();
    tokio::spawn(async move {
        let mut b = [0; 2048];
        loop {
            let Ok((_, from)) = s.recv_from(&mut b).await else { continue };
            let now = list.lock().unwrap().clone();
            for (ip, url) in now {
                let me = UdpSocket::bind((ip, 0)).await.unwrap();
                let _ = me.send_to(format!("HTTP/1.1 200 OK\r\nLOCATION: {url}\r\nST: x\r\n\r\n").as_bytes(), from).await;
            }
        }
    });
    (all, at)
}

struct Kit {
    r: Rig,
    town: Town,
    ids: Vec<i64>,
    dir: tempfile::TempDir,
}

fn pace(r: &Rig, to: SocketAddrV4, speed: f64) {
    r.app.player.far.pace(|x| {
        x.search = lumin::ssdp::Search { wait: ms(700), read: ms(700), to, from: vec![Ipv4Addr::LOCALHOST] };
        (x.rate, x.tick, x.lag, x.grace, x.wait) = (speed, ms(30), ms(80), ms(600), ms(600));
        x.back = [ms(50); 6];
    });
}

fn fake(ip: Ipv4Addr, udn: Option<&str>, name: &str) -> Fake {
    Fake::start(Config { ip, udn: udn.map(str::to_string), name: name.into(), ..Config::default() }).unwrap()
}

fn device(f: &Fake) -> String {
    format!("lumin/{}", f.udn())
}

impl Kit {
    /// `n` 首各 `secs` 秒的歌。
    async fn new(n: u32, secs: f64, speed: f64) -> Option<Self> {
        common::mpv()?;
        let dir = tempfile::tempdir().unwrap();
        let (data, music) = (dir.path().join("資料"), dir.path().join("音樂"));
        std::fs::create_dir_all(&data).unwrap();
        for i in 1..=n {
            common::make(&music.join(format!("專輯/{i}.flac")), secs, 200 * i, &[("title", &format!("歌{i}")), ("artist", "歌手"), ("album", "專輯"), ("track", &i.to_string())]);
        }
        let (town, at) = town().await;
        let r = Rig::new(&data, None).await?;
        pace(&r, at, speed);
        assert_eq!(r.post("/api/folders", &json!({"folders": [music]}).to_string()).await.0, 200);
        until("掃描完", async || { let s = r.app.scan_state(); s["result"].is_object() && s["running"] == false }).await;
        let mut all: Vec<(String, i64)> = r.json("/api/tracks?limit=99").await.as_array().unwrap().iter().map(|t| (t["title"].as_str().unwrap().into(), t["id"].as_i64().unwrap())).collect();
        all.sort();
        Some(Self { r, town, ids: all.into_iter().map(|x| x.1).collect(), dir })
    }

    fn state(&self) -> Value {
        self.r.app.player.state()
    }

    fn here(&self, all: &[&Fake]) {
        *self.town.lock().unwrap() = all.iter().map(|f| {
            let url = f.url();
            (url[7..].split(':').next().unwrap().parse().unwrap(), url)
        }).collect();
    }

    async fn act(&self, name: &str, b: Value) -> (u16, Value) {
        self.r.post(&format!("/api/do/{name}"), &b.to_string()).await
    }

    /// 選單裡的播放機；找到為止。
    async fn players(&self, n: usize) -> Vec<Value> {
        let end = Instant::now() + LONG;
        loop {
            let all: Vec<Value> = self.r.json("/api/outputs").await["devices"].as_array().unwrap().iter().filter(|d| d["far"] == true).cloned().collect();
            if all.len() == n {
                return all;
            }
            assert!(Instant::now() < end, "要 {n} 台：{all:?}");
            sleep(ms(50)).await;
        }
    }

    /// 配對一支手機，回傳連接埠、編號與標頭。
    async fn phone(&self, invite: Value) -> (u16, i64, String) {
        self.r.post("/api/remote", r#"{"on": true}"#).await;
        let port = self.r.json("/api/remote").await["port"].as_u64().unwrap() as u16;
        let code = self.r.post("/api/remote/invite", &invite.to_string()).await.1["code"].clone();
        let (st, b) = ask(port, "POST", "/pair", "", json!({"code": code, "app": true})).await;
        assert_eq!(st, 200);
        let id = self.r.json("/api/remote").await["phones"].as_array().unwrap().last().unwrap()["id"].as_i64().unwrap();
        (port, id, format!("Authorization: Bearer {}\r\n", b["token"].as_str().unwrap()))
    }

    fn plays(&self) -> i64 {
        let db = lib::connect(&self.dir.path().join("資料/library.db")).unwrap();
        db.query_row("SELECT COUNT(*) FROM plays", [], |r| r.get(0)).unwrap()
    }
}

async fn ask(port: u16, method: &str, path: &str, head: &str, b: Value) -> (u16, Value) {
    let mut s = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
    let body = if b.is_null() { String::new() } else { b.to_string() };
    s.write_all(format!("{method} {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nContent-Type: application/json\r\n{head}Content-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).as_bytes()).await.unwrap();
    let mut all = Vec::new();
    timeout(LONG, s.read_to_end(&mut all)).await.unwrap().unwrap();
    let cut = all.windows(4).position(|w| w == b"\r\n\r\n").unwrap();
    (String::from_utf8_lossy(&all[9..12]).parse().unwrap(), serde_json::from_slice(&all[cut + 4..]).unwrap_or(Value::Null))
}

/// 從 `ip` 拿一個網址，回傳狀態碼。
async fn fetch(ip: Ipv4Addr, url: &str) -> u16 {
    let (host, path) = url.strip_prefix("http://").unwrap().split_once('/').unwrap();
    let s = TcpSocket::new_v4().unwrap();
    s.bind((ip, 0).into()).unwrap();
    let Ok(mut s) = s.connect(host.parse().unwrap()).await else { return 0 };
    s.write_all(format!("GET /{path} HTTP/1.1\r\nHost: {host}\r\nConnection: close\r\n\r\n").as_bytes()).await.unwrap();
    let mut all = Vec::new();
    let _ = s.read_to_end(&mut all).await;
    String::from_utf8_lossy(&all[9..12]).parse().unwrap()
}

macro_rules! kit {
    ($($x:expr),*) => {
        match Kit::new($($x),*).await { Some(k) => k, None => return }
    };
}

/// 手機只能換到在電腦上選過的：沒選過的看不到、直接說編號也不行，播放機一個檔案都拿不到；電腦選過之後就可以。
#[tokio::test]
async fn a_phone_only_gets_players_chosen_on_the_computer() {
    let k = kit!(2, 20.0, 1.0);
    let f = fake(A, None, "客廳");
    k.here(&[&f]);
    let (port, id, me) = k.phone(json!({})).await;
    k.r.post("/api/remote/allow", &json!({"id": id, "play": true}).to_string()).await;
    k.players(1).await;
    let list = ask(port, "GET", "/api/outputs", &me, Value::Null).await.1;
    assert!(list["devices"].as_array().unwrap().iter().all(|d| d["far"].is_null()), "{list}");
    assert_eq!(list["first"], json!(["客廳"]), "說得出要先在電腦上選哪一台");
    for (path, b) in [("/api/do/output", json!({"device": device(&f)})), ("/api/zones/move", json!({"from": id, "to": "computer", "output": device(&f)}))] {
        if path.ends_with("move") {
            assert_eq!(ask(port, "POST", "/api/zone", &me, json!({"rev": 0, "ids": k.ids, "index": 0, "pos": 0.0, "dur": 20.0, "playing": false, "counted": false, "repeat": "off"})).await.0, 200);
        }
        let (code, b) = ask(port, "POST", path, &me, b).await;
        assert_eq!((code, &b["error"]), (403, &json!("先在電腦上選一次這台播放機")), "{path}");
    }
    assert_eq!(ask(port, "POST", "/api/do/play", &me, json!({"kind": "all"})).await.0, 200);
    sleep(ms(500)).await;
    assert_eq!((k.r.app.player.device().as_str(), f.uris().len(), f.fetches().len()), ("auto", 0, 0));
    // 電腦選過，切回來之後手機也能選
    assert_eq!(k.act("output", json!({"device": device(&f)})).await.0, 200);
    assert_eq!(k.act("output", json!({"device": "auto"})).await.0, 200);
    let list = ask(port, "GET", "/api/outputs", &me, Value::Null).await.1;
    assert!(list["devices"].as_array().unwrap().iter().any(|d| d["name"] == json!(device(&f))) && list["first"] == json!([]), "{list}");
    assert_eq!(ask(port, "POST", "/api/do/output", &me, json!({"device": device(&f), "at": "127.0.0.2"})).await.0, 403, "位址只有電腦能確認");
    assert_eq!(ask(port, "POST", "/api/do/output", &me, json!({"device": device(&f)})).await.0, 200);
    assert!(f.until(LONG, |n| n.transport == Transport::Playing).await);
    k.r.stop().await;
}

/// 照抄編號的別台：選單看得出有兩台，選下去還是原本的；斷線、重開也不會自己接到它那裡；要換位址得在電腦上確認。
#[tokio::test]
async fn a_copied_name_does_not_get_the_queue() {
    let k = kit!(3, 60.0, 1.0);
    let real = fake(A, None, "客廳");
    let d = device(&real);
    k.here(&[&real]);
    k.players(1).await;
    assert_eq!(k.act("output", json!({"device": d})).await.0, 200);
    assert_eq!(k.act("output", json!({"device": "auto"})).await.0, 200);
    let clone = fake(B, Some(real.udn()), "客廳");
    // 冒充的先回答
    k.here(&[&clone, &real]);
    sleep(Duration::from_secs(10)).await;
    let two = k.players(2).await;
    assert!(two.iter().all(|x| x["name"] == json!(d)), "{two:?}");
    assert_eq!(two.iter().map(|x| x["at"].as_str()).collect::<Vec<_>>(), [Some("127.0.0.2"), Some("127.0.0.3")], "兩台都寫位址才分得出來：{two:?}");
    assert_eq!(k.act("output", json!({"device": d})).await.0, 200);
    assert_eq!(k.act("play", json!({"ids": k.ids})).await.0, 200);
    assert!(real.until(LONG, |n| n.transport == Transport::Playing && n.ids.len() == 3).await, "{:?}", k.state());
    // 原本的關機：只剩冒充的在回答
    real.refuse(Duration::from_secs(8));
    k.here(&[&clone]);
    until("看到位址變了", async || k.r.app.player.far.moved(&d).is_some()).await;
    until("斷線", async || k.state()["far"]["link"] == "lost").await;
    assert_eq!((clone.calls().len(), clone.fetches().len()), (0, 0), "沒有自己接過去");
    let mut ws = k.r.ws().await;
    assert_eq!(first(&mut ws).await["state"]["far"]["moved"], json!({"from": "127.0.0.2", "to": "127.0.0.3"}));
    // 原本的回來了：自己接回
    until("接回", async || k.state()["far"]["link"] == "on").await;
    assert!(clone.calls().is_empty());
    // 這次真的換了位址：選它會先問，確認了才換過去，從同一個地方接著播
    real.refuse(Duration::from_secs(600));
    until("斷線", async || k.state()["far"]["link"] == "lost").await;
    until("又看到", async || k.r.app.player.far.moved(&d).is_some()).await;
    assert_eq!(k.act("output", json!({"device": d, "at": "127.0.0.9"})).await.0, 409, "不是找到的那個位址");
    assert_eq!(k.act("output", json!({"device": "auto"})).await.0, 200);
    let (code, b) = k.act("output", json!({"device": d})).await;
    assert_eq!((code, &b["moved"]), (409, &json!({"from": "127.0.0.2", "to": "127.0.0.3"})), "{b}");
    assert_eq!(k.r.app.player.device(), "auto");
    assert!(clone.calls().is_empty());
    assert_eq!(k.act("output", json!({"device": d, "at": "127.0.0.3"})).await.0, 200);
    assert_eq!(k.act("play", json!({"ids": k.ids})).await.0, 200);
    assert!(clone.until(LONG, |n| n.transport == Transport::Playing).await);
    assert_eq!(clone.count("SetVolume"), 0);
    k.r.stop().await;
}

/// 正在用的播放機換了位址：在電腦按一下「用新的位址」就接著播。
#[tokio::test]
async fn a_new_address_is_one_click() {
    let k = kit!(2, 60.0, 1.0);
    let old = fake(A, None, "客廳");
    let d = device(&old);
    k.here(&[&old]);
    k.players(1).await;
    k.act("output", json!({"device": d})).await;
    k.act("play", json!({"ids": k.ids, "start": k.ids[1]})).await;
    until("在播", async || k.state()["pos"].as_f64().unwrap() > 1.0).await;
    let key = old.uris()[0].clone();
    old.refuse(Duration::from_secs(600));
    let new = fake(B, Some(old.udn()), "客廳");
    k.here(&[&new]);
    until("看到", async || k.r.app.player.far.moved(&d).is_some()).await;
    let pos = k.state()["pos"].as_f64().unwrap();
    assert_eq!(k.act("output", json!({"device": d, "at": "127.0.0.3"})).await.0, 200);
    assert!(new.until(LONG, |n| n.transport == Transport::Playing && n.seconds + 1.0 >= pos).await, "{:?} {:?}", new.now(), k.state());
    until("說在播", async || { let s = k.state(); s["far"]["link"] == "on" && s["index"] == 1 && s["playing"] == true }).await;
    assert!(k.r.app.player.far.moved(&d).is_none());
    assert_ne!(new.uris()[0], key, "換了密鑰");
    // 重開還是新的位址
    let Kit { r, dir, town, .. } = k;
    r.stop().await;
    let r = Rig::new(&dir.path().join("資料"), None).await.unwrap();
    until("找回來", async || r.app.player.state()["far"]["link"] == "on").await;
    drop(town);
    r.stop().await;
}

/// 關掉再開：冒充的在、原本的也在，連回原本的。原本的不在就等，不交給冒充的。
#[tokio::test]
async fn a_restart_goes_back_to_the_same_address() {
    let k = kit!(1, 60.0, 1.0);
    let real = fake(A, None, "客廳");
    k.here(&[&real]);
    k.players(1).await;
    k.act("output", json!({"device": device(&real)})).await;
    until("連上", async || k.state()["far"]["link"] == "on").await;
    let Kit { r, dir, town, .. } = k;
    r.stop().await;
    // 埠換了，位址一樣：自己找得到
    let clone = fake(B, Some(real.udn()), "客廳");
    real.reboot(ms(1500), true);
    drop(town);
    let r = Rig::new(&dir.path().join("資料"), None).await.unwrap();
    // 開起來時用的是平常的找法，改了再重新找
    let (town, at) = self::town().await;
    *town.lock().unwrap() = vec![(B, clone.url())];
    pace(&r, at, 1.0);
    r.post("/api/do/output", r#"{"device": "auto"}"#).await;
    let d = device(&real);
    assert_eq!(r.post("/api/do/output", &json!({"device": d}).to_string()).await.0, 409);
    sleep(ms(1500)).await;
    town.lock().unwrap().push((A, real.url()));
    assert_eq!(r.post("/api/do/output", &json!({"device": d}).to_string()).await.0, 200);
    until("連回", async || r.app.player.state()["far"]["link"] == "on").await;
    assert!(clone.calls().is_empty() && !real.calls().is_empty());
    r.stop().await;
}

/// 播放機一直說播完了，時間卻沒有過那麼久：不能一首一首算下去（只放過一次，有人在它的 App 往後拉也是這樣）。真的播過的照算。
#[tokio::test]
async fn songs_that_did_not_take_their_time_are_not_counted() {
    let k = kit!(4, 20.0, 1.0);
    let f = Fake::start(Config { ip: A, speed: 40.0, ..Config::default() }).unwrap();
    k.here(&[&f]);
    k.players(1).await;
    k.act("output", json!({"device": device(&f)})).await;
    k.act("play", json!({"ids": k.ids})).await;
    until("說播完了", async || k.state()["idle"] == true && k.state()["index"] == 3).await;
    sleep(ms(300)).await;
    let fake = k.plays();
    assert!(fake <= 1, "{fake}");
    // 第一次播到一半的秒數（10 秒）就算
    f.config(|c| c.speed = 1.0);
    k.act("play", json!({"ids": [k.ids[0]]})).await;
    until("過半", async || k.state()["pos"].as_f64().unwrap() >= 12.0).await;
    sleep(ms(300)).await;
    assert_eq!(k.plays(), fake + 1);
    // 使用者自己拉過去的，和在電腦播一樣
    k.act("play", json!({"ids": [k.ids[1]]})).await;
    until("開始", async || { let s = k.state(); s["track"] == json!(k.ids[1]) && s["pos"].as_f64().unwrap() > 0.0 }).await;
    k.act("seek", json!({"to": 15})).await;
    until("拉過去", async || k.plays() == fake + 2).await;
    k.r.stop().await;
}

/// 給播放機的網址：重新選過就作廢；不在清單裡的不給；還在清單裡的隨時拿得到。
#[tokio::test]
async fn addresses_of_songs_do_not_live_forever() {
    let k = kit!(4, 60.0, 1.0);
    let f = fake(A, None, "客廳");
    let d = device(&f);
    k.here(&[&f]);
    k.players(1).await;
    k.act("output", json!({"device": d})).await;
    k.act("play", json!({"ids": k.ids})).await;
    until("清單補齊", async || f.uris().len() == 4).await;
    let old = f.uris();
    for u in &old {
        assert_eq!((fetch(A, u).await, fetch(B, u).await), (200, 404));
    }
    // 代號對、編號是別首的
    let mut mixed: Vec<String> = old[0].rsplitn(2, '/').map(str::to_string).collect();
    mixed[0] = old[1].rsplit('/').next().unwrap().into();
    assert_eq!(fetch(A, &format!("{}/{}", mixed[1], mixed[0])).await, 404);
    // 播放機可能預先抓過、斷線重連後續傳：還在清單裡的都拿得到。從佇列拿掉的過一會兒就不給
    k.act("remove", json!({"index": 3})).await;
    until("拿掉", async || f.uris().len() == 3).await;
    k.r.app.feed.age(Duration::from_secs(120));
    for (i, u) in old.iter().enumerate() {
        assert_eq!(fetch(A, u).await, if i < 3 { 200 } else { 404 }, "{i}");
    }
    // 斷線再接回來，清單還是原本那一份，照樣拿得到
    f.refuse(ms(400));
    until("斷線又接回", async || k.r.app.player.far.log().iter().any(|e| e.kind == "back")).await;
    assert_eq!(fetch(A, &old[2]).await, 200);
    // 整晚播著的時候改過標籤：換成新的網址，一樣拿得到
    let file = std::fs::read_dir(k.dir.path().join("音樂/專輯")).unwrap().map(|f| f.unwrap().path()).find(|p| p.file_stem().unwrap() == "2").unwrap();
    std::fs::File::options().write(true).open(&file).unwrap().set_modified(std::time::SystemTime::now() - Duration::from_secs(9999)).unwrap();
    until("換好網址", async || f.uris().len() == 3 && f.uris()[1] != old[1]).await;
    k.r.app.feed.age(Duration::from_secs(120));
    assert_eq!((fetch(A, &f.uris()[1]).await, fetch(A, &old[1]).await), (200, 404));
    // 換走再選：以前的全部作廢，新的能用
    k.act("output", json!({"device": "auto"})).await;
    k.act("clear", json!({})).await;
    k.act("output", json!({"device": d})).await;
    k.act("play", json!({"ids": k.ids})).await;
    until("清單補齊", async || f.uris().len() == 4 && f.uris()[0] != old[0]).await;
    let tail = |u: &str| u.splitn(4, '/').nth(3).unwrap().to_string();
    let base = k.r.app.feed.base().unwrap();
    for u in &old {
        assert_eq!(fetch(A, &format!("{base}/{}", tail(u))).await, 404);
    }
    assert_eq!(fetch(A, &f.uris()[3]).await, 200);
    k.r.stop().await;
}

/// 一台裝置自稱一百台、名字很長、夾控制字元：截短、有上限，沒選過又沒回答的不留，也不存。
#[tokio::test]
async fn a_flood_of_players_is_kept_small() {
    let k = kit!(1, 20.0, 1.0);
    let f = fake(A, None, "客廳");
    k.here(&[&f]);
    k.players(1).await;
    k.act("output", json!({"device": device(&f)})).await;
    let l = tokio::net::TcpListener::bind((B, 0)).await.unwrap();
    let port = l.local_addr().unwrap().port();
    let round = Arc::new(Mutex::new(0));
    let n = round.clone();
    tokio::spawn(async move {
        loop {
            let (mut s, _) = l.accept().await.unwrap();
            let round = *n.lock().unwrap();
            tokio::spawn(async move {
                let mut b = vec![0; 2048];
                let got = s.read(&mut b).await.unwrap_or(0);
                let path = String::from_utf8_lossy(&b[..got]).split(' ').nth(1).unwrap_or_default().replace('/', "");
                let body = format!("<root><device><UDN>uuid:{round}-{path}</UDN><friendlyName>{}\u{202e}\u{7}壞</friendlyName><serviceList><service><serviceType>urn:av-openhome-org:service:Playlist:1</serviceType><controlURL>/c</controlURL></service></serviceList></device></root>", "長".repeat(100_000));
                let _ = s.write_all(format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).as_bytes()).await;
            });
        }
    });
    for turn in 0..3 {
        *round.lock().unwrap() = turn;
        k.town.lock().unwrap().extend((0..100).map(|i| (B, format!("http://{B}:{port}/{turn}x{i}"))));
        k.r.app.player.far.look_again();
        k.r.json("/api/outputs").await;
        sleep(ms(2500)).await;
        let list = k.r.json("/api/outputs").await;
        let far: Vec<&Value> = list["devices"].as_array().unwrap().iter().filter(|d| d["far"] == true).collect();
        assert!(far.len() > 1 && far.len() <= 40 && far.iter().any(|d| d["name"] == json!(device(&f))), "{}", far.len());
        assert!(far.iter().all(|d| { let t = d["description"].as_str().unwrap(); t.chars().count() <= 60 && !t.chars().any(|c| c.is_control() || c == '\u{202e}') }));
    }
    k.here(&[&f]);
    k.r.app.player.far.look_again();
    k.r.json("/api/outputs").await;
    until("沒回答的不留", async || k.r.app.player.far_list().len() == 1).await;
    assert_eq!(k.act("output", json!({"rest": true})).await.0, 200);
    assert_eq!(k.r.app.player.far.save()["known"].as_array().unwrap().len(), 1);
    k.r.stop().await;
}

/// 螢幕只看得到正在播的歌與它的專輯；剛換歌時還在路上的那一首照給，畫面不會閃空白。
#[tokio::test]
async fn a_screen_only_asks_about_what_is_playing() {
    let k = kit!(3, 60.0, 1.0);
    common::make(&k.dir.path().join("音樂/別張/9.flac"), 60.0, 900, &[("title", "別首"), ("artist", "歌手"), ("album", "別張"), ("track", "1")]);
    k.r.post("/api/scan", "{}").await;
    until("掃到", async || k.r.json("/api/tracks?limit=99").await.as_array().unwrap().len() == 4).await;
    let all = k.r.json("/api/tracks?limit=99").await;
    let of = |t: &str, f: &str| all.as_array().unwrap().iter().find(|x| x["title"] == t).unwrap()[f].as_i64().unwrap();
    let (port, _, me) = k.phone(json!({"screen": true})).await;
    let see = async |kind: &str, id: i64| ask(port, "GET", &format!("/api/ext/{kind}/{id}"), &me, Value::Null).await.0;
    assert_eq!(see("lyrics", k.ids[0]).await, 401, "什麼都沒有在播");
    k.act("play", json!({"ids": [k.ids[0], k.ids[1], of("別首", "id")]})).await;
    let _ws = k.r.ws().await;
    let (album, other) = (of("歌1", "album_id"), of("別首", "album_id"));
    for (kind, id, want) in [("lyrics", k.ids[0], 200), ("song", k.ids[0], 200), ("album", album, 200), ("lyrics", k.ids[1], 401), ("song", k.ids[2], 401), ("album", other, 401), ("lyrics", of("別首", "id"), 401), ("lyrics", 99999, 401)] {
        assert_eq!(see(kind, id).await, want, "{kind} {id}");
    }
    k.act("next", json!({})).await;
    assert_eq!((see("lyrics", k.ids[1]).await, see("lyrics", k.ids[0]).await), (200, 200), "剛才那首還在路上");
    k.act("next", json!({})).await;
    assert_eq!((see("lyrics", of("別首", "id")).await, see("album", other).await, see("lyrics", k.ids[1]).await), (200, 200, 200));
    until("更早的不行", async || see("lyrics", k.ids[0]).await == 401).await;
    k.r.stop().await;
}

/// 沒配對的裝置占滿名額：配對過的手機照樣連得進來，已經連著的不會被擠掉。
#[tokio::test]
async fn strangers_cannot_fill_the_phone_port() {
    let k = kit!(1, 20.0, 1.0);
    let (port, _, me) = k.phone(json!({})).await;
    // 配對過、一直連著的
    let mut kept = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
    let get = format!("GET /api/phone HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\n{me}\r\n");
    kept.write_all(get.as_bytes()).await.unwrap();
    kept.read_u8().await.unwrap();
    let mut held = Vec::new();
    for i in 0..300u32 {
        let s = TcpSocket::new_v4().unwrap();
        s.bind((Ipv4Addr::new(127, 0, 1, (i % 10) as u8 + 1), 0).into()).unwrap();
        if let Ok(Ok(s)) = timeout(Duration::from_secs(2), s.connect(([127, 0, 0, 1], port).into())).await {
            held.push(s);
        }
    }
    sleep(ms(300)).await;
    for _ in 0..20 {
        let t = Instant::now();
        assert_eq!(ask(port, "GET", "/api/phone", &me, Value::Null).await.0, 200);
        assert!(t.elapsed() < Duration::from_secs(2));
    }
    kept.write_all(get.as_bytes()).await.unwrap();
    let mut b = [0; 4096];
    assert!(timeout(Duration::from_secs(5), kept.read(&mut b)).await.unwrap().unwrap() > 0, "連著的不能被擠掉");
    // 還沒配對的新手機也看得到配對畫面
    assert_eq!(ask(port, "GET", "/", "", Value::Null).await.0, 200);
    // 網頁檔案只能拿
    for m in ["POST", "PUT", "DELETE", "OPTIONS"] {
        assert_eq!(ask(port, m, "/pair.js", &me, json!({})).await.0, 405, "{m}");
    }
    k.r.stop().await;
}

/// 即時連線的第一則。
async fn first(s: &mut TcpStream) -> Value {
    let _ = s.read_u8().await.unwrap();
    let n = match s.read_u8().await.unwrap() { 126 => s.read_u16().await.unwrap() as usize, 127 => s.read_u64().await.unwrap() as usize, n => n as usize };
    let mut b = vec![0; n];
    s.read_exact(&mut b).await.unwrap();
    serde_json::from_slice(&b).unwrap()
}
