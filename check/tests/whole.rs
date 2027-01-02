//! 對模擬的播放機跑完整的檢查，像使用的人那樣從網頁按按鈕。兩種脾氣都跑，時間加速。
//! 每一次都對：清單、音量、來源還原了沒有，報告有沒有個資。

use check::page::Ui;
use check::run::{run, steps, Config};
use lumin::fake::{wav, Asleep, Config as Setup, Fake, Files, Halt, Like, Other};
use lumin::http::{self, Url};
use lumin::{Track, Transport};
use serde_json::{json, Value};
use std::net::Ipv4Addr;
use std::time::{Duration, Instant};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

const SPEED: f64 = 12.0;
/// 使用的人的秘密：報告裡一個都不能有
const TITLES: [&str; 3] = ["祕密的歌", "Secret Song", "君の知らない物語"];
const ROOM: &str = "Bob的客廳";

struct House {
    fake: Fake,
    _files: Files,
    cfg: Config,
    uris: Vec<String>,
}

fn setup(like: Like) -> Setup {
    Setup { name: ROOM.into(), speed: SPEED, like, keep: false, ..Setup::default() }
}

/// 一台播放機，清單裡已經有三首使用的人的歌；一台 L2，一個網路資料夾
async fn house(cfg: Setup) -> House {
    let fake = Fake::start(cfg).unwrap();
    let files = Files::start(Ipv4Addr::LOCALHOST).unwrap();
    let mut uris = Vec::new();
    for (i, t) in TITLES.iter().enumerate() {
        let url = files.put(&format!("private-{i}.wav"), "audio/wav", wav(30.0, 44100, 300.0));
        let didl = Track { url: url.clone(), title: (*t).into(), mime: "audio/wav".into(), ..Track::default() }.didl();
        fake.others(Other::Add { uri: url.clone(), didl });
        uris.push(url);
    }
    let song = |n: &str| files.put(n, "audio/x-flac", wav(20.0, 44100, 500.0));
    let server = l2([song("l2-secret-a.flac"), song("l2-secret-b.flac")]).await;
    let cfg = Config { search: fake.search(), servers: vec![server], remote: fake.remote(), smb: smb().await, speed: SPEED };
    House { fake, _files: files, cfg, uris }
}

/// 音樂伺服器：最上層有一個空的資料夾和一個裡面有歌的
async fn l2(songs: [String; 2]) -> Url {
    let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = Url::parse(&format!("http://{}/d.xml", l.local_addr().unwrap())).unwrap();
    tokio::spawn(async move {
        while let Ok((mut c, _)) = l.accept().await {
            let songs = songs.clone();
            tokio::spawn(async move {
                let mut got = Vec::new();
                let mut buf = [0; 4096];
                loop {
                    let n = c.read(&mut buf).await.unwrap_or(0);
                    got.extend(&buf[..n]);
                    let s = String::from_utf8_lossy(&got);
                    if n == 0 || s.starts_with("GET") && s.contains("\r\n\r\n") || s.contains("</s:Envelope>") {
                        break;
                    }
                }
                let s = String::from_utf8_lossy(&got).into_owned();
                let body = if s.starts_with("GET") {
                    "<root><device><friendlyName>小明的 L2</friendlyName><manufacturer>Pixel Magic Systems</manufacturer><modelName>LUMIN L2</modelName>\
                     <serialNumber>L2SN00998877</serialNumber><UDN>uuid:aaaabbbb-0000-1111-2222-ccccddddeeee</UDN><serviceList><service>\
                     <serviceType>urn:schemas-upnp-org:service:ContentDirectory:1</serviceType><controlURL>/c</controlURL></service></serviceList></device></root>"
                        .to_owned()
                } else {
                    let inner = if s.contains("<ObjectID>0<") {
                        "<container id=\"empty\"><title>最近</title></container><container id=\"art\"><title>歌手</title></container>".to_owned()
                    } else if s.contains("<ObjectID>art<") {
                        let one = |u: &String| format!("<item id=\"x\"><title>L2 的祕密</title><res protocolInfo=\"http-get:*:image/jpeg:*\">http://127.0.0.1/a.jpg</res><res protocolInfo=\"http-get:*:audio/x-flac:*\" sampleFrequency=\"44100\">{u}</res></item>");
                        songs.iter().map(one).collect()
                    } else {
                        String::new()
                    };
                    let didl = lumin::xml::escape(&format!("<DIDL-Lite>{inner}</DIDL-Lite>"));
                    format!("<s:Envelope><s:Body><u:BrowseResponse><Result>{didl}</Result></u:BrowseResponse></s:Body></s:Envelope>")
                };
                let _ = c.write_all(format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n{body}", body.len()).as_bytes()).await;
            });
        }
    });
    url
}

/// 會說 SMB 3.0.2 的
async fn smb() -> u16 {
    let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = l.local_addr().unwrap().port();
    tokio::spawn(async move {
        while let Ok((mut c, _)) = l.accept().await {
            let mut b = [0; 112];
            let _ = c.read_exact(&mut b).await;
            let mut out = vec![0; 4 + 64 + 64];
            out[3] = 128;
            out[4..8].copy_from_slice(b"\xfeSMB");
            out[72..74].copy_from_slice(&0x0302u16.to_le_bytes());
            let _ = c.write_all(&out).await;
        }
    });
    port
}

async fn send(url: &Url, path: &str, body: &[u8]) -> u16 {
    http::ask("POST", &url.join(path).unwrap(), &[], body, Duration::from_secs(20), 1 << 20).await.unwrap().status
}

async fn state(url: &Url) -> Value {
    let r = http::get(&url.join("state").unwrap(), Duration::from_secs(20), 1 << 24).await.unwrap();
    serde_json::from_slice(&r.body).unwrap()
}

/// 平常的回答：都好、都可以
fn agree(key: &str) -> &'static str {
    match key {
        "start" => "go",
        "hear_row" => "all",
        "join_flac" | "join_wav" | "hear_aiff" | "hear_dsf" | "hear_l2" => "fine",
        "app" => "both",
        "fixed" => "adjustable",
        "songs" | "firewall" => "skip",
        "press" => "on",
        k if k.starts_with("hear_yours") => "fine",
        "which" | "which_l2" => "0",
        _ => "yes",
    }
}

/// 像使用的人那樣看著網頁按。`each` 每次畫面變了就叫一次，回 `true` 就按停止。回傳報告（中文、英文）
async fn person(url: Url, answer: impl Fn(&str) -> String, mut each: impl FnMut(&Value) -> bool) -> [String; 2] {
    let begin = Instant::now();
    let mut last = Value::Null;
    loop {
        assert!(begin.elapsed() < Duration::from_secs(150), "太久：{last}");
        let s = state(&url).await;
        if s["over"] == true {
            return [0, 1].map(|i| s["report"][i].as_str().unwrap().to_owned());
        }
        if s != last {
            last = s.clone();
            if each(&s) {
                send(&url, "stop", b"").await;
            }
        }
        if let Some(q) = s["ask"].as_object() {
            let key = q["key"].as_str().unwrap();
            let said = json!({"id": q["id"], "key": answer(key), "text": ""}).to_string();
            let status = send(&url, "answer", said.as_bytes()).await;
            assert!(status == 200 || s["stopping"] == true || state(&url).await["ask"] != s["ask"], "{key} 沒有這個回答");
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

async fn check(h: &House, answer: impl Fn(&str) -> String, each: impl FnMut(&Value) -> bool) -> [String; 2] {
    let ui = Ui::new(steps());
    let url = Url::parse(&ui.open(0).await.unwrap()).unwrap();
    tokio::join!(run(ui, h.cfg.clone()), person(url, answer, each)).1
}

fn data(report: &str) -> Value {
    serde_json::from_str(&report[report.find("\n{").unwrap()..]).unwrap()
}

/// 報告裡不能有的，全部掃一遍
fn clean(h: &House, reports: &[String; 2]) {
    let udn = h.fake.udn().trim_start_matches("uuid:").to_owned();
    let mut bad: Vec<String> = TITLES.iter().map(|s| (*s).to_owned()).collect();
    bad.extend([udn, ROOM.into(), "Bob".into(), "127.0.0.1".into(), "http://".into(), "小明".into(), "祕密".into(), "secret".into()]);
    bad.extend(["private-", "00998877", "aaaabbbb", "/tmp", "rondo-check/", "192.168."].map(str::to_owned));
    bad.extend(h.uris.clone());
    for r in reports {
        let low = r.to_lowercase();
        for b in &bad {
            assert!(!low.contains(&b.to_lowercase()), "報告裡有 {b}：\n{r}");
        }
        // 再用一般的規則掃一次。細節裡的數字是檔案大小，只看字
        let top = &r[..r.find("\n{").unwrap()];
        assert_eq!(check::report::clean(top), top);
        words(&data(r), &|w| assert_eq!(check::report::clean(w), w));
    }
}

fn words(v: &Value, f: &dyn Fn(&str)) {
    match v {
        Value::String(s) => f(s),
        Value::Array(a) => a.iter().for_each(|v| words(v, f)),
        Value::Object(o) => o.iter().for_each(|(k, v)| {
            f(k);
            words(v, f)
        }),
        _ => {}
    }
}

fn restored(h: &House, was: &lumin::fake::Now) {
    let now = h.fake.now();
    assert_eq!(h.fake.uris(), h.uris, "清單");
    assert_eq!((now.volume, now.mute, now.source, now.repeat, now.shuffle, now.standby), (was.volume, was.mute, was.source, was.repeat, was.shuffle, was.standby));
    assert_ne!(now.transport, Transport::Playing);
}

/// 所有動過音量的
fn volumes(h: &House) -> Vec<String> {
    let all = h.fake.calls();
    all.iter().filter(|c| c.action.contains("Volume") && c.action != "Volume" || c.action.contains("Mute") && c.action != "Mute").map(|c| c.args.first().map_or(c.action.clone(), |a| a.1.clone())).collect()
}

fn yes(k: &str) -> String {
    agree(k).to_owned()
}

#[tokio::test]
async fn whole() {
    for like in Like::ALL {
        let h = house(setup(like)).await;
        let was = h.fake.now();
        let r = check(&h, yes, |_| false).await;
        println!("{}", r[0]);
        restored(&h, &was);
        clean(&h, &r);
        // 只往小調兩格，再調回來
        assert_eq!(volumes(&h), ["48", "50"]);
        let d = data(&r[0]);
        let open = like == Like::OpenHome;
        assert_eq!(d["finished"], true, "{d:#}");
        assert_eq!(d["errors"], Value::Null, "{d:#}");
        assert_eq!((&d["restored"], &d["queue_restored"], &d["volume_same"]), (&json!(true), &json!(true), &json!(true)));
        assert_eq!(d["queue_rebuilt"], Value::Null);
        assert_eq!(d["row"]["halted_after"], json!([]));
        for (k, up, oh) in [
            ("play_again_restarts", json!(false), json!(true)),
            ("delete_playing_goes_on", json!(false), json!(true)),
            ("id_array_changed_right_away", json!(true), json!(false)),
            ("insert_after_unknown", json!("accepted"), json!(800)),
        ] {
            assert_eq!(d[k], if open { oh } else { up }, "{k}");
        }
        assert_eq!(d["after_seek_while_paused"]["transport"], if open { "Playing" } else { "Paused" });
        assert_eq!(d["missing_result"]["went_on"], open);
        assert_eq!(d["uses_range"], true);
        assert!(d["cut_result"]["back_from"].as_u64().unwrap() > 1_000_000, "{}", d["cut_result"]);
        assert_eq!(d["cut_result"]["next_played"], true);
        // 換歌的間隔：模擬機沒有間隔，量到的不能離譜
        let gaps: Vec<f64> = d["gaps"].as_array().unwrap().iter().map(|g| g["extra_s"].as_f64().unwrap()).collect();
        assert!(gaps.len() == 5 && gaps.iter().all(|g| g.abs() < 1.5), "{gaps:?}");
        assert_eq!(d["l2_songs"].as_array().unwrap().len(), 2);
        assert!(d["l2_play"]["started_after_s"].is_number() && d["l2_next_after_s"].is_number(), "{d:#}");
        assert_eq!(d["l2_file"]["range"], true);
        assert_eq!(d["smb"], "New(770)");
        assert_eq!(d["in_standby"], json!({"queue": true, "description": true, "search": true}));
        for k in ["standby_openhome", "wake_udp", "standby_udp", "wake_openhome"] {
            assert!(d["power_s"][k].is_number(), "{k}");
        }
        assert_eq!(d["play_in_standby"], json!({"error": null, "plays": true, "still_standby": !open}));
        // 兩種語言的資料一樣
        assert_eq!(data(&r[1]), d);
    }
}

/// 真的播放機（upmpdcli + mpd），`tests/check-real.sh` 會開好。時間照實走，約七分鐘
#[tokio::test]
async fn real() {
    let Ok(ip) = std::env::var("CHECK_REAL") else { return };
    let ip: Ipv4Addr = ip.parse().unwrap();
    let name = std::env::var("CHECK_NAME").unwrap();
    let mut cfg = Config::default();
    cfg.search.from = vec![ip];
    cfg.smb = std::env::var("CHECK_SMB").map_or(445, |p| p.parse().unwrap());
    let d = lumin::ssdp::find(&cfg.search).await.into_iter().find(|d| d.name == name).expect("找不到開好的那一台");
    let p = lumin::Player::new(d);
    let files = Files::start(ip).unwrap();
    let mut uris = Vec::new();
    p.delete_all().await.unwrap();
    let mut last = 0;
    for (i, t) in TITLES.iter().enumerate() {
        let url = files.put(&format!("private-{i}.wav"), "audio/wav", wav(30.0, 44100, 300.0));
        last = p.insert(last, &url, &Track { url: url.clone(), title: (*t).into(), mime: "audio/wav".into(), ..Track::default() }.didl()).await.unwrap();
        uris.push(url);
    }
    p.set_volume(40).await.unwrap();
    p.set_repeat(true).await.unwrap();
    p.play().await.unwrap();
    tokio::time::sleep(Duration::from_secs(3)).await;
    // 盯著音量：從頭到尾只能是 40 或 38
    let seen = std::cell::RefCell::new(std::collections::BTreeSet::new());
    let watch = async {
        loop {
            if let Ok(v) = p.volume().await {
                seen.borrow_mut().insert(v);
            }
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
    };
    let ui = Ui::new(steps());
    let url = Url::parse(&ui.open(0).await.unwrap()).unwrap();
    // 同一個網路上可能有別人的模擬機，選名字對的
    let pick = |s: &Value| {
        let q = &s["ask"];
        let key = q["key"].as_str().unwrap();
        let want = if key == "which_l2" { "RondoL2" } else { &name };
        let mine = q["buttons"].as_array().unwrap().iter().find(|b| key.starts_with("which") && b["text"][0].as_str().unwrap().contains(want));
        mine.map_or(yes(key), |b| b["key"].as_str().unwrap().to_owned())
    };
    let person = async {
        loop {
            let s = state(&url).await;
            if s["over"] == true {
                return [0, 1].map(|i| s["report"][i].as_str().unwrap().to_owned());
            }
            if s["ask"].is_object() {
                let said = json!({"id": s["ask"]["id"], "key": pick(&s)}).to_string();
                send(&url, "answer", said.as_bytes()).await;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    };
    let begin = Instant::now();
    let r = tokio::select! { r = async { tokio::join!(run(ui.clone(), cfg), person).1 } => r, () = watch => unreachable!() };
    println!("{}\n花了 {:?}", r[0], begin.elapsed());
    let ids = p.ids().await.unwrap().1;
    let now: Vec<String> = p.read_list(&ids).await.unwrap().into_iter().map(|e| e.uri).collect();
    assert_eq!(now, uris);
    assert_eq!((p.volume().await.unwrap(), p.repeat().await.unwrap(), p.shuffle().await.unwrap()), (40, true, false));
    assert!(seen.borrow().iter().all(|v| [38, 40].contains(v)), "{:?}", seen.borrow());
    let d = data(&r[0]);
    assert_eq!((&d["finished"], &d["restored"], &d["queue_restored"]), (&json!(true), &json!(true), &json!(true)));
    for b in TITLES.into_iter().chain(["private-", "http://", "/tmp", &*ip.to_string(), &*name]) {
        assert!(!r[0].contains(b) && !r[1].contains(b), "報告裡有 {b}");
    }
}

/// 全部說不要：不出聲、不動音量、不動清單、不待機
#[tokio::test]
async fn refused() {
    let h = house(setup(Like::OpenHome)).await;
    let was = h.fake.now();
    h.fake.forget();
    let no = |k: &str| match k {
        "play" | "volume" | "standby" => "no".into(),
        k => yes(k),
    };
    let r = check(&h, no, |_| false).await;
    clean(&h, &r);
    restored(&h, &was);
    let read = ["Standby", "SourceXml", "SourceIndex", "TracksMax", "ProtocolInfo", "IdArray", "ReadList", "Id", "TransportState", "Time", "Repeat", "Shuffle", "Volume", "Mute", "Characteristics", "Model", "Product", "Manufacturer"];
    for c in h.fake.calls() {
        assert!(read.contains(&c.action.as_str()), "動了 {}", c.action);
    }
}

/// 在任何地方按停止，都要還原
#[tokio::test]
async fn stopped_anywhere() {
    for like in Like::ALL {
        let mut done = false;
        let mut at = 2;
        while !done {
            let h = house(Setup { standby: at % 5 == 0, ..setup(like) }).await;
            h.fake.config(|c| c.lag = Duration::from_millis(80));
            let was = h.fake.now();
            let (mut n, mut hit) = (0, false);
            let r = check(&h, yes, |_| {
                n += 1;
                hit |= n == at;
                hit
            })
            .await;
            restored(&h, &was);
            clean(&h, &r);
            let v = volumes(&h);
            assert!(v.is_empty() || v == ["48", "50"], "{v:?}");
            done = !hit;
            at += if like == Like::Upmpdcli { 2 } else { 3 };
        }
        assert!(at > 20, "沒有走到後面：{at}");
    }
}

/// L2 的歌剛放進清單、還沒有回答的那一刻停掉：那首也要拿掉，不能留在使用的人的清單裡
#[tokio::test]
async fn stopped_while_adding() {
    for like in Like::ALL {
        // 每個動作慢 100 毫秒：問清單、放第一首、問清單、放第二首，停在放的中間
        for ms in [150, 350] {
            let h = house(setup(like)).await;
            let was = h.fake.now();
            let ui = Ui::new(steps());
            let url = Url::parse(&ui.open(0).await.unwrap()).unwrap();
            let later = async {
                while !state(&url).await["say"].to_string().contains("直接向 L2 拿") {
                    tokio::time::sleep(Duration::from_millis(1)).await;
                }
                h.fake.faults(|f| f.slow = Duration::from_millis(100));
                tokio::time::sleep(Duration::from_millis(ms)).await;
                ui.stop();
                h.fake.faults(|f| f.slow = Duration::ZERO);
            };
            let (_, r, ()) = tokio::join!(run(ui.clone(), h.cfg.clone()), person(url.clone(), yes, |_| false), later);
            restored(&h, &was);
            clean(&h, &r);
        }
    }
}

/// 播到一半（不是畫面變的時候）停掉
#[tokio::test]
async fn stopped_while_playing() {
    for like in Like::ALL {
        for ms in [150, 900, 1700, 2600, 4100, 6000, 8000, 10000] {
            let h = house(setup(like)).await;
            let was = h.fake.now();
            let ui = Ui::new(steps());
            let url = Url::parse(&ui.open(0).await.unwrap()).unwrap();
            let later = async {
                h.fake.until(Duration::from_secs(20), |n| n.transport == Transport::Playing).await;
                tokio::time::sleep(Duration::from_millis(ms)).await;
                ui.stop();
            };
            let (_, r, ()) = tokio::join!(run(ui.clone(), h.cfg.clone()), person(url, yes, |_| false), later);
            restored(&h, &was);
            clean(&h, &r);
        }
    }
}

/// 各種毛病都要做得完，而且還原
#[tokio::test]
async fn faults() {
    for like in Like::ALL {
        // 播完一首就停
        let h = house(setup(like)).await;
        let was = h.fake.now();
        h.fake.faults(|f| f.halt = Some(Halt::End));
        let r = check(&h, yes, |_| false).await;
        let d = data(&r[0]);
        assert_eq!(d["row"]["halted_after"], json!([0, 1, 2, 3, 4]), "{}", r[0]);
        restored(&h, &was);

        // 不收 DSF、不聽 SetStandby、待機中不出聲、沒有音量、狀態慢一秒
        let h = house(Setup { volume: false, ..setup(like) }).await;
        let was = h.fake.now();
        h.fake.config(|c| c.lag = Duration::from_millis(80));
        h.fake.faults(|f| {
            f.reject = vec!["audio/dsf".into(), "audio/x-dsf".into(), "audio/x-dsd".into(), "audio/dsd".into()];
            f.deaf = true;
            f.asleep = Asleep::Silent;
        });
        let r = check(&h, yes, |_| false).await;
        let d = data(&r[0]);
        assert_eq!(d["finished"], true);
        assert_eq!(d["has_volume"], false);
        assert!(d["hear_dsf"]["refused"].is_string(), "{d:#}");
        assert_eq!((&d["power_s"]["standby_openhome"], d["power_s"]["standby_udp"].is_number()), (&Value::Null, true));
        restored(&h, &was);
        clean(&h, &r);

        // 中途斷線三秒、動作做了卻沒回答
        let h = house(setup(like)).await;
        let was = h.fake.now();
        let mut n = 0;
        let r = check(&h, yes, |s| {
            if s["step"].as_u64().unwrap_or(0) >= 3 {
                n += 1;
                match n {
                    2 => h.fake.refuse(Duration::from_secs(3)),
                    6 | 9 => h.fake.faults(|f| f.lost = 2),
                    _ => {}
                }
            }
            false
        })
        .await;
        restored(&h, &was);
        clean(&h, &r);
        assert_eq!(data(&r[0])["restored"], true);

        // 整台重開：清單沒了，要放回去
        let h = house(setup(like)).await;
        let was = h.fake.now();
        let mut n = 0;
        let r = check(&h, yes, |s| {
            n += usize::from(s["step"] == 4);
            if n == 2 {
                h.fake.reboot(Duration::from_secs(1), false);
            }
            false
        })
        .await;
        let d = data(&r[0]);
        assert_eq!(h.fake.uris(), h.uris, "{}", r[0]);
        assert_eq!(d["queue_rebuilt"], true);
        assert_eq!(h.fake.now().volume, was.volume);
    }
}

/// 原本在別的來源、待機著、開著重複與隨機、上次留下的測試音
#[tokio::test]
async fn odd_starts() {
    for like in Like::ALL {
        let h = house(Setup { source: 1, ..setup(like) }).await;
        let was = h.fake.now();
        let r = check(&h, yes, |_| false).await;
        restored(&h, &was);
        assert_eq!(data(&r[0])["was_on_other_source"], true);

        let h = house(Setup { standby: true, ..setup(like) }).await;
        let p = h.fake.player().await.unwrap();
        p.set_repeat(true).await.unwrap();
        p.set_shuffle(true).await.unwrap();
        let left = "http://127.0.0.1:9/rondo-check/old/x.wav".to_owned();
        h.fake.others(Other::Add { didl: Track { url: left.clone(), ..Track::default() }.didl(), uri: left });
        let was = h.fake.now();
        let r = check(&h, yes, |_| false).await;
        restored(&h, &was);
        assert_eq!(data(&r[0])["mine_left_from_before"], 1);
        assert_eq!(data(&r[0])["row"]["halted_after"], json!([]));

        // 檢查到一半，家人加了一首：留著
        let h = house(setup(like)).await;
        let mut n = 0;
        let r = check(&h, yes, |s| {
            n += usize::from(s["step"] == 5);
            if n == 1 {
                n += 1;
                let uri = "http://127.0.0.1:9/family.flac".to_owned();
                h.fake.others(Other::Add { didl: Track { url: uri.clone(), ..Track::default() }.didl(), uri });
            }
            false
        })
        .await;
        let uris = h.fake.uris();
        assert_eq!((uris.len(), &uris[..3], uris[3].contains("family")), (4, &h.uris[..], true));
        assert!(!r[0].contains("family"));
    }
}

/// 找不到播放機：說得出來，停止也有報告
#[tokio::test]
async fn nobody_there() {
    let mut h = house(setup(Like::OpenHome)).await;
    let dead = tokio::net::UdpSocket::bind("127.0.0.1:0").await.unwrap();
    h.cfg.search.to.set_port(dead.local_addr().unwrap().port());
    let asked = std::cell::Cell::new(0);
    let r = check(&h, |k| if k == "lost" { "again".into() } else { yes(k) }, |s| {
        asked.set(asked.get() + usize::from(s["ask"]["key"] == "lost"));
        asked.get() == 2
    })
    .await;
    assert!(data(&r[0])["search_trouble"].is_string(), "{}", r[0]);
    assert_eq!(h.fake.uris(), h.uris);
}

/// 播放機拿不到我們的檔案（像防火牆擋住）：問要不要再試，略過後其他的照做。
/// 播放機說自己在 127.0.0.2，來拿檔的卻是 127.0.0.1，所以不給；只有 Linux 有這個位址
#[cfg(target_os = "linux")]
#[tokio::test]
async fn firewall() {
    let h = house(Setup { ip: Ipv4Addr::new(127, 0, 0, 2), from: Some(Ipv4Addr::LOCALHOST), ..setup(Like::OpenHome) }).await;
    let was = h.fake.now();
    let asked = std::cell::Cell::new(0);
    let answer = |k: &str| {
        if k == "firewall" {
            asked.set(asked.get() + 1);
            return if asked.get() == 1 { "again".into() } else { "skip".into() };
        }
        yes(k)
    };
    let r = check(&h, answer, |_| false).await;
    assert_eq!(asked.get(), 2, "{}", r[0]);
    let d = data(&r[0]);
    assert_eq!((&d["finished"], &d["row"]["started"]), (&json!(true), &json!(false)));
    // 直接向 L2 拿的不經過這台電腦，照樣試得到
    assert!(d["l2_play"]["started_after_s"].is_number(), "{d:#}");
    restored(&h, &was);
}

/// 使用的人拖自己的歌：檔名進不來，做完複製的檔案就刪掉
#[tokio::test]
async fn own_songs() {
    let h = house(setup(Like::OpenHome)).await;
    let was = h.fake.now();
    let ui = Ui::new(steps());
    let url = Url::parse(&ui.open(0).await.unwrap()).unwrap();
    // 不對的網址、別的主機名稱都進不來
    let other = Url { path: "/nope/state".into(), ..url.clone() };
    assert_eq!(http::get(&other, Duration::from_secs(5), 1000).await.unwrap().status, 404);
    let mut c = tokio::net::TcpStream::connect(("127.0.0.1", url.port)).await.unwrap();
    c.write_all(format!("GET {}state HTTP/1.1\r\nHost: evil.example\r\n\r\n", url.path).as_bytes()).await.unwrap();
    let mut got = String::new();
    c.read_to_string(&mut got).await.unwrap();
    assert!(got.starts_with("HTTP/1.1 404"), "{got}");
    let song = wav(6.0, 44100, 400.0);
    // 還沒問就送來的不收
    assert_eq!(send(&url, "song?ext=wav", &song).await, 409);
    // 不收也要讀完、好好掛斷：硬切斷的話，Windows 會連 409 一起丟掉。夠大，系統的暫存放不下
    let big = vec![0; 16 << 20];
    let mut c = tokio::net::TcpStream::connect(("127.0.0.1", url.port)).await.unwrap();
    c.write_all(format!("POST {}song?ext=wav HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nContent-Length: {}\r\n\r\n", url.path, url.port, big.len()).as_bytes()).await.unwrap();
    c.write_all(&big).await.unwrap();
    let mut got = String::new();
    c.read_to_string(&mut got).await.unwrap();
    assert!(got.starts_with("HTTP/1.1 409"), "{got}");
    let sent = std::cell::Cell::new(false);
    let u = url.clone();
    let work = async {
        loop {
            let s = state(&u).await;
            if s["ask"]["key"] == "songs" {
                assert_eq!(send(&u, "song?ext=exe", &song).await, 409);
                assert_eq!(send(&u, "song?ext=wav", &song).await, 200);
                sent.set(true);
                return;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    };
    let pick = |k: &str| if k == "songs" { if sent.get() { "go".into() } else { "later".into() } } else { yes(k) };
    let person = async {
        // 「later」不是按鈕，伺服器不收，等檔案送完
        let mut last = Value::Null;
        loop {
            let s = state(&url).await;
            if s["over"] == true {
                return [0, 1].map(|i| s["report"][i].as_str().unwrap().to_owned());
            }
            if let Some(q) = s["ask"].as_object().filter(|_| s != last || sent.get()) {
                let said = json!({"id": q["id"], "key": pick(q["key"].as_str().unwrap())}).to_string();
                send(&url, "answer", said.as_bytes()).await;
            }
            last = s;
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    };
    let ((), (), r) = tokio::join!(run(ui.clone(), h.cfg.clone()), work, person);
    restored(&h, &was);
    clean(&h, &r);
    let d = data(&r[0]);
    assert_eq!(d["hear_yours1"], "fine", "{}", r[0]);
    assert_eq!(d["hear_yours1_run"]["started"], true);
}
