//! 伺服器：防護（Host、Origin、JSON、路徑穿越）、操作、即時狀態、沿用舊資料。
mod common;
#[path = "common/server.rs"]
mod server;
use std::sync::Arc;
use common::{make, wav};
use server::{until, Rig};
use rondo_core::library as lib;
use serde_json::{json, Value};
use std::path::Path;
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::time::{sleep, timeout};

#[tokio::test]
async fn other_sites_cannot_control_the_player() {
    let tmp = tempfile::tempdir().unwrap();
    let Some(r) = Rig::new(tmp.path(), None).await else { return };
    let p = r.port;
    let get = |headers: String| format!("GET /api/albums HTTP/1.1\n{headers}Connection: close\n\n");
    for (want, headers) in [
        (200, format!("Host: 127.0.0.1:{p}\n")),
        (200, format!("Host: localhost:{p}\nOrigin: http://127.0.0.1:{p}\n")),
        (403, format!("Host: evil.example:{p}\n")), // DNS rebinding
        (403, "Host: 127.0.0.1\n".to_string()),
        (403, format!("Host: 127.0.0.1:{p}.evil.example\n")),
        (403, format!("Host: 127.0.0.1:{p}\nOrigin: https://evil.example\n")),
        (403, format!("Host: 127.0.0.1:{p}\nOrigin: null\n")),
        (403, format!("Host: 127.0.0.1:{p}\nOrigin: https://127.0.0.1:{p}\n")),
        (403, format!("Host: 127.0.0.1:{p}\nOrigin: http://127.0.0.1:{}\n", p ^ 1)),
        (403, format!("Host: 127.0.0.1:{p}\nOrigin: http://127.0.0.1:{p}\nOrigin: https://evil.example\n")),
    ] {
        assert_eq!(r.raw(&get(headers.clone()), b"").await.0, want, "{headers}");
    }
    // 別的網站也不能接上即時狀態
    let ws = |origin: &str| format!("GET /ws HTTP/1.1\nHost: 127.0.0.1:{p}\nOrigin: {origin}\nConnection: Upgrade\nUpgrade: websocket\nSec-WebSocket-Version: 13\nSec-WebSocket-Key: AAAAAAAAAAAAAAAAAAAAAA==\n\n");
    let mut s = TcpStream::connect(("127.0.0.1", p)).await.unwrap();
    s.write_all(ws("https://evil.example").replace('\n', "\r\n").as_bytes()).await.unwrap();
    let mut b = [0; 12];
    s.read_exact(&mut b).await.unwrap();
    assert_eq!(&b, b"HTTP/1.1 403");
    // 表單送得出來的格式一律不收
    for kind in ["", "Content-Type: text/plain\n", "Content-Type: application/x-www-form-urlencoded\n", "Content-Type: application/jsonx\n"] {
        let head = format!("POST /api/do/clear HTTP/1.1\nHost: 127.0.0.1:{p}\n{kind}Content-Length: 2\nConnection: close\n\n");
        assert_eq!(r.raw(&head, b"{}").await.0, 415, "{kind}");
    }
    r.stop().await;
}

const WEB: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../web");
/// 一個介面檔案引用的其他檔案
fn uses(name: &str) -> Vec<String> {
    let text = std::fs::read_to_string(Path::new(WEB).join(name)).unwrap();
    ["href=\"/", "src=\"/", "from './", "import './", "from '/"].iter()
        .flat_map(|k| text.split(k).skip(1).map(|s| s.split(['"', '\'']).next().unwrap().to_string()).collect::<Vec<_>>())
        .filter(|f| Path::new(WEB).join(f).is_file()).collect()
}

#[tokio::test]
async fn only_known_files_are_served() {
    let tmp = tempfile::tempdir().unwrap();
    let Some(r) = Rig::new(tmp.path(), None).await else { return };
    std::fs::write(tmp.path().join("covers/0123456789abcdef0123_s.jpg"), b"jpg").unwrap();
    std::fs::write(tmp.path().join("covers/secret.jpg"), b"secret").unwrap();
    let (code, head, body) = r.get("/").await;
    assert!(code == 200 && head.contains("cache-control: no-cache") && String::from_utf8_lossy(&body).contains("<title>Rondo"));
    // 有同一份的不重送
    let tag = head.lines().find_map(|l| l.strip_prefix("etag: ")).unwrap().replacen('w', "W", 1);
    for (tag, want) in [(tag.as_str(), 304), ("W/\"0\"", 200)] {
        let (code, _, body) = r.raw(&format!("GET / HTTP/1.1\nHost: 127.0.0.1:{}\nIf-None-Match: {tag}\nConnection: close\n\n", r.port), b"").await;
        assert_eq!((code, body.is_empty()), (want, want == 304));
    }
    for (path, kind) in [("/app.js", "text/javascript"), ("/air.js", "text/javascript"), ("/ui.js", "text/javascript"), ("/items.js", "text/javascript"), ("/match.js", "text/javascript"), ("/player.js", "text/javascript"), ("/pages.js", "text/javascript"), ("/edit.js", "text/javascript"), ("/eq.js", "text/javascript"), ("/look.js", "text/javascript"), ("/lang-zh-Hans.js", "text/javascript"), ("/lang-ja.js", "text/javascript"), ("/lang-en.js", "text/javascript"), ("/lang.css", "text/css"), ("/shelf.js", "text/javascript"), ("/sofa.js", "text/javascript"), ("/shelf.css", "text/css"), ("/plain.css", "text/css"), ("/update.js", "text/javascript"), ("/report.js", "text/javascript"), ("/welcome.js", "text/javascript"), ("/playlist.js", "text/javascript"), ("/stats.js", "text/javascript"), ("/palette.js", "text/javascript"), ("/queue-drag.js", "text/javascript"), ("/versions.js", "text/javascript"), ("/playlist-tools.js", "text/javascript"), ("/playlist-pick.js", "text/javascript"), ("/playlist-rule.js", "text/javascript"), ("/playlist-import.js", "text/javascript"), ("/wave.js", "text/javascript"), ("/style.css", "text/css"), ("/icon.svg", "image/svg+xml")] {
        let (code, head, _) = r.get(path).await;
        assert!(code == 200 && head.contains(kind), "{path}");
    }
    // 新增的介面檔案一定要登記，否則整頁空白
    for f in std::fs::read_dir(WEB).unwrap() {
        let name = f.unwrap().file_name().into_string().unwrap();
        // 只有手機與大螢幕用的由 `remote.rs` 給，電腦的介面用不到；`phone.rs` 的 `a_screen_can_only_look`、`a_guest_can_only_ask` 會去拿
        if !matches!(&name[..], "pair.html" | "pair.js" | "remote.html" | "remote.css" | "icon.png" | "screen.html" | "screen.js" | "screen.css" | "guest.html" | "guest.js" | "guest.css") && (!name.starts_with("phone") || name == "phone-settings.js") {
            assert_eq!(r.get(&format!("/{name}")).await.0, 200, "{name}");
        } else {
            assert!(include_str!("../src/remote.rs").contains(&format!("web/{name}\"")), "{name} 兩邊都沒有登記");
        }
    }
    let (code, head, body) = r.get("/cover/0123456789abcdef0123_s.jpg").await;
    assert!(code == 200 && head.contains("immutable") && !head.contains("no-cache") && body == b"jpg");
    // 別的網站不能用圖片試出有哪些封面：有沒有都一樣載不到
    assert!(head.contains("cross-origin-resource-policy: same-origin"));
    assert!(r.get("/cover/0123456789abcdef9999_s.jpg").await.1.contains("cross-origin-resource-policy: same-origin"));
    for path in ["/cover/secret.jpg", "/cover/..%2Flibrary.db", "/cover/..%5Clibrary.db", "/cover/../library.db", "/cover/0123456789ABCDEF0123_s.jpg",
                 "/cover/0123456789abcdef0123_l.jpg", "/../Cargo.toml", "/%2e%2e/Cargo.toml", "/..%2f..%2fetc/passwd", "/..%5c..%5cwindows%5cwin.ini",
                 "/C:/Windows/win.ini", "//etc/passwd", "/library.db", "/api/albums/1x", "/api/albums/-1", "/api/people/99999999999999999999", "/api/nothing"] {
        let (code, _, body) = r.get(path).await;
        assert!(code == 404 && !body.windows(6).any(|w| w == b"secret"), "{path} {code}");
    }
    r.stop().await;
}

#[tokio::test]
async fn bad_parameters_are_refused() {
    let tmp = tempfile::tempdir().unwrap();
    let Some(r) = Rig::new(tmp.path(), None).await else { return };
    for (path, body, want) in [
        ("/api/do/play", "不是 JSON", 400), ("/api/do/play", "[1]", 400), ("/api/do/play", r#"{"ids": 3}"#, 400), ("/api/do/play", r#"{"ids": ["x"]}"#, 400),
        ("/api/do/goto", "{}", 400), ("/api/do/seek", r#"{"to": "NaN"}"#, 400), ("/api/do/volume", r#"{"to": null}"#, 400), ("/api/do/like", r#"{"id": 1}"#, 400),
        ("/api/do/nothing", "{}", 404), ("/api/do/play", r#"{"ids": [12345]}"#, 500), ("/api/do/goto", r#"{"index": -5}"#, 200),
        ("/api/do/remove", r#"{"index": 9223372036854775807}"#, 200), ("/api/folders", r#"{"folders": [5]}"#, 400),
        ("/api/folders", r#"{"folders": ["相對路徑"]}"#, 400), ("/api/folders", r#"{"folders": [""]}"#, 400),
    ] {
        let (code, _) = r.post(path, body).await;
        assert_eq!(code, want, "{path} {body}");
    }
    assert_eq!(r.get("/api/tracks?limit=x").await.0, 400);
    assert_eq!(r.json("/api/tracks?limit=-5&offset=99999999999999").await, json!([]));
    assert_eq!(r.json("/api/search?q=%25_%5C%00").await["tracks"], json!([]));
    r.stop().await;
}

/// 讀一個伺服器送出的文字訊息（伺服器送出的不會加遮罩）。
async fn frame(s: &mut TcpStream) -> Value {
    let mut h = [0; 2];
    s.read_exact(&mut h).await.unwrap();
    let n = match h[1] {
        126 => u64::from(s.read_u16().await.unwrap()),
        127 => s.read_u64().await.unwrap(),
        n => u64::from(n),
    };
    let mut b = vec![0; n as usize];
    s.read_exact(&mut b).await.unwrap();
    if h[0] == 0x81 { serde_json::from_slice(&b).unwrap() } else { Value::Null }
}

async fn wait_for(s: &mut TcpStream, what: &str, f: impl Fn(&Value) -> bool) -> Value {
    timeout(Duration::from_secs(20), async {
        loop {
            let m = frame(s).await;
            if f(&m) {
                return m;
            }
        }
    }).await.unwrap_or_else(|_| panic!("等不到「{what}」"))
}

#[tokio::test]
async fn scan_play_like_and_restore() {
    if common::mpv().is_none() {
        return;
    }
    let tmp = tempfile::Builder::new().prefix("家目錄 許").tempdir().unwrap();
    let (data, root) = (tmp.path().join("資料"), tmp.path().join("音樂"));
    for i in 1..=3u32 {
        let n = i.to_string();
        make(&root.join(format!("專輯/0{i} 曲{i}.flac")), 3.0, 300 * i, &[("title", &format!("曲{i}")), ("artist", "くろむ (CV. 東山奈央)"), ("album", "專輯"), ("track", &n)]);
    }
    let Some(r) = Rig::new(&data, None).await else { return };
    let mut s = r.ws().await;
    let first = frame(&mut s).await;
    assert!(first["type"] == "state" && first["queue"] == true && first["state"]["count"] == 0);
    assert_eq!(frame(&mut s).await, json!({"type": "scan", "running": false}));
    assert_eq!(r.app.sockets(), 1);

    let folder = json!({"folders": [root, root]}).to_string();
    assert_eq!(r.post("/api/folders", &folder).await, (200, json!({"ok": true})));
    let done = wait_for(&mut s, "掃描完成", |m| m["type"] == "scan" && m["running"] == false).await;
    assert_eq!((&done["result"], &done["error"]), (&json!({"added": 3, "removed": 0, "errors": 0, "total": 3, "lost": 0}), &Value::Null));
    let settings = r.json("/api/settings").await;
    assert_eq!((&settings["tracks"], &settings["albums"], &settings["people"], &settings["folders"]), (&json!(3), &json!(1), &json!(2), &json!([root])));
    assert!(settings["devices"].as_array().is_some_and(|d| !d.is_empty()));

    let album = r.json("/api/albums").await[0]["id"].clone();
    let tracks = r.json(&format!("/api/albums/{album}")).await["tracks"].clone();
    let id = |i: usize| tracks[i]["id"].as_i64().unwrap();
    assert_eq!(r.post("/api/do/play", &json!({"album": album, "start": id(1)}).to_string()).await.0, 200);
    let m = wait_for(&mut s, "播放", |m| m["type"] == "state" && m["state"]["playing"] == true && m["state"]["index"] == 1 && m["state"]["dur"] == 3.0).await;
    assert_eq!((&m["state"]["track"]["title"], &m["state"]["track"]["credits"][0]["char"]), (&json!("曲2"), &json!("くろむ")));
    wait_for(&mut s, "播放位置", |m| m["type"] == "pos" && m["pos"].as_f64() > Some(0.3)).await;
    assert_eq!(r.json("/api/queue").await["tracks"].as_array().unwrap().len(), 3);

    assert_eq!(r.post("/api/do/like", &json!({"id": id(0), "on": true}).to_string()).await.0, 200);
    assert_eq!(r.post("/api/do/volume", r#"{"to": 55}"#).await.0, 200);
    assert_eq!(r.post("/api/do/repeat", r#"{"mode": "all"}"#).await.0, 200);
    assert_eq!(r.post("/api/do/toggle", "{}").await.0, 200);
    wait_for(&mut s, "暫停", |m| m["state"]["playing"] == false && m["state"]["volume"] == 55.0).await;
    let liked = r.json("/api/tracks?kind=liked").await;
    assert_eq!((liked.as_array().unwrap().len(), &liked[0]["title"]), (1, &json!("曲1")));
    drop(s);
    until("連線結束", async || r.app.sockets() == 0).await;
    r.stop().await;

    // 重新啟動後，佇列與設定都還在，而且不會自己開始播
    let r = Rig::new(&data, None).await.unwrap();
    assert_eq!(r.app.player.queue(), (vec![id(0), id(1), id(2)], 1));
    let st = r.app.player.state();
    assert_eq!((&st["playing"], &st["volume"], &st["repeat"]), (&json!(false), &json!(55.0), &json!("all")));
    // 播到一半檔案被刪掉、重新掃描：佇列只留還在的歌
    std::fs::remove_file(root.join("專輯/02 曲2.flac")).unwrap();
    std::fs::remove_file(root.join("專輯/03 曲3.flac")).unwrap();
    assert_eq!(r.post("/api/do/goto", r#"{"index": 0}"#).await.0, 200);
    assert_eq!(r.post("/api/scan", "{}").await.0, 200);
    until("佇列更新", async || r.app.player.queue() == (vec![id(0)], 0)).await;
    assert!(r.app.player.playing());
    r.stop().await;
    let db = lib::connect(&data.join("library.db")).unwrap();
    assert_eq!(lib::kv_get(&db, "queue").unwrap(), json!({"ids": [id(0)], "index": 0}));
}

#[tokio::test]
async fn quits_when_idle() {
    let tmp = tempfile::tempdir().unwrap();
    let Some(r) = Rig::new(tmp.path(), Some(Duration::from_secs(1))).await else { return };
    timeout(Duration::from_secs(10), r.task).await.expect("沒有自動結束").unwrap().unwrap();
}

/// 首頁、篩選、長清單與外部資料的介面；舊網址的內容不變，新欄位都在新網址。
#[tokio::test]
async fn browsing_and_online_data() {
    let tmp = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(tmp.path().join("covers")).unwrap();
    {
        let mut db = lib::connect(&tmp.path().join("library.db")).unwrap();
        for (i, (album, genre, bits, ext)) in [("甲", "Anime; J-Pop", 24, "flac"), ("乙", "anime", 16, "flac"), ("丙", "", 0, "mp3")].into_iter().enumerate() {
            for n in 1..=3 {
                let t = json!({"ok": true, "title": format!("{album}{n}"), "album": format!("TVアニメ「{album}物語」"), "artist": ["角色 (CV. 聲優)"], "composer": ["作曲家"], "genre": genre, "track": n, "dur": 100, "rate": 44100, "bits": bits});
                db.execute("INSERT INTO files(path,mtime,size,tags,added) VALUES(?,1,1,?,?)", (format!("/無/{i}/{n}.{ext}"), t.to_string(), i as f64)).unwrap();
            }
        }
        lib::rebuild(&mut db, &[]).unwrap();
        db.execute("INSERT INTO plays SELECT path,5 FROM tracks WHERE title='甲2'", []).unwrap();
        db.execute("INSERT INTO plays SELECT path,9 FROM tracks WHERE title='丙3'", []).unwrap();
    }
    let Some(r) = Rig::new(tmp.path(), None).await else { return };
    let home = r.json("/api/home").await;
    let of = |k: &str, f: &str| home[k].as_array().unwrap().iter().map(|a| a[f].clone()).collect::<Vec<_>>();
    assert_eq!(of("resume", "next"), ["丙1", "甲3"], "接著下一首；整張聽完就從頭");
    assert_eq!(of("added", "title"), ["TVアニメ「丙物語」", "TVアニメ「乙物語」", "TVアニメ「甲物語」"]);
    assert_eq!(of("people", "name"), ["聲優"]);
    // 播放紀錄少：補上其他人與隨機專輯，但不重複已經出現的
    assert!(of("most", "name").is_empty() && of("random", "title").is_empty(), "{home}");
    // 每日推薦：沒聽過的，附理由；說了少播的馬上不見，其他的不變
    let day = r.json("/api/daily").await;
    let new = day["new"].as_array().unwrap().clone();
    assert!(!new.is_empty() && new.iter().all(|t| t["why"]["name"].is_string() && t["plays"] == 0), "{day}");
    r.post("/api/do/taste", &json!({"id": new[0]["id"], "v": -1}).to_string()).await;
    assert_eq!(r.json("/api/daily").await["new"].as_array().unwrap()[..], new[1..]);
    let all = r.json("/api/browse/albums").await;
    let a = |t: &str| all.as_array().unwrap().iter().find(|a| a["title"].as_str().unwrap().contains(t)).unwrap().clone();
    assert_eq!((&a("甲")["genre"], &a("甲")["q"], &a("甲")["plays"]), (&json!(["Anime", "J-Pop"]), &json!(2), &json!(1)));
    assert_eq!((&a("乙")["q"], &a("丙")["q"], &a("乙")["plays"]), (&json!(1), &json!(0), &json!(0)));
    assert!(r.json("/api/albums").await[0].get("genre").is_none());
    let who = r.json("/api/browse/people?role=composer").await;
    assert_eq!((&who[0]["name"], &who[0]["n"], &who[0]["plays"]), (&json!("作曲家"), &json!(9), &json!(2)));
    let ids = r.json("/api/ids?kind=all").await;
    assert_eq!(ids.as_array().unwrap().len(), 9);
    let person = who[0]["id"].as_i64().unwrap();
    assert_eq!(r.json(&format!("/api/ids?person={person}&role=composer")).await.as_array().unwrap().len(), 9);
    // 和某個人一起的歌：數目和人物頁列的相同，順序和整份清單一致
    let all = r.json(&format!("/api/ids?person={person}")).await;
    for x in r.json(&format!("/api/people/{person}")).await["with"].as_array().unwrap() {
        let both = r.json(&format!("/api/ids?person={person}&with={}", x["id"])).await;
        assert_eq!(both.as_array().unwrap().len() as i64, x["n"].as_i64().unwrap());
        assert!(all.as_array().unwrap().iter().filter(|i| both.as_array().unwrap().contains(i)).eq(both.as_array().unwrap()));
    }
    let rows = r.json(&format!("/api/rows?ids={},{}", ids[4], ids[0])).await;
    assert_eq!((&rows[0]["id"], &rows[1]["id"]), (&ids[4], &ids[0]));
    for bad in ["/api/rows?ids=1;DROP", "/api/rows", &format!("/api/rows?ids={}", vec!["1"; 401].join(","))] {
        assert_eq!(r.get(bad).await.0, 400, "{bad}");
    }
    // 沒有網路時頁面照常，只是沒有外部資料
    let album = a("甲")["id"].as_i64().unwrap();
    let v = r.json(&format!("/api/ext/album/{album}")).await;
    assert!(v["on"] == true && v["release"].is_null() && v["works"][0]["title"] == "甲物語", "{v}");
    assert_eq!(r.json(&format!("/api/ext/person/{person}")).await["state"], "");
    assert_eq!(r.get("/api/ext/album/999").await.0, 404);
    assert_eq!(r.get("/api/ext/library.db/1").await.0, 404);
    assert_eq!(r.post(&format!("/api/ext/person/{person}/options"), r#"{"ref":"none"}"#).await.0, 200);
    assert_eq!(r.post(&format!("/api/ext/person/{person}/options"), r#"{"ref":"x' OR 1"}"#).await.0, 400);
    assert_eq!(r.json(&format!("/api/ext/person/{person}")).await["state"], "off");
    assert_eq!(r.post("/api/ext", r#"{"on":false}"#).await.0, 200);
    assert_eq!(r.json("/api/ext").await["on"], false);
    assert_eq!(r.json("/api/ext/sources").await, json!([]));
    assert_eq!(r.post("/api/window", r#"{"full":true}"#).await.0, 404);
    // 外觀：預設是夜場；換了要記得，視窗下次開啟才有對的底色
    assert_eq!(r.app.backdrop(), [0x0d, 0x0e, 0x11]);
    for (body, want) in [(r#"{"look":"shelf"}"#, [0xdf, 0xe5, 0xe6]), (r#"{"look":"shelf","plain":true}"#, [0xff; 3]), (r#"{"look":"night","plain":true}"#, [0; 3]), (r#"{"look":"night","plain":false}"#, [0x0d, 0x0e, 0x11])] {
        assert_eq!(r.post("/api/window", body).await.0, 200);
        assert_eq!(r.app.backdrop(), want);
    }
    let tints = r.json("/api/tints").await;
    assert!(tints["tints"].is_object() && tints["done"].is_boolean());
    let (_, head, _) = r.get("/").await;
    assert!(head.contains("content-security-policy: default-src 'self'") && head.contains("nosniff"));
    r.stop().await;
}

/// 介面的語言：系統匣、之後建立的「稍後播放」都跟著；翻譯檔沒配對的手機也拿得到，配對畫面才能用選過的語言。
#[tokio::test]
async fn the_language_reaches_what_is_outside_the_page() {
    let tmp = tempfile::tempdir().unwrap();
    library(tmp.path());
    let Some(r) = Rig::new(tmp.path(), None).await else { return };
    let told = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let n = told.clone();
    assert!(r.app.tray.named.set(Box::new(move || { n.fetch_add(1, std::sync::atomic::Ordering::SeqCst); })).is_ok());
    assert!(r.json("/api/desk").await["lang"].is_null() && r.app.said("離開") == "離開");
    assert_eq!(r.post("/api/window", r#"{"lang":"ja"}"#).await.0, 200);
    assert_eq!((r.app.said("離開").as_str(), r.json("/api/desk").await["lang"].as_str(), told.load(std::sync::atomic::Ordering::SeqCst)), ("終了", Some("ja"), 1));
    assert_eq!(r.post("/api/window", r#"{"lang":"../x"}"#).await.0, 400);
    assert_eq!(r.app.said("離開"), "終了");
    let id = r.json("/api/tracks?limit=1").await[0]["id"].clone();
    assert_eq!(r.post("/api/pl/later", &json!({"ids": [id]}).to_string()).await.0, 200);
    assert_eq!(r.json("/api/pl").await["lists"][0]["name"], "あとで再生");
    // 錯誤仍然是繁體中文，由網頁換
    assert_eq!(r.post("/api/do/play", "{}").await.1["error"], "沒有指定要播放什麼");
    assert_eq!(r.post("/api/window", r#"{"lang":"zh-Hant"}"#).await.0, 200);
    assert!(r.json("/api/desk").await["lang"].is_null() && r.app.said("離開") == "離開");
    assert_eq!(r.post("/api/remote", r#"{"on":true}"#).await.0, 200);
    let port = r.json("/api/remote").await["port"].as_u64().unwrap() as u16;
    for f in ["lang-zh-Hans.js", "lang-ja.js", "lang-en.js", "lang.css"] {
        assert_eq!(phone(port, "GET", &format!("/{f}"), "", "").await.0, 200, "{f}");
    }
    r.stop().await;
}

/// 做一個不需要音檔的音樂庫：每個人各有幾張專輯。
fn library(dir: &Path) {
    let mut db = lib::connect(&dir.join("library.db")).unwrap();
    for album in 0..30 {
        for n in 1..=4 {
            let who = album % 5;
            let t = json!({"ok": true, "title": format!("曲{album}-{n}"), "album": format!("專輯{album}"), "artist": [format!("歌手{who}")], "composer": [format!("作曲{}", n % 3)],
                "genre": if who < 3 { "Anime" } else { "Jazz" }, "year": 2000 + album, "track": n, "dur": 200, "rate": 44100, "bits": 16});
            db.execute("INSERT INTO files(path,mtime,size,tags,added) VALUES(?,1,1,?,1)", (format!("/無/秘密資料夾/{album}/{n}.flac"), t.to_string())).unwrap();
        }
    }
    lib::rebuild(&mut db, &[]).unwrap();
}

#[tokio::test]
async fn radio_fills_the_queue_and_stops_when_asked() {
    let tmp = tempfile::tempdir().unwrap();
    library(tmp.path());
    let Some(r) = Rig::new(tmp.path(), None).await else { return };
    let first = r.json("/api/ids?kind=all").await[0].as_i64().unwrap();
    assert_eq!(r.post("/api/do/radio", r#"{"track":99999}"#).await.0, 404);
    assert_eq!(r.post("/api/do/radio", "{}").await.0, 400);
    assert_eq!(r.post("/api/do/radio", &json!({"track": first}).to_string()).await.0, 200);
    until("電台補歌", async || r.app.player.queue().0.len() >= 9).await;
    let q = r.json("/api/queue").await;
    let songs = q["tracks"].as_array().unwrap();
    assert!(songs[0]["id"] == first && songs[0].get("why").is_none());
    assert!(songs[1..].iter().all(|t| t["why"]["k"].is_string()), "{q}");
    let mut ids: Vec<i64> = songs.iter().map(|t| t["id"].as_i64().unwrap()).collect();
    ids.sort_unstable();
    ids.dedup();
    assert_eq!(ids.len(), songs.len(), "不重複");
    assert!(songs.windows(2).all(|w| w[0]["album_id"] != w[1]["album_id"]), "不連續同一張專輯");
    // 少播：後面排好的那首拿掉；取消後不留紀錄。正在播的不動
    let next = songs.last().unwrap()["id"].as_i64().unwrap();
    for (id, v, want) in [(next, -1, json!([[next, -1]])), (next, 1, json!([[next, 1]])), (next, 0, json!([])), (first, -1, json!([[first, -1]])), (first, 0, json!([]))] {
        assert_eq!(r.post("/api/do/taste", &json!({"id": id, "v": v}).to_string()).await.0, 200);
        assert_eq!(r.json("/api/taste").await, want);
        // 取消之後，電台再補歌時可以選到它，所以在這裡就看
        let now = r.app.player.queue().0;
        assert!(now.contains(&first) && (v > -1 || id == first || !now.contains(&next)), "{id} {v}：{now:?}");
    }
    assert_eq!(r.post("/api/do/taste", r#"{"id":1}"#).await.0, 400);
    // 改播專輯就不再補歌
    let album = songs[0]["album_id"].clone();
    assert_eq!(r.post("/api/do/play", &json!({"album": album}).to_string()).await.0, 200);
    sleep(Duration::from_millis(400)).await;
    assert_eq!(r.app.player.queue().0.len(), 4);
    assert!(r.json("/api/queue").await["tracks"].as_array().unwrap().iter().all(|t| t.get("why").is_none()));
    assert_eq!(r.post("/api/do/auto", r#"{"on":true}"#).await.0, 200);
    r.stop().await;
}

/// 從專輯、歌手、作品、清單、標籤開電台：第一首不是伴奏、廣播劇，也不是按過少播的；只有這些時照樣開始。
#[tokio::test]
async fn radio_starts_with_a_song() {
    let tmp = tempfile::tempdir().unwrap();
    {
        let mut db = lib::connect(&tmp.path().join("library.db")).unwrap();
        let single = [("朝の歌", 200), ("夜の歌", 200), ("昼の歌", 200), ("朝の歌 (Instrumental)", 200), ("夜の歌 (オフボーカル)", 200), ("昼の歌 [Inst]", 200), ("ミニドラマ「放課後」", 200), ("予告", 30)];
        for (n, (album, title, dur)) in single.iter().map(|t| ("TVアニメ「星の庭」OP主題歌", t.0, t.1)).chain([("カラオケ集", "朝の歌 (カラオケ)", 200), ("カラオケ集", "夜の歌 (カラオケ)", 200)]).enumerate() {
            let t = json!({"ok": true, "title": title, "album": album, "artist": ["演者甲"], "composer": ["作曲乙"], "track": n + 1, "dur": dur});
            db.execute("INSERT INTO files(path,mtime,size,tags,added) VALUES(?,1,1,?,1)", (format!("/無/{n}.flac"), t.to_string())).unwrap();
        }
        lib::rebuild(&mut db, &[]).unwrap();
    }
    let Some(r) = Rig::new(tmp.path(), None).await else { return };
    let songs = r.json("/api/tracks").await;
    let find = |t: &str| songs.as_array().unwrap().iter().find(|s| s["title"] == t).unwrap().clone();
    let (single, backing) = (find("朝の歌")["album_id"].clone(), find("朝の歌 (カラオケ)")["album_id"].clone());
    let taste = async |t: &str, v: i64| assert_eq!(r.post("/api/do/taste", &json!({"id": find(t)["id"], "v": v}).to_string()).await.0, 200);
    let first = async |seed: &Value| {
        assert_eq!(r.post("/api/do/radio", &seed.to_string()).await.0, 200, "{seed}");
        let id = r.app.player.queue().0[0];
        songs.as_array().unwrap().iter().find(|s| s["id"] == id).unwrap()["title"].as_str().unwrap().to_string()
    };
    taste("昼の歌", -1).await;
    let who = lib::open(&tmp.path().join("library.db")).unwrap().query_row("SELECT id FROM people WHERE name='演者甲'", [], |r| r.get::<_, i64>(0)).unwrap();
    let list = r.post("/api/pl", &json!({"name": "清單", "add": {"album": single}}).to_string()).await.1["id"].clone();
    let tag = r.post("/api/tags", &json!({"name": "標籤", "kind": "album", "ids": [single]}).to_string()).await.1["id"].clone();
    let mut wrong = Vec::new();
    for seed in [json!({"album": single}), json!({"person": who}), json!({"work": "星の庭"}), json!({"list": list}), json!({"tag": tag})] {
        for _ in 0..15 {
            let t = first(&seed).await;
            // 專輯與歌手另外會避開一分鐘以內的
            if !["朝の歌", "夜の歌"].contains(&t.as_str()) && (t != "予告" || seed["album"].is_i64() || seed["person"].is_i64()) { wrong.push(format!("{seed} {t}")) }
        }
    }
    assert!(wrong.is_empty(), "75 次裡 {} 次\n{}", wrong.len(), wrong.join("\n"));
    // 整張都是伴奏時照樣開始
    taste("朝の歌", -1).await;
    taste("夜の歌", -1).await;
    assert_eq!(first(&json!({"album": single})).await, "予告");
    assert!(first(&json!({"album": backing})).await.ends_with("(カラオケ)"));
    r.stop().await;
}

/// 按少播：電台排好、還沒播到的那首（含其他版本）馬上拿掉，說不出為什麼選它的也一樣。
/// 正在播的、使用者自己加的不動；按復原就回來。
#[tokio::test]
async fn less_of_this_leaves_the_queue_at_once() {
    let tmp = tempfile::tempdir().unwrap();
    let (music, data) = (tmp.path().join("音樂"), tmp.path().join("data"));
    // 三十首歌各有兩個版本，彼此毫無關聯，也沒寫年份
    for i in 0..30u8 {
        for (k, title) in [format!("歌{i}"), format!("歌{i} (Live)")].iter().enumerate() {
            common::wav(&music.join(format!("{i}-{k}/{i}.wav")), 40.0, i * 2 + k as u8, &[("title", title), ("artist", &format!("演者{i}")), ("album", &format!("專輯{i}-{k}"))]);
        }
    }
    std::fs::create_dir(&data).unwrap();
    let Some(r) = Rig::new(&data, None).await else { return };
    assert_eq!(r.post("/api/folders", &json!({"folders": [music]}).to_string()).await.0, 200);
    until("掃描完", async || r.json("/api/tracks").await.as_array().unwrap().len() == 60 && r.json("/api/settings").await["scan"]["running"] != true).await;
    let songs = r.json("/api/tracks").await;
    let title = |id: i64| songs.as_array().unwrap().iter().find(|t| t["id"] == id).unwrap()["title"].as_str().unwrap().to_string();
    let find = |t: &str| songs.as_array().unwrap().iter().find(|s| s["title"] == t).unwrap()["id"].as_i64().unwrap();
    // 同一首歌的另一個版本
    let other = |id: i64| { let t = title(id); find(&t.strip_suffix(" (Live)").map_or(format!("{t} (Live)"), str::to_string)) };
    let queue = || r.app.player.queue();
    let act = async |what: &str, b: Value| assert_eq!(r.post(&format!("/api/do/{what}"), &b.to_string()).await.0, 200, "{what}");
    act("radio", json!({"track": find("歌0")})).await;
    until("電台補歌", async || queue().0.len() >= 12).await;
    let mut wrong = Vec::new();
    let full = queue().0;
    for (what, picked, said) in [("排好的那首", full[10], full[10]), ("排好的那首的另一個版本", full[9], other(full[9]))] {
        let before = queue();
        act("taste", json!({"id": said, "v": -1})).await;
        if queue().0.contains(&picked) { wrong.push(what) } else if before.0.iter().filter(|i| **i != picked).ne(queue().0.iter()) { wrong.push("拿掉了別的") }
        act("undo", json!({})).await;
        if queue() != before { wrong.push("復原沒有回來") }
        act("taste", json!({"id": said, "v": 0})).await;
    }
    // 正在播的，按它或另一個版本都不動
    let (now, at) = (queue().0[0], queue().1);
    for id in [now, other(now)] {
        act("taste", json!({"id": id, "v": -1})).await;
        if queue().0[0] != now || queue().1 != at { wrong.push("動到正在播的") }
    }
    // 使用者自己加的：一首電台沒有排的，一首電台也排了的
    let mine = (1..30).map(|i| find(&format!("歌{i}"))).find(|i| !queue().0.contains(i) && !queue().0.contains(&other(*i))).unwrap();
    let both = queue().0[8];
    for id in [mine, both] {
        act("add", json!({"ids": [id]})).await;
        for said in [id, other(id)] {
            act("taste", json!({"id": said, "v": -1})).await;
        }
        if !queue().0.contains(&id) { wrong.push(if id == mine { "使用者加的被拿掉" } else { "電台也排了的，使用者加的被拿掉" }) }
    }
    // 已經播過去的：按的那一格也拿掉，另一個版本的留著
    act("goto", json!({"index": 4})).await;
    let past = queue().0;
    for (said, stays) in [(other(past[2]), true), (past[2], false)] {
        act("taste", json!({"id": said, "v": -1})).await;
        let (q, at) = queue();
        if q.contains(&past[2]) != stays || q[at as usize] != past[4] { wrong.push(if stays { "播過去的另一個版本不見" } else { "播過去的那一格還在" }) }
    }
    assert!(wrong.is_empty(), "{wrong:?}");
    r.stop().await;
}

/// 按少播時電台剛好在補歌，那首也不能排進來。
#[tokio::test]
async fn less_of_this_counts_while_the_radio_is_choosing() {
    let tmp = tempfile::tempdir().unwrap();
    // 正在播的要真的有檔案，不然會自己跳到要拿掉的那首
    let from = tmp.path().join("0.wav");
    common::wav(&from, 300.0, 1, &[]);
    {
        // 一萬首，選歌才夠久；只有這一首和出發點同一個人，一定會被選到
        let mut db = lib::connect(&tmp.path().join("library.db")).unwrap();
        let tx = db.transaction().unwrap();
        for i in 0..10_000 {
            let who = if i < 2 { "演者甲".to_string() } else { format!("別人{i}") };
            let t = json!({"ok": true, "title": format!("歌{i}"), "album": format!("專輯{i}"), "artist": [who], "track": 1, "dur": 200, "year": 2000});
            let path = if i == 0 { from.to_str().unwrap().to_string() } else { format!("/無/{i:05}.flac") };
            tx.execute("INSERT INTO files(path,mtime,size,tags,added) VALUES(?,1,1,?,1)", (path, t.to_string())).unwrap();
        }
        tx.commit().unwrap();
        lib::rebuild(&mut db, &[]).unwrap();
    }
    let Some(r) = Rig::new(tmp.path(), None).await else { return };
    let id = |t: &str| lib::open(&tmp.path().join("library.db")).unwrap().query_row("SELECT id FROM tracks WHERE title=?", [t], |r| r.get::<_, i64>(0)).unwrap();
    let (from, near) = (id("歌0"), id("歌1"));
    let act = async |what: &str, b: Value| assert_eq!(r.post(&format!("/api/do/{what}"), &b.to_string()).await.0, 200, "{what}");
    act("radio", json!({"track": from})).await;
    until("第一次補歌", async || r.app.player.queue().0.contains(&near)).await;
    let mut late = 0;
    for i in 0..30 {
        act("taste", json!({"id": near, "v": 0})).await;
        act("radio", json!({"track": from})).await;
        sleep(Duration::from_millis(i * 2)).await;
        act("taste", json!({"id": near, "v": -1})).await;
        until("補歌", async || r.app.player.queue().0.len() >= 9).await;
        late += u32::from(r.app.player.queue().0.contains(&near));
    }
    assert_eq!(late, 0, "30 次裡 {late} 次又排進來");
    r.stop().await;
}

/// 剛加進來的歌，索引還沒重建時按少播：電台排好的另一個版本一樣拿掉。
#[tokio::test]
async fn less_of_a_song_that_just_arrived() {
    let tmp = tempfile::tempdir().unwrap();
    let (music, data) = (tmp.path().join("音樂"), tmp.path().join("data"));
    let song = |i: u8, album: &str| common::wav(&music.join(format!("{album}/{i}.wav")), 60.0, i, &[("title", &format!("歌{i}")), ("artist", &format!("演者{}", i % 3)), ("album", album), ("track", &i.to_string())]);
    (0..16).for_each(|i| song(i, &format!("專輯{i}")));
    std::fs::create_dir(&data).unwrap();
    let Some(r) = Rig::new(&data, None).await else { return };
    assert_eq!(r.post("/api/folders", &json!({"folders": [music]}).to_string()).await.0, 200);
    let find = async |album: &str| r.json("/api/tracks").await.as_array().unwrap().iter().find(|t| t["album"] == album).map(|t| t["id"].as_i64().unwrap());
    until("掃描完", async || r.json("/api/tracks").await.as_array().unwrap().len() == 16 && r.json("/api/settings").await["scan"]["running"] != true).await;
    assert_eq!(r.post("/api/do/radio", &json!({"track": find("專輯0").await}).to_string()).await.0, 200);
    until("電台補歌", async || r.app.player.queue().0.len() >= 12).await;
    let mut old = Vec::new();
    for i in 1..=5 {
        old.push(find(&format!("專輯{i}")).await.unwrap());
        song(i, &format!("精選{i}"));
    }
    until("新的歌出現", async || find("精選5").await.is_some()).await;
    let mut late = Vec::new();
    for i in 1..=5 {
        assert_eq!(r.post("/api/do/taste", &json!({"id": find(&format!("精選{i}")).await, "v": -1}).to_string()).await.0, 200);
        if r.app.player.queue().0.contains(&old[i as usize - 1]) { late.push(i) }
    }
    assert!(late.is_empty(), "還在佇列裡：{late:?}");
    r.stop().await;
}

#[tokio::test]
async fn oversized_frames_are_refused_at_once() {
    let tmp = tempfile::tempdir().unwrap();
    let Some(r) = Rig::new(tmp.path(), None).await else { return };
    let mut s = TcpStream::connect(("127.0.0.1", r.port)).await.unwrap();
    s.write_all(format!("GET /ws HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nConnection: Upgrade\r\nUpgrade: websocket\r\nSec-WebSocket-Version: 13\r\nSec-WebSocket-Key: AAAAAAAAAAAAAAAAAAAAAA==\r\n\r\n", r.port).as_bytes()).await.unwrap();
    // 只送開頭，自稱內容有 16 MB；不能先收下再說
    s.write_all(&[&[0x82, 0xff][..], &(16u64 << 20).to_be_bytes(), &[0; 4]].concat()).await.unwrap();
    let _ = timeout(Duration::from_secs(5), s.read_to_end(&mut Vec::new())).await.expect("要立刻中斷");
    r.stop().await;
}

/// 模擬磁碟寫不進去：手機遙控的設定存不了。
fn fail_saves(db: &rusqlite::Connection, on: bool) {
    db.execute_batch(if on {
        "CREATE TRIGGER full BEFORE UPDATE ON kv WHEN NEW.k='remote' BEGIN SELECT RAISE(ABORT,'x'); END; CREATE TRIGGER full2 BEFORE INSERT ON kv WHEN NEW.k='remote' BEGIN SELECT RAISE(ABORT,'x'); END"
    } else {
        "DROP TRIGGER full; DROP TRIGGER full2"
    }).unwrap();
}

#[tokio::test]
async fn quitting_saves_a_revocation_that_failed() {
    let tmp = tempfile::tempdir().unwrap();
    let Some(r) = Rig::new(tmp.path(), None).await else { return };
    assert_eq!(r.post("/api/remote", r#"{"on":true}"#).await.0, 200);
    let db = lib::connect(&tmp.path().join("library.db")).unwrap();
    fail_saves(&db, true);
    assert_eq!(r.post("/api/remote", r#"{"on":false}"#).await.0, 500);
    fail_saves(&db, false);
    // 還沒輪到背景重試就結束
    r.stop().await;
    assert_eq!(lib::kv_get(&db, "remote").unwrap()["on"], false, "下次啟動又會打開");
}

/// 手機的每一個要求都走這裡，才能指定 Cookie、Host 與 Origin。
async fn phone(port: u16, method: &str, path: &str, extra: &str, body: &str) -> (u16, String, String) {
    let mut s = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
    let host = if extra.to_lowercase().contains("host:") { String::new() } else { format!("Host: 127.0.0.1:{port}\r\n") };
    let kind = if method == "POST" { "Content-Type: application/json\r\n" } else { "" };
    let text = format!("{method} {path} HTTP/1.1\r\n{host}{kind}{extra}Content-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len());
    s.write_all(text.as_bytes()).await.unwrap();
    let mut all = Vec::new();
    timeout(Duration::from_secs(20), s.read_to_end(&mut all)).await.unwrap().unwrap();
    let all = String::from_utf8_lossy(&all).into_owned();
    let (head, body) = all.split_once("\r\n\r\n").unwrap();
    (head[9..12].parse().unwrap(), head.to_string(), body.to_string())
}

#[tokio::test]
async fn phones_must_pair_and_can_be_revoked() {
    let tmp = tempfile::tempdir().unwrap();
    library(tmp.path());
    let Some(r) = Rig::new(tmp.path(), None).await else { return };
    // 平常沒有開，也不能產生配對碼
    let v = r.json("/api/remote").await;
    assert_eq!((&v["on"], &v["port"], &v["phones"]), (&json!(false), &json!(0), &json!([])));
    assert_eq!(r.post("/api/remote/invite", "{}").await.0, 409);
    assert_eq!(r.post("/api/remote", r#"{"on":true}"#).await.0, 200);
    let port = r.json("/api/remote").await["port"].as_u64().unwrap() as u16;
    assert!(port != 0 && port != r.port);

    // 沒有配對：只有配對畫面
    let (code, _, page) = phone(port, "GET", "/", "", "").await;
    assert!(code == 200 && page.contains("pair.js") && !page.contains("app.js"));
    for path in ["/api/albums", "/api/home", "/api/daily", "/api/queue", "/api/settings", "/app.js", "/index.html", "/ws", "/cover/0123456789abcdef0123_s.jpg", "/api/remote", "/api/welcome", "/library.db"] {
        assert_eq!(phone(port, "GET", path, "", "").await.0, 401, "{path}");
    }
    let used = uses("pair.html");
    assert!(used.len() >= 3);
    for f in used {
        assert_eq!(phone(port, "GET", &format!("/{f}"), "", "").await.0, 200, "{f}");
    }
    assert_eq!(phone(port, "POST", "/api/do/toggle", "", "{}").await.0, 401);
    // DNS rebinding 與別的網站
    for bad in [format!("Host: evil.example:{port}\r\n"), format!("Host: localhost:{port}\r\n"), format!("Host: 127.0.0.1:{}\r\n", r.port), format!("Host: 127.0.0.1:{port}\r\nOrigin: http://evil.example\r\n"),
                format!("Host: 127.0.0.1:{port}\r\nOrigin: http://127.0.0.1:{}\r\n", r.port)] {
        assert_eq!(phone(port, "GET", "/", &bad, "").await.0, 403, "{bad}");
    }
    assert_eq!(r.raw(&format!("GET /api/albums HTTP/1.1\nHost: 127.0.0.1:{port}\nConnection: close\n\n"), b"").await.0, 403, "本機的連接埠也不收手機的位址");

    // 猜配對碼：次數用完就作廢
    let invite = async || r.post("/api/remote/invite", "{}").await.1["code"].as_str().unwrap().to_string();
    let first = invite().await;
    assert_eq!(phone(port, "POST", "/pair", "", "{}").await.0, 403);
    for _ in 0..4 {
        assert_eq!(phone(port, "POST", "/pair", "", r#"{"code":"AAAAAAAA"}"#).await.0, 403);
    }
    assert_eq!(phone(port, "POST", "/pair", "", &json!({"code": first}).to_string()).await.0, 403);
    let pair = async |agent: &str| {
        let body = json!({"code": invite().await}).to_string();
        let (code, head, _) = phone(port, "POST", "/pair", &format!("User-Agent: {agent}\r\n"), &body).await;
        assert_eq!(code, 200);
        assert_eq!(phone(port, "POST", "/pair", "", &body).await.0, 403, "配對碼只能用一次");
        assert!(head.contains("HttpOnly; SameSite=Strict"));
        let c = head.lines().find_map(|l| l.strip_prefix("set-cookie: ")).unwrap().split(';').next().unwrap().to_string();
        format!("Cookie: {c}\r\n")
    };
    let a = pair("Mozilla/5.0 (iPhone; CPU iPhone OS 18_0 like Mac OS X)").await;
    let b = pair("Mozilla/5.0 (Linux; Android 15; Pixel 9)").await;

    // 配對過：能瀏覽和控制，不能改設定，也看不到檔案路徑
    assert!(phone(port, "GET", "/", &a, "").await.2.contains("app.js"));
    let all: Value = serde_json::from_str(&phone(port, "GET", "/api/albums", &a, "").await.2).unwrap();
    let id = all[0]["id"].clone();
    let list = r.post("/api/pl", &json!({"name": "清單", "add": {"album": id}}).to_string()).await.1["id"].clone();
    for path in [format!("/api/albums/{id}"), "/api/home".into(), "/api/daily".into(), "/api/queue".into(), "/api/browse/albums".into(), "/api/search?q=%E6%9B%B2".into(), format!("/api/ext/album/{id}"), "/api/outputs".into(), "/player.js".into(), "/api/pl".into(), format!("/api/pl/{list}"), "/api/tags".into()] {
        let (code, _, body) = phone(port, "GET", &path, &a, "").await;
        assert!(code == 200 && !body.contains("秘密資料夾"), "{path}");
    }
    assert!(r.json(&format!("/api/albums/{id}")).await["folder"].is_string());
    assert_eq!(phone(port, "POST", "/api/do/volume", &a, r#"{"to":33}"#).await.0, 200);
    assert_eq!(r.app.player.state()["volume"], 33.0);
    assert_eq!(phone(port, "POST", "/api/do/sleep", &a, r#"{"mode":"time","minutes":30}"#).await.0, 200);
    assert_eq!(r.app.player.state()["sleep"]["mode"], "time");
    assert_eq!(phone(port, "POST", "/api/do/sleep", &a, r#"{"mode":"off"}"#).await.0, 200);
    let (code, _, body) = phone(port, "POST", "/api/do/play", &a, r#"{"ids":[99999]}"#).await;
    assert!(code == 500 && body == r#"{"error":"操作失敗"}"#);
    for (path, body, want) in [("/api/folders", r#"{"folders":[]}"#, 404), ("/api/scan", "{}", 404), ("/api/remote", r#"{"on":true}"#, 404), ("/api/remote/invite", "{}", 404), ("/api/eq", r#"{"delete":1}"#, 404),
                               ("/api/ext", r#"{"on":false}"#, 404), ("/api/ext/person/1/options", r#"{"ref":"none"}"#, 404), ("/api/window", r#"{"full":true}"#, 404), ("/api/welcome", r#"{"done":true}"#, 404), ("/api/folder/pick", "{}", 404), ("/api/report", r#"{"id":1}"#, 404),
                               ("/api/do/output", r#"{"exclusive":true}"#, 403), ("/api/do/output", r#"{"fine":true}"#, 403), ("/api/do/output", r#"{"fixed":true}"#, 403), ("/api/do/output", r#"{"device":"auto","each":true}"#, 403), ("/api/do/auto", r#"{"on":true}"#, 403), ("/api/do/taste", r#"{"id":1,"v":1}"#, 403), ("/api/do/nothing", "{}", 403),
                               // 要在電腦上另外開「清單」才行
                               ("/api/pl", r#"{"name":"x"}"#, 403), ("/api/pl/1", r#"{"delete":true}"#, 403), ("/api/tags", r#"{"name":"x"}"#, 405), ("/api/pl/import", r#"{"files":[]}"#, 403)] {
        assert_eq!(phone(port, "POST", path, &a, body).await.0, want, "{path}");
    }
    assert_eq!(phone(port, "POST", "/api/do/play", &a, &json!({"list": list}).to_string()).await.0, 200);
    for path in ["/api/settings", "/api/remote", "/api/ext", "/api/eq", "/api/taste", "/api/welcome", "/api/report", "/index.html", "/api/pl/1/m3u8", "/api/pl/trash"] {
        assert_eq!(phone(port, "GET", path, &a, "").await.0, 404, "{path}");
    }

    // 輸出只能選真的裝置；mpv 的 `pcm` 會寫成檔案
    for bad in ["pcm", "pcm/x", "null/x", "wasapi/nothing", "coreaudio/nothing", "/etc/x", ""] {
        assert_eq!(phone(port, "POST", "/api/do/output", &a, &json!({"device": bad}).to_string()).await.0, 500, "{bad}");
        assert_ne!(r.post("/api/do/output", &json!({"device": bad}).to_string()).await.0, 200, "{bad}");
    }
    assert_eq!(r.app.player.device(), "auto");
    // 沒列出來的操作一律不行，不是「找不到」
    for (action, b) in [("auto", json!({"on": true})), ("output", json!({"exclusive": true})), ("new_thing", json!({}))] {
        assert_eq!(phone(port, "POST", &format!("/api/do/{action}"), &a, &b.to_string()).await.0, 403, "{action}");
    }

    // 撤銷前先開好頭、之後才送內容的要求
    let held = async || {
        let mut s = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
        s.write_all(format!("POST /api/do/volume HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\n{a}Content-Type: application/json\r\nContent-Length: 9\r\nConnection: close\r\n\r\n").as_bytes()).await.unwrap();
        s
    };
    let mut late = held().await;
    tokio::time::sleep(Duration::from_millis(200)).await;

    // 撤銷一支：它的即時連線立刻中斷，另一支不受影響
    let mut s = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
    s.write_all(format!("GET /ws HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nOrigin: http://127.0.0.1:{port}\r\n{a}Connection: Upgrade\r\nUpgrade: websocket\r\nSec-WebSocket-Version: 13\r\nSec-WebSocket-Key: AAAAAAAAAAAAAAAAAAAAAA==\r\n\r\n").as_bytes()).await.unwrap();
    let mut head = Vec::new();
    while !head.ends_with(b"\r\n\r\n") {
        head.push(s.read_u8().await.unwrap());
    }
    assert!(head.starts_with(b"HTTP/1.1 101"));
    assert_eq!(frame(&mut s).await["type"], "state");
    let list = r.json("/api/remote").await["phones"].clone();
    assert_eq!((&list[0]["name"], &list[1]["name"], list[0].get("hash")), (&json!("iPhone"), &json!("Pixel 9"), None));
    assert_eq!(r.post("/api/remote/revoke", &json!({"id": list[0]["id"]}).to_string()).await.0, 200);
    let mut rest = Vec::new();
    let _ = timeout(Duration::from_secs(5), s.read_to_end(&mut rest)).await.expect("撤銷後連線要中斷");
    assert_eq!((phone(port, "GET", "/api/albums", &a, "").await.0, phone(port, "GET", "/api/albums", &b, "").await.0), (401, 200));

    // 整條連線都斷了，後面的內容送不進去
    let _ = late.write_all(br#"{"to":11}"#).await;
    let mut reply = String::new();
    let _ = late.read_to_string(&mut reply).await;
    assert!((reply.is_empty() || reply.starts_with("HTTP/1.1 401")) && r.app.player.state()["volume"] == 33.0, "{reply}");

    // 沒有往來的連線不能無限佔用
    let mut idle = Vec::new();
    for _ in 0..40 {
        idle.push(TcpStream::connect(("127.0.0.1", port)).await.unwrap());
    }
    let mut shut = 0;
    for s in &mut idle {
        shut += usize::from(timeout(Duration::from_millis(50), s.read_u8()).await.is_ok());
    }
    assert!((8..=12).contains(&shut), "{shut}");
    drop(idle);
    // 名額還沒還時連上就會被關掉，沒有回應
    until("名額還回來", async || {
        let mut s = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
        s.write_all(format!("GET /api/albums HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\n{b}Connection: close\r\n\r\n").as_bytes()).await.is_ok() && {
            let mut head = [0; 12];
            s.read_exact(&mut head).await.is_ok() && &head == b"HTTP/1.1 200"
        }
    }).await;

    // 存不進去：立刻失效，之後補存
    let third = pair("Mozilla/5.0 (iPad)").await;
    let id = r.json("/api/remote").await["phones"][1]["id"].clone();
    let db = lib::connect(&tmp.path().join("library.db")).unwrap();
    db.execute_batch("CREATE TRIGGER full BEFORE UPDATE ON kv WHEN NEW.k='remote' BEGIN SELECT RAISE(ABORT,'x'); END; CREATE TRIGGER full2 BEFORE INSERT ON kv WHEN NEW.k='remote' BEGIN SELECT RAISE(ABORT,'x'); END").unwrap();
    assert_eq!(r.post("/api/remote/revoke", &json!({"id": id}).to_string()).await.0, 500);
    assert_eq!(phone(port, "GET", "/api/albums", &third, "").await.0, 401);
    db.execute_batch("DROP TRIGGER full; DROP TRIGGER full2").unwrap();
    until("補存", async || lib::kv_get(&db, "remote").is_some_and(|v| v["phones"].as_array().unwrap().len() == 1)).await;
    drop(db);

    // 重新啟動後仍然記得；關掉就完全不聽
    r.stop().await;
    let r = Rig::new(tmp.path(), None).await.unwrap();
    until("重新開始聽", async || r.json("/api/remote").await["port"] != 0).await;
    let port = r.json("/api/remote").await["port"].as_u64().unwrap() as u16;
    assert_eq!(phone(port, "GET", "/api/albums", &b, "").await.0, 200);
    assert_eq!(r.post("/api/remote", r#"{"on":false}"#).await.0, 200);
    until("停止聽", async || TcpStream::connect(("127.0.0.1", port)).await.is_err()).await;
    r.stop().await;
}

#[tokio::test]
async fn equalizer_follows_the_device() {
    let tmp = tempfile::tempdir().unwrap();
    let Some(r) = Rig::new(tmp.path(), None).await else { return };
    let text = "Preamp: -6 dB\nFilter 1: ON PK Fc 1000 Hz Gain 6 dB Q 1";
    let (code, v) = r.post("/api/eq", &json!({"import": {"name": "耳機", "text": text}}).to_string()).await;
    assert!(code == 200 && v["id"] == 1, "{v}");
    let (code, v) = r.post("/api/eq", r#"{"import":{"name":"x","text":"亂寫"}}"#).await;
    assert!(code == 400 && v["error"].as_str().unwrap().contains("第 1 行"));
    assert_eq!(r.app.player.filter(), "", "匯入之後不會自己開");
    assert_eq!(r.post("/api/eq", r#"{"use":1,"on":true}"#).await.0, 200);
    assert!(r.app.player.filter().contains("equalizer=f=1000.000"));
    // 換到沒有設定的裝置就沒有 EQ，換回來又有
    assert_eq!(r.post("/api/do/output", r#"{"device":"null"}"#).await.0, 200);
    assert_eq!(r.app.player.filter(), "");
    assert_eq!(r.post("/api/do/output", r#"{"device":"auto"}"#).await.0, 200);
    assert!(r.app.player.filter().contains("equalizer"));
    assert_eq!(r.post("/api/eq", r#"{"use":1,"on":false}"#).await.0, 200);
    assert_eq!(r.app.player.filter(), "");
    assert_eq!(r.post("/api/eq", r#"{"use":9,"on":true}"#).await.0, 404);
    assert_eq!(r.post("/api/eq", r#"{"save":{"name":"x","preamp":null,"bands":[{"kind":"peak","f":1e9,"g":1,"q":1}]}}"#).await.0, 400);
    r.stop().await;
}

/// 出發點放不出來、被刪掉，或佇列比補歌早一步播完，電台都要接得下去。
#[tokio::test]
async fn radio_survives_missing_files_and_rescans() {
    let tmp = tempfile::tempdir().unwrap();
    let music = tmp.path().join("音樂");
    let mut wav = Vec::new();
    wav.extend_from_slice(b"RIFF");
    wav.extend_from_slice(&(36u32 + 16000 * 60).to_le_bytes());
    wav.extend_from_slice(b"WAVEfmt \x10\0\0\0\x01\0\x01\0");
    wav.extend_from_slice(&8000u32.to_le_bytes());
    wav.extend_from_slice(&16000u32.to_le_bytes());
    wav.extend_from_slice(b"\x02\0\x10\0data");
    wav.extend_from_slice(&(16000u32 * 60).to_le_bytes());
    wav.resize(44 + 16000 * 60, 0);
    for i in 0..24 {
        let dir = music.join(format!("專輯{i:02}"));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join(format!("曲{i:02}.wav")), &wav).unwrap();
    }
    let data = tmp.path().join("data");
    std::fs::create_dir(&data).unwrap();
    let Some(r) = Rig::new(&data, None).await else { return };
    assert_eq!(r.post("/api/folders", &json!({"folders": [music]}).to_string()).await.0, 200);
    until("掃描完", async || r.json("/api/tracks").await.as_array().unwrap().len() == 24).await;
    until("掃描結束", async || r.json("/api/settings").await["scan"]["running"] != true).await;
    let id = async |n: usize| r.json("/api/tracks").await.as_array().unwrap().iter().find(|t| t["title"] == format!("曲{n:02}")).map(|t| t["id"].as_i64().unwrap()).unwrap();
    let (a, b, c) = (id(0).await, id(1).await, id(2).await);
    let gone = |n: usize| std::fs::remove_file(music.join(format!("專輯{n:02}/曲{n:02}.wav"))).unwrap();
    gone(0);
    gone(2);
    // 第一首就放不出來：補進來的歌接著放
    assert_eq!(r.post("/api/do/radio", &json!({"track": a}).to_string()).await.0, 200);
    until("接著放", async || r.app.player.playing() && r.app.player.queue().1 >= 1).await;
    // 自動電台也一樣
    assert_eq!(r.post("/api/do/auto", r#"{"on":true}"#).await.0, 200);
    assert_eq!(r.post("/api/do/play", &json!({"ids": [c]}).to_string()).await.0, 200);
    until("自動接下去", async || r.app.player.playing() && r.app.player.queue().1 >= 1).await;
    // 出發點被刪掉之後重新掃描
    assert_eq!(r.post("/api/do/radio", &json!({"track": b}).to_string()).await.0, 200);
    until("補歌", async || r.app.player.queue().0.len() >= 9).await;
    let drop_id = r.app.player.queue().0[3];
    assert_eq!(r.post("/api/do/remove", r#"{"index":3}"#).await.0, 200);
    gone(1);
    assert_eq!(r.post("/api/scan", "{}").await.0, 200);
    // 正在播的那首檔案不見了，仍然播完；換歌後才從佇列拿掉
    until("掃描結束", async || r.json("/api/settings").await["tracks"] == 21).await;
    until("佇列也整理好", async || { let q = r.app.player.queue().0; !q.contains(&a) && !q.contains(&c) }).await;
    let n = r.app.player.queue().0.len();
    assert!(r.app.player.playing() && r.app.player.queue().0.contains(&b));
    assert_eq!(r.post("/api/do/goto", &json!({"index": n - 1}).to_string()).await.0, 200);
    until("刪掉的不見了", async || !r.app.player.queue().0.contains(&b)).await;
    until("仍然補歌", async || r.app.player.queue().0.len() > n).await;
    assert!(!r.app.player.queue().0.contains(&drop_id), "拿掉的不再回來");
    r.stop().await;
}

// ---------- 音量平衡、訊號路徑、系統匣 ----------

/// 同一張專輯的三首短曲。
async fn songs(data: &Path) {
    std::fs::create_dir_all(data.join("covers")).unwrap();
    let music = data.join("音樂");
    for i in 1..=3 {
        make(&music.join(format!("甲/{i}.flac")), 6.0, 300 * i, &[("title", &format!("曲{i}")), ("album", "甲"), ("artist", "歌手"), ("track", &i.to_string())]);
    }
    lib::scan(&data.join("library.db"), &data.join("covers"), &[music.to_str().unwrap().to_string()], &|_, _, _| {}, None).unwrap();
}

#[tokio::test]
async fn leveling_through_the_api() {
    let tmp = tempfile::tempdir().unwrap();
    if !common::has_ffmpeg() { return }
    songs(tmp.path()).await;
    let Some(r) = Rig::new(tmp.path(), None).await else { return };
    let v = r.json("/api/loudness").await;
    assert_eq!((&v["mode"], &v["paused"]), (&json!("off"), &json!(false)));
    for bad in [r#"{"mode":"loud"}"#, r#"{"paused":"x"}"#, r#"{"mode":1}"#] {
        assert_eq!(r.post("/api/loudness", bad).await.0, 400, "{bad}");
    }
    assert_eq!(r.post("/api/loudness", r#"{"mode":"auto"}"#).await.0, 200);
    until("分析完", async || r.json("/api/loudness").await["done"] == 3).await;
    let ids: Vec<i64> = r.json("/api/tracks").await.as_array().unwrap().iter().map(|t| t["id"].as_i64().unwrap()).collect();
    r.post("/api/do/play", &json!({"ids": ids}).to_string()).await;
    let state = || r.app.player.state();
    until("用專輯的音量", async || state()["level"]["by"] == "album" && !state()["out"]["out"].is_null() && state()["out"]["out"]["format"] == "float").await;
    assert_eq!((&state()["level"]["from"], state()["level"]["db"].is_number()), (&json!("scan"), true));
    let now = r.app.now().await;
    assert!(now.playing && now.artist == "歌手" && now.album == "甲" && now.dur > 5.0, "{now:?}");
    // 打開等化器後兩段並存；都關掉就完全沒有濾鏡
    r.post("/api/eq", r#"{"import":{"name":"x","text":"Filter 1: ON PK Fc 1000 Hz Gain 1 dB Q 1"}}"#).await;
    r.post("/api/eq", r#"{"use":1,"on":true}"#).await;
    let f = r.app.player.filter();
    assert!(f.find("volume=volume=").unwrap() < f.find("equalizer").unwrap(), "{f}");
    r.post("/api/eq", r#"{"use":1,"on":false}"#).await;
    r.post("/api/loudness", r#"{"mode":"off"}"#).await;
    assert_eq!(r.app.player.filter(), "");
    // 媒體鍵
    use rondo_core::desk::Key;
    let id = state()["index"].clone();
    r.app.press(Key::Next).await;
    until("下一首", async || state()["index"] != id && state()["pos"].as_f64() > Some(0.1)).await;
    r.app.press(Key::Seek(3.0)).await;
    until("跳到三秒", async || r.app.now().await.pos >= 2.8).await;
    r.app.press(Key::Pause).await;
    until("暫停", async || !r.app.now().await.playing).await;
    r.app.press(Key::Play).await;
    until("播放", async || r.app.now().await.playing).await;
    r.stop().await;
    // 重開後設定還在，也不重做
    let r = Rig::new(tmp.path(), None).await.unwrap();
    until("重新計數", async || r.json("/api/loudness").await["done"] == 3).await;
    r.stop().await;
}

/// 送到畫面上的訊號路徑只有 mpv 真的回報的東西。
#[tokio::test]
async fn signal_path_is_what_mpv_reports() {
    let tmp = tempfile::tempdir().unwrap();
    if !common::has_ffmpeg() { return }
    songs(tmp.path()).await;
    let Some(r) = Rig::new(tmp.path(), None).await else { return };
    let latest = Arc::new(std::sync::Mutex::new(Value::Null));
    let signal = async || {
        let s = r.app.player.state();
        let v = rondo_core::signal::path(&s, Some(16), &Value::Null);
        *latest.lock().unwrap() = v.clone();
        v
    };
    assert!(signal().await.is_null(), "沒有在播就沒有路徑");
    r.post("/api/do/play", r#"{"kind":"all"}"#).await;
    until("整條路徑", async || signal().await["steps"].as_array().is_some_and(|s| s.last().unwrap()["kind"] == "device")).await;
    let v = latest.lock().unwrap().clone();
    let steps = v["steps"].as_array().unwrap();
    assert_eq!(steps[0], json!({"kind": "file", "codec": "flac", "rate": 44100, "bits": 16, "channels": 1}));
    assert_eq!(steps[1], json!({"kind": "decode", "format": "s16", "rate": 44100, "channels": 1}));
    // 無聲輸出不是真的裝置，不能說原樣
    assert!(v["exact"].is_null() && steps.iter().any(|s| s["kind"] == "mode" && s["ao"] == "null"), "{v}");
    r.post("/api/do/volume", r#"{"to":50}"#).await;
    until("音量", async || signal().await["exact"] == false).await;
    assert_eq!(latest.lock().unwrap()["why"], json!(["volume"]));
    r.stop().await;
}

/// 縮到系統匣時不自動結束；圖示沒放上去就照舊結束，不留下關不掉的程式。
#[tokio::test]
async fn tray_keeps_running_only_when_visible() {
    use std::sync::atomic::Ordering;
    let tmp = tempfile::tempdir().unwrap();
    let Some(r) = Rig::new(tmp.path(), Some(Duration::from_millis(1500))).await else { return };
    assert_eq!(r.json("/api/desk").await, json!({"tray": false, "available": false, "mini": false, "keys": false, "hot": false, "taken": []}));
    assert_eq!(r.post("/api/desk", r#"{"tray":1}"#).await.0, 400);
    assert_eq!(r.post("/api/desk", r#"{"keys":1}"#).await.0, 400);
    assert_eq!(r.post("/api/window", r#"{"mini":true}"#).await.0, 404, "沒有外殼就沒有迷你播放器");
    let _ = r.app.tray.hot.set(Box::new(|on| if on { vec!["Ctrl Alt →".into()] } else { vec![] }));
    let v = r.post("/api/desk", r#"{"keys":true}"#).await.1;
    assert!(v["keys"] == true && v["taken"] == json!(["Ctrl Alt →"]) && v["tray"] == false, "{v}");
    r.app.press(rondo_core::desk::Key::Volume(-30.0)).await;
    assert_eq!(r.app.player.volume(), 70.0);
    r.app.press(rondo_core::desk::Key::Volume(50.0)).await;
    assert_eq!(r.app.player.volume(), 100.0);
    let there = Arc::new(std::sync::atomic::AtomicBool::new(true));
    let see = there.clone();
    let _ = r.app.tray.there.set(Box::new(move || see.load(Ordering::SeqCst)));
    assert_eq!(r.post("/api/desk", r#"{"tray":true}"#).await.1["available"], true);
    sleep(Duration::from_secs(4)).await;
    assert!(!r.task.is_finished(), "縮到系統匣時要留著");
    there.store(false, Ordering::SeqCst);
    timeout(Duration::from_secs(6), r.task).await.expect("沒有圖示就要結束").unwrap().unwrap();
    let r = Rig::new(tmp.path(), None).await.unwrap();
    let v = r.json("/api/desk").await;
    assert!(v["tray"] == true && v["keys"] == true, "設定要記得：{v}");
    r.stop().await;
}

// ---------- 翻內頁 ----------

/// 封面在前，掃圖照數字的順序；別張專輯的不混進來；手機只知道有幾頁。
#[tokio::test]
async fn booklets_can_be_read() {
    let tmp = tempfile::tempdir().unwrap();
    if !common::has_ffmpeg() { return }
    songs(tmp.path()).await;
    let music = tmp.path().join("音樂");
    let put = |p: &str, w: u32| {
        let p = music.join(p);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        image::RgbImage::from_pixel(w, 40, image::Rgb([w as u8, 9, 9])).save(&p).unwrap();
    };
    for (p, w) in [("甲/cover.png", 50), ("甲/folder.png", 50), ("甲/Scans/10.png", 60), ("甲/Scans/2.png", 70), ("甲/Scans/Disc 2/1.png", 80), ("甲/雜項/x.png", 90), ("別張/9.png", 95)] { put(p, w) }
    std::fs::write(music.join("甲/Scans/3.jpg"), "不是圖片").unwrap();
    // 兩片一個資料夾，掃圖在外面；同一個資料夾有兩張專輯的不猜
    for (p, album, n) in [("套裝/Disc 1/1.flac", "套裝", 1), ("套裝/Disc 2/1.flac", "套裝", 2), ("混放/a.flac", "混一", 1), ("混放/b.flac", "混二", 1), ("只有封面/1.flac", "只有封面", 1)] {
        make(&music.join(p), 1.0, 200 * n, &[("title", &format!("{album}{n}")), ("album", album), ("artist", "歌手"), ("disc", &n.to_string()), ("track", "1")]);
    }
    for (p, w) in [("套裝/BK/01.png", 61), ("套裝/BK/02.png", 62), ("混放/01.png", 63), ("混放/02.png", 64), ("只有封面/cover.png", 65)] { put(p, w) }
    let root = music.to_str().unwrap().to_string();
    let live = tmp.path().join("library.db");
    lib::scan(&live, &tmp.path().join("covers"), std::slice::from_ref(&root), &|_, _, _| {}, None).unwrap();
    lib::kv_set(&lib::connect(&live).unwrap(), "folders", &json!([root])).unwrap();
    let Some(r) = Rig::new(tmp.path(), None).await else { return };
    let album = |t: &str| -> i64 { lib::connect(&live).unwrap().query_row("SELECT album_id FROM tracks WHERE title=?", [t], |r| r.get(0)).unwrap() };
    let width = async |id: i64, n: usize| {
        let (code, head, body) = r.get(&format!("/api/scans/{id}/{n}")).await;
        if code == 200 { assert!(head.contains("image/jpeg")); image::load_from_memory(&body).unwrap().width() } else { u32::from(code) }
    };
    let id = album("曲1");
    assert_eq!(r.json(&format!("/api/scans/{id}")).await, json!({"n": 5}));
    // 封面、2、3（壞的）、10、裡面一層的
    let mut got = Vec::new();
    for n in 0..6 { got.push(width(id, n).await) }
    assert_eq!(got, [50, 70, 404, 60, 80, 404]);
    let id = album("套裝1");
    assert_eq!((r.json(&format!("/api/scans/{id}")).await["n"].as_i64(), width(id, 0).await, width(id, 1).await), (Some(2), 61, 62));
    for t in ["混一1", "混二1", "只有封面1"] {
        assert_eq!(r.json(&format!("/api/scans/{}", album(t))).await["n"], 0, "{t}");
    }
    assert_eq!(r.json("/api/scans/999999").await["n"], 0);
    assert_eq!(r.get("/api/scans/x").await.0, 400);
    r.stop().await;
}

// ---------- 早上放歌 ----------

/// 到了時間自己小聲放起來，只響一次；正在播的不打斷；看不懂的設定不收。
#[tokio::test]
async fn morning_music_starts_by_itself() {
    let tmp = tempfile::tempdir().unwrap();
    if !common::has_ffmpeg() { return }
    songs(tmp.path()).await;
    let file = tmp.path().join("library.db");
    let read = |sql: &str| -> i64 { rondo_core::library::connect(&file).unwrap().query_row(sql, [], |r| r.get(0)).unwrap() };
    let minute = || read("SELECT strftime('%H','now','localtime')*60+strftime('%M','now','localtime')");
    let put = |v: Value| rondo_core::library::kv_set(&rondo_core::library::connect(&file).unwrap(), "alarm", &v).unwrap();
    // 沒有推薦、沒有最愛時放不出來，要說得出原因
    let Some(r) = Rig::new(tmp.path(), None).await else { return };
    assert_eq!(r.json("/api/alarm").await["on"], false);
    let id = r.json("/api/tracks").await[0]["id"].clone();
    let list = r.post("/api/pl", &json!({"name": "早上", "add": {"ids": [id]}}).to_string()).await.1["id"].clone();
    for bad in [json!({"at": 1440}), json!({"at": "7:30"}), json!({"volume": 61}), json!({"volume": 0}), json!({"minutes": 1}), json!({"days": [true]}), json!({"days": [1, 1, 1, 1, 1, 1, 1]}), json!({"on": 1}), json!({"list": "x"}), json!({"last": ""}), json!({"x": 1}), json!([])] {
        assert_eq!(r.post("/api/alarm", &bad.to_string()).await.0, 400, "{bad}");
    }
    let (code, v) = r.post("/api/alarm", &json!({"on": true, "at": 0, "volume": 9, "minutes": 30, "list": list}).to_string()).await;
    assert_eq!((code, &v["on"], &v["volume"], v["last"] == ""), (200, &json!(true), &json!(9.0), false), "今天已經過了的不響");
    r.post("/api/do/volume", r#"{"to":80}"#).await;
    r.stop().await;
    // 正好是這一分鐘
    put(json!({"on": true, "at": minute(), "volume": 9, "minutes": 30, "list": list}));
    let Some(r) = Rig::new(tmp.path(), None).await else { return };
    let ends = std::time::Instant::now() + Duration::from_secs(25);
    while !r.app.player.playing() {
        assert!(std::time::Instant::now() < ends, "沒有自己放起來");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    tokio::time::sleep(Duration::from_millis(500)).await;
    let s = r.app.player.state();
    assert_eq!((&s["volume"], &s["sleep"]["mode"], r.app.player.queue().0.len()), (&json!(9.0), &json!("time"), 1));
    // 按停之後，同一天不再響
    r.post("/api/do/toggle", "{}").await;
    tokio::time::sleep(Duration::from_secs(12)).await;
    assert!(!r.app.player.playing());
    r.stop().await;
    // 正在播的不打斷，也算響過了
    put(json!({"on": true, "at": minute(), "volume": 9, "minutes": 30, "list": list}));
    let Some(r) = Rig::new(tmp.path(), None).await else { return };
    r.post("/api/do/volume", r#"{"to":80}"#).await;
    r.post("/api/do/repeat", r#"{"mode":"all"}"#).await;
    r.post("/api/do/play", r#"{"kind":"all"}"#).await;
    let n = r.app.player.queue().0.len();
    let ends = std::time::Instant::now() + Duration::from_secs(25);
    while r.json("/api/alarm").await["last"] == "" {
        assert!(std::time::Instant::now() < ends, "沒有記下來");
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    assert_eq!((r.app.player.state()["volume"].as_f64(), r.app.player.queue().0.len(), n > 1), (Some(80.0), n, true));
    r.stop().await;
}

// ---------- 睡眠定時 ----------

#[tokio::test]
async fn sleep_timer_through_the_api() {
    let tmp = tempfile::tempdir().unwrap();
    if !common::has_ffmpeg() { return }
    songs(tmp.path()).await;
    let Some(r) = Rig::new(tmp.path(), None).await else { return };
    let set = async |b: Value| r.post("/api/do/sleep", &b.to_string()).await.0;
    for bad in [json!({}), json!({"mode": "x"}), json!({"mode": "time"}), json!({"mode": "time", "minutes": 0}), json!({"mode": "time", "minutes": -5}), json!({"mode": "time", "minutes": 1e9}), json!({"mode": "time", "minutes": "x"})] {
        assert_eq!(set(bad.clone()).await, 400, "{bad}");
    }
    let mut ws = r.ws().await;
    let ids: Vec<i64> = r.json("/api/tracks").await.as_array().unwrap().iter().map(|t| t["id"].as_i64().unwrap()).collect();
    r.post("/api/do/play", &json!({"ids": ids}).to_string()).await;
    assert_eq!(set(json!({"mode": "album"})).await, 200);
    // 這首之後還有兩首，各六秒
    let v = wait_for(&mut ws, "整張專輯的剩餘時間", |m| m["state"]["sleep"]["mode"] == "album").await;
    assert!((v["state"]["sleep"]["tail"].as_f64().unwrap() - 12.0).abs() < 0.5, "{}", v["state"]["sleep"]);
    assert_eq!(set(json!({"mode": "time", "minutes": 30})).await, 200);
    let v = wait_for(&mut ws, "三十分鐘", |m| m["state"]["sleep"]["mode"] == "time").await;
    assert!(v["state"]["sleep"]["left"].as_f64().unwrap() > 1790.0);
    assert_eq!(set(json!({"mode": "off"})).await, 200);
    wait_for(&mut ws, "取消", |m| m["type"] == "state" && m["state"]["sleep"].is_null()).await;
    // 時間到了由伺服器自己停
    until("在播", async || r.app.player.playing()).await;
    assert_eq!(set(json!({"mode": "time", "minutes": 0.01})).await, 200);
    until("停下來", async || !r.app.player.playing() && r.app.player.sleep().is_none()).await;
    r.stop().await;
}

// ---------- 每個輸出裝置的設定 ----------

/// 固定在 100% 的裝置：調不動；取消後回到原本的音量，重開也記得。
#[tokio::test]
async fn a_fixed_output_stays_at_full_volume() {
    let tmp = tempfile::tempdir().unwrap();
    {
        let Some(r) = Rig::new(tmp.path(), None).await else { return };
        let post = async |path: &str, b: Value| assert_eq!(r.post(path, &b.to_string()).await.0, 200, "{b}");
        post("/api/do/volume", json!({"to": 35})).await;
        post("/api/do/output", json!({"fixed": true})).await;
        post("/api/do/volume", json!({"to": 10})).await;
        assert_eq!(r.app.player.volume(), 100.0);
        post("/api/do/output", json!({"fixed": false})).await;
        assert_eq!(r.app.player.volume(), 35.0);
        post("/api/do/output", json!({"each": true})).await;
        post("/api/do/output", json!({"fixed": true})).await;
        r.stop().await;
    }
    let Some(r) = Rig::new(tmp.path(), None).await else { return };
    let s = r.json("/api/settings").await;
    assert_eq!((&s["fixed"], &s["each"], r.app.player.volume()), (&json!(true), &json!(true), 100.0));
    r.stop().await;
}

#[tokio::test]
async fn each_output_keeps_its_settings() {
    let tmp = tempfile::tempdir().unwrap();
    let post = async |r: &Rig, path: &str, b: Value| r.post(path, &b.to_string()).await.0;
    {
        let Some(r) = Rig::new(tmp.path(), None).await else { return };
        let now = || (r.app.player.exclusive(), r.app.loudness.mode().name(), r.app.player.filter().contains("crossfeed"));
        assert_eq!(now(), (false, "off", false), "預設什麼都不改");
        for bad in [json!({"cross": 9}), json!({"cross": -1}), json!({"cross": "x"}), json!({"compare": 1})] {
            assert_eq!(post(&r, "/api/eq", bad.clone()).await, 400, "{bad}");
        }
        // 沒有記過的裝置沿用目前的設定
        assert_eq!(post(&r, "/api/do/output", json!({"device": "auto", "exclusive": true})).await, 200);
        assert_eq!(post(&r, "/api/loudness", json!({"mode": "album"})).await, 200);
        assert_eq!(post(&r, "/api/eq", json!({"cross": 2})).await, 200);
        assert_eq!(now(), (true, "album", true));
        assert_eq!(post(&r, "/api/do/output", json!({"device": "null"})).await, 200);
        assert_eq!(now(), (true, "album", false), "交叉饋送只跟著耳機");
        assert_eq!(post(&r, "/api/do/output", json!({"exclusive": false})).await, 200);
        assert_eq!(post(&r, "/api/loudness", json!({"mode": "off"})).await, 200);
        // 來回切換各自恢復；選不到的裝置什麼都不變
        assert_eq!(post(&r, "/api/do/output", json!({"device": "auto"})).await, 200);
        assert_eq!(now(), (true, "album", true));
        assert_eq!(post(&r, "/api/do/output", json!({"device": "沒有"})).await, 500);
        assert_eq!(now(), (true, "album", true));
        assert_eq!(post(&r, "/api/do/output", json!({"device": "null"})).await, 200);
        assert_eq!(now(), (false, "off", false));

        // 比較：不經過等化器，但一樣大聲；一改設定就結束
        let id = r.post("/api/eq", &json!({"import": {"name": "x", "text": "Preamp: -6 dB\nFilter: ON PK Fc 1000 Hz Gain 6 dB Q 1"}}).to_string()).await.1["id"].clone();
        assert_eq!(post(&r, "/api/eq", json!({"use": id, "on": true})).await, 200);
        assert_eq!(post(&r, "/api/eq", json!({"compare": true})).await, 200);
        let f = r.app.player.filter();
        assert!(!f.contains("equalizer") && f.contains("volume=volume=-"), "{f}");
        assert_eq!(r.json("/api/eq").await["compare"], true);
        assert_eq!(post(&r, "/api/eq", json!({"use": id, "on": true})).await, 200);
        assert!(r.app.player.filter().contains("equalizer") && r.json("/api/eq").await["compare"] == false);
        // 測試用的輸出不會被記住，停在真的裝置上才關
        assert_eq!(post(&r, "/api/do/output", json!({"device": "auto"})).await, 200);
        r.stop().await;
    }
    // 重開之後都還在
    let Some(r) = Rig::new(tmp.path(), None).await else { return };
    let now = || (r.app.player.exclusive(), r.app.loudness.mode().name(), r.app.player.filter().contains("crossfeed"));
    assert_eq!((r.app.player.exclusive(), r.app.loudness.mode().name(), &r.json("/api/eq").await["cross"]), (true, "album", &json!(2)));
    assert_eq!(post(&r, "/api/do/output", json!({"device": "null"})).await, 200);
    assert_eq!(now(), (false, "off", false));
    r.stop().await;
}

/// 存成設定的樣子的假耳朵：左耳先聽到左邊的喇叭。
fn ears(id: i64, name: &str) -> Value {
    use base64::Engine;
    let one = |at: usize, g: f32| (0..64).map(move |i| if i == at { g } else { 0.0 });
    let b: Vec<u8> = one(0, 1.0).chain(one(11, 0.5)).chain(one(11, 0.5)).chain(one(0, 1.0)).flat_map(f32::to_le_bytes).collect();
    json!({"id": id, "name": name, "rate": 44100, "db": -6.5, "ir": base64::engine::general_purpose::STANDARD.encode(b)})
}

#[tokio::test]
async fn sofa_follows_the_output() {
    let tmp = tempfile::tempdir().unwrap();
    let data = tmp.path().join("資料's [1], x;y");
    std::fs::create_dir(&data).unwrap();
    if !common::has_ffmpeg() { return }
    songs(&data).await;
    lib::kv_set(&lib::open(&data.join("library.db")).unwrap(), "sofa", &json!([ears(1, "甲"), ears(2, "乙")])).unwrap();
    let Some(r) = Rig::new(&data, None).await else { return };
    let post = async |b: Value| r.post("/api/eq", &b.to_string()).await.0;
    let used = || r.app.player.filter().contains("afir");
    let v = r.json("/api/eq").await;
    assert!(v["sofa"].is_null() && v["sofas"] == json!([{"id": 1, "name": "甲"}, {"id": 2, "name": "乙"}]) && !used(), "{v}");
    for (bad, want) in [(json!({"sofa": 9}), 404), (json!({"sofa": "x"}), 400), (json!({"sofa": null}), 400), (json!({"drop_sofa": "x"}), 400)] {
        assert_eq!(post(bad.clone()).await, want, "{bad}");
    }
    // 和交叉饋送只用一種
    assert_eq!(post(json!({"cross": 2})).await, 200);
    assert_eq!(post(json!({"sofa": 1})).await, 200);
    let v = r.json("/api/eq").await;
    assert!(v["sofa"] == 1 && v["cross"] == 0, "{v}");
    // 送到畫面的狀態也有
    let (mut ws, mut got) = (r.ws().await, Vec::new());
    timeout(Duration::from_secs(10), async {
        while !String::from_utf8_lossy(&got).contains("\"sofa\":{\"db\":-6.5,\"name\":\"甲\"}") {
            got.push(ws.read_u8().await.unwrap());
        }
    }).await.unwrap();
    // 真的在播的時候 mpv 收得下，資料夾名稱有奇怪的字也一樣
    r.post("/api/do/play", r#"{"kind":"all"}"#).await;
    until("真的在播", async || r.app.player.state()["pos"].as_f64().unwrap_or(0.0) > 0.3).await;
    assert!(used() && !r.app.player.filter().contains("crossfeed"), "{}", r.app.player.filter());
    assert_eq!(post(json!({"cross": 1})).await, 200);
    assert!(!used() && r.json("/api/eq").await["sofa"].is_null());
    // 只跟著選它的裝置
    assert_eq!(post(json!({"sofa": 2})).await, 200);
    assert_eq!(r.post("/api/do/output", r#"{"device":"null"}"#).await.0, 200);
    assert!(!used());
    assert_eq!(r.post("/api/do/output", r#"{"device":"auto"}"#).await.0, 200);
    assert!(used());
    // 移除正在用的就回到關閉
    assert_eq!(post(json!({"drop_sofa": 2})).await, 200);
    let v = r.json("/api/eq").await;
    assert!(!used() && v["sofa"].is_null() && v["cross"] == 0 && v["sofas"].as_array().unwrap().len() == 1, "{v}");
    assert_eq!(post(json!({"sofa": 1})).await, 200);
    r.stop().await;
    // 重開還在，寫出來的暫存不見了也會重做
    std::fs::remove_dir_all(data.join("sofa")).unwrap();
    let r = Rig::new(&data, None).await.unwrap();
    assert!(r.json("/api/eq").await["sofa"] == 1);
    r.post("/api/do/play", r#"{"kind":"all"}"#).await;
    until("真的在播", async || r.app.player.state()["pos"].as_f64().unwrap_or(0.0) > 0.3).await;
    assert!(r.app.player.filter().contains("afir"));
    assert!(data.join("sofa").read_dir().unwrap().count() == 1);
    r.stop().await;
}

/// 真的讀一個自製的 SOFA 檔。Windows 附的 mpv 讀得了；別的 mpv 讀不了時要說清楚，什麼都不留下。
#[tokio::test]
async fn sofa_files_are_added() {
    use base64::Engine;
    let tmp = tempfile::tempdir().unwrap();
    let data = tmp.path().join("資料");
    std::fs::create_dir(&data).unwrap();
    let Some(r) = Rig::new(&data, None).await else { return };
    let send = async |name: &str, b: &[u8]| {
        r.post("/api/sofa", &json!({"name": name, "data": base64::engine::general_purpose::STANDARD.encode(b)}).to_string()).await
    };
    let good = include_bytes!("sofa/ears.sofa");
    let mut broken = good.to_vec();
    broken[600..].fill(0xff);
    for (b, want) in [(&b"RIFF"[..], "不是 SOFA"), (&good[..300], "SOFA"), (&broken[..], "SOFA")] {
        let (code, v) = send("壞的", b).await;
        assert!(code == 400 && v["error"].as_str().unwrap().contains(want), "{code} {v}");
    }
    let (code, v) = send("耳朵", good).await;
    if cfg!(windows) || code == 200 {
        assert_eq!(code, 200, "{v}");
        let q = r.json("/api/eq").await;
        assert!(q["sofas"][0]["name"] == "耳朵" && q["sofa"] == v["id"], "{q}");
        // 左邊的喇叭左耳先聽到，也比較大聲
        let all = lib::kv_get(&lib::open(&data.join("library.db")).unwrap(), "sofa").unwrap();
        let db = all[0]["db"].as_f64().unwrap();
        assert!((-10.0..-3.0).contains(&db), "{db}");
        let ir = base64::engine::general_purpose::STANDARD.decode(all[0]["ir"].as_str().unwrap()).unwrap();
        let x: Vec<f32> = ir.as_chunks::<4>().0.iter().map(|c| f32::from_le_bytes(*c)).collect();
        let peak = |i: usize| { let n = x.len() / 4; x[i * n..(i + 1) * n].iter().copied().enumerate().fold((0, 0f32), |a, v| if v.1.abs() > a.1 { (v.0, v.1.abs()) } else { a }) };
        let (ll, lr, rl, rr) = (peak(0), peak(1), peak(2), peak(3));
        assert!((9..=13).contains(&(lr.0 - ll.0)) && (9..=13).contains(&(rl.0 - rr.0)) && ll.1 > lr.1 * 1.5 && rr.1 > rl.1 * 1.5, "{ll:?} {lr:?} {rl:?} {rr:?}");
    } else {
        assert!(code == 400 && v["error"].as_str().unwrap().contains("這個版本的 mpv"), "{code} {v}");
        assert_eq!(r.json("/api/eq").await["sofas"], json!([]));
    }
    // 讀檔用的暫存都收掉了
    let left = std::fs::read_dir(data.join("sofa")).map_or(0, |d| d.flatten().filter(|e| e.path().is_dir()).count());
    assert_eq!(left, 0);
    r.stop().await;
}

#[tokio::test]
async fn finer_resampling_is_off_until_asked() {
    let tmp = tempfile::tempdir().unwrap();
    let Some(r) = Rig::new(tmp.path(), None).await else { return };
    assert_eq!(r.app.player.state()["fine"], false);
    for on in [true, false, true] {
        assert_eq!(r.post("/api/do/output", &json!({"fine": on}).to_string()).await.0, 200, "mpv 要收得下");
        assert_eq!(r.app.player.state()["fine"], on);
    }
    r.stop().await;
    let r = Rig::new(tmp.path(), None).await.unwrap();
    assert_eq!(r.app.player.state()["fine"], true, "重開後還在，mpv 也開得起來");
    r.stop().await;
}

/// 比較原音時關掉視窗（縮到系統匣繼續播），等化器要自己回來。
#[tokio::test]
async fn comparing_ends_when_nobody_is_looking() {
    let tmp = tempfile::tempdir().unwrap();
    let Some(r) = Rig::new(tmp.path(), None).await else { return };
    let ws = r.ws().await;
    assert_eq!(r.post("/api/eq", r#"{"compare":true}"#).await.0, 200);
    sleep(Duration::from_millis(3500)).await;
    assert_eq!(r.json("/api/eq").await["compare"], true, "還開著就不能動");
    drop(ws);
    let end = std::time::Instant::now() + Duration::from_secs(8);
    while r.json("/api/eq").await["compare"] == true {
        assert!(std::time::Instant::now() < end, "視窗關了，等化器還是沒有回來");
        sleep(Duration::from_millis(200)).await;
    }
    // 換成迷你播放器時，中間一直有畫面連著
    let _ws = r.ws().await;
    let _ = r.app.tray.mini.set(Box::new(|_| {}));
    assert_eq!(r.post("/api/eq", r#"{"compare":true}"#).await.0, 200);
    assert_eq!(r.post("/api/window", r#"{"mini":true}"#).await.0, 200);
    assert_eq!(r.json("/api/eq").await["compare"], false);
    r.stop().await;
}

/// 清單、標籤、匯入的網址：從新增到播放、復原，以及壞掉的內容。
#[tokio::test]
async fn playlists_tags_and_import() {
    let tmp = tempfile::tempdir().unwrap();
    library(tmp.path());
    let Some(r) = Rig::new(tmp.path(), None).await else { return };
    let ids: Vec<i64> = serde_json::from_value(r.json("/api/ids?kind=all").await).unwrap();
    let send = async |path: &str, b: Value| { let (code, v) = r.post(path, &b.to_string()).await; assert_eq!(code, 200, "{path} {b} {v}"); v };
    let queue = || r.app.player.queue();

    // 整個音樂庫隨機播放：一首不多、一首不少
    send("/api/do/play", json!({"kind": "all", "shuffle": true})).await;
    let mut all = queue().0;
    assert_ne!(all, ids);
    all.sort_unstable();
    assert_eq!(all, { let mut l = ids.clone(); l.sort_unstable(); l });

    let x = send("/api/pl", json!({"name": "清單", "add": {"ids": [ids[0], ids[1], ids[0]]}})).await["id"].as_i64().unwrap();
    let at = format!("/api/pl/{x}");
    assert_eq!(send(&at, json!({"add": {"ids": [ids[1], ids[2]]}})).await, json!({"added": 0, "dups": 1, "of": 2}));
    assert_eq!(send(&at, json!({"add": {"ids": [ids[1], ids[2]]}, "dup": "skip"})).await["added"], 1);
    let v = r.json(&at).await;
    let items: Vec<i64> = serde_json::from_value(v["items"].clone()).unwrap();
    assert_eq!((&v["ids"], &v["dur"], &v["smart"]), (&json!([ids[0], ids[1], ids[0], ids[2]]), &json!(800.0), &json!(false)));
    // 點第二次出現的那首，要從那裡開始
    send("/api/do/play", json!({"list": x, "item": items[2], "start": ids[0]})).await;
    assert_eq!(queue(), (vec![ids[0], ids[1], ids[0], ids[2]], 2));
    send("/api/do/add", json!({"list": x})).await;
    assert_eq!(queue().0.len(), 8);
    send("/api/do/play", json!({"list": x, "shuffle": true})).await;
    assert_eq!((queue().0.len(), queue().1), (4, 0));
    send(&at, json!({"move": [items[3]], "before": items[0]})).await;
    send(&at, json!({"remove": [items[0]]})).await;
    send(&at, json!({"name": "新名字"})).await;
    assert_eq!(r.json(&at).await["ids"], json!([ids[2], ids[1], ids[0]]));
    send(&at, json!({"restore": [items[0]]})).await;
    assert_eq!(r.json(&at).await["ids"].as_array().unwrap().len(), 4);

    // 智慧清單：聽過就離開，但畫面上還看得到的那首仍然點得動
    let rule = json!({"all": true, "rules": [{"f": "person", "role": "composer", "op": "is", "v": "作曲1"}, {"f": "plays", "op": "eq", "v": 0}], "sort": "year"});
    let n = send("/api/pl/preview", rule.clone()).await["ids"].as_array().unwrap().len();
    let s = send("/api/pl", json!({"name": "作曲1、沒聽過", "rule": rule})).await["id"].as_i64().unwrap();
    let first = r.json(&format!("/api/pl/{s}")).await["ids"][0].as_i64().unwrap();
    assert!(n > 0);
    lib::played(&lib::open(&tmp.path().join("library.db")).unwrap(), first, 1.0).unwrap();
    assert_eq!(r.json(&format!("/api/pl/{s}")).await["ids"].as_array().unwrap().len(), n - 1);
    send("/api/do/play", json!({"list": s, "start": first})).await;
    assert_eq!((queue().0[0], queue().0.len(), queue().1), (first, n, 0));
    assert_eq!(r.post(&format!("/api/pl/{s}"), r#"{"add":{"ids":[1]}}"#).await.0, 400);

    // 把目前的佇列存成清單
    let q = send("/api/pl", json!({"name": "佇列", "add": {"queue": true}})).await["id"].clone();
    assert_eq!(r.json(&format!("/api/pl/{q}")).await["ids"], json!(queue().0));
    send(&format!("/api/pl/{q}"), json!({"delete": true})).await;

    // 標籤：建立、播放、開電台
    let t = send("/api/tags", json!({"name": "睡前", "kind": "track", "ids": [ids[5]]})).await["id"].as_i64().unwrap();
    let album = r.json("/api/albums").await[0]["id"].as_i64().unwrap();
    send(&format!("/api/tags/{t}"), json!({"kind": "album", "ids": [album]})).await;
    assert_eq!(r.json(&format!("/api/tags?kind=album&id={album}")).await[0]["on"], true);
    send("/api/do/play", json!({"tag": t})).await;
    assert!(queue().0.len() >= 4);
    for seed in [json!({"list": x}), json!({"tag": t})] {
        send("/api/do/radio", seed.clone()).await;
        until("清單的電台補歌", async || queue().0.len() >= 9).await;
        let state = r.json("/api/queue").await;
        // 第一首剛好是正在播的，前面的佇列會留著，所以看最後一首
        assert!(state["tracks"].as_array().unwrap().last().unwrap()["why"]["k"].is_string(), "{seed}");
    }
    let none = send("/api/pl", json!({"name": "空的"})).await["id"].clone();
    assert_eq!(r.post("/api/do/radio", &json!({"list": none}).to_string()).await.0, 404);
    assert_eq!(r.post("/api/do/play", &json!({"list": none}).to_string()).await.0, 200);

    // 匯出，再匯入同一份
    let (code, head, text) = r.get(&format!("{at}/m3u8")).await;
    assert!(code == 200 && head.contains("filename*=utf-8''%e6%96%b0") && String::from_utf8_lossy(&text).starts_with("#EXTM3U\n#PLAYLIST:新名字\n"), "{head}");
    let b64 = |b: &[u8]| { let t = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/"; b.chunks(3).flat_map(|c| { let n = (c[0] as u32) << 16 | (*c.get(1).unwrap_or(&0) as u32) << 8 | *c.get(2).unwrap_or(&0) as u32; (0..4).map(move |i| if i <= c.len() { t[(n >> (18 - 6 * i) & 63) as usize] as char } else { '=' }) }).collect::<String>() };
    let csv = "title;artist;album;isrc\n曲1-1;歌手1;專輯1;\n沒有這首;誰;哪張;\n";
    let p = send("/api/pl/import", json!({"files": [{"name": "a.m3u8", "data": b64(&text)}, {"name": "b.csv", "data": b64(csv.as_bytes())}, {"name": "c.xlsx", "data": b64(b"PK\x03\x04junk")}]})).await;
    assert!(p["files"][0]["name"] == "新名字" && p["files"][0]["rows"].as_array().unwrap().iter().all(|r| r["id"].is_i64()), "{p}");
    assert!(p["files"][1]["rows"][0]["id"].is_i64() && p["files"][1]["rows"][1].get("id").is_none() && p["files"][2]["error"].is_string(), "{p}");
    assert_eq!(r.json("/api/pl").await["lists"].as_array().unwrap().len(), 3, "預覽不會改動任何東西");
    let job = format!("/api/pl/import/{}", p["job"]);
    let done = send(&job, json!({"files": [{"plan": 0, "name": "甲"}, {"plan": 1, "name": "乙", "picks": {"0": ids[7]}, "keep": true}]})).await;
    assert_eq!(r.post(&job, r#"{"files":[]}"#).await.0, 404, "同一次預覽只能匯入一次");
    let v = r.json(&format!("/api/pl/{}", done["lists"][1])).await;
    assert!(v["ids"] == json!([ids[7], 0]) && v["lost"]["1"]["title"] == "沒有這首", "{v}");
    let undo = format!("/api/pl/batch/{}", done["batch"]);
    assert_eq!(send(&undo, json!({"undo": true})).await["lists"], 2);
    assert_eq!(r.json("/api/pl").await["lists"].as_array().unwrap().len(), 3);
    assert_eq!(send(&undo, json!({"undo": false})).await["lists"], 2);

    send(&at, json!({"delete": true})).await;
    assert_eq!((r.get(&at).await.0, r.json("/api/pl/trash").await[0]["name"].clone()), (404, json!("新名字")));
    send(&at, json!({"delete": false})).await;
    for (path, b) in [("/api/pl", json!({})), ("/api/pl", json!({"name": " "})), ("/api/pl", json!({"name": "x", "rule": {"rules": [{"f": "path"}]}})), (&at, json!({})), (&at, json!({"add": {"ids": ["x"]}})), (&at, json!({"remove": 1})),
                      (&at, json!({"add": {"ids": [1]}, "dup": "x"})), ("/api/tags", json!({"name": "x", "kind": "file", "ids": []})), ("/api/pl/import", json!({"files": [{"name": "x", "data": "不是"}]})), ("/api/pl/import", json!({"files": []}))] {
        assert_eq!(r.post(path, &b.to_string()).await.0, 400, "{path} {b}");
    }
    for path in ["/api/pl/999", "/api/tags/999", "/api/pl/x", "/api/pl/999/m3u8"] {
        assert_eq!(r.get(path).await.0, 404, "{path}");
    }
    assert_eq!(r.post("/api/pl/999", r#"{"name":"x"}"#).await.0, 404);
    assert_eq!(r.post("/api/do/play", r#"{"list":999}"#).await.0, 404);
    let before = queue();
    for b in ["{}", r#"{"playlist":1}"#, r#"{"kind":"什麼"}"#] {
        assert_eq!((r.post("/api/do/play", b).await.0, r.post("/api/do/add", b).await.0), (400, 400), "{b}");
    }
    assert_eq!(queue(), before, "不認得的來源不動佇列");
    r.stop().await;
}

/// 真的音檔：改檔名、換資料夾、暫時拿走，重新掃描後清單還在。
#[tokio::test]
async fn playlists_follow_real_files() {
    let tmp = tempfile::tempdir().unwrap();
    let (data, root) = (tmp.path().join("資料"), tmp.path().join("音樂"));
    let Some(r) = Rig::new(&data, None).await else { return };
    for i in 1..=3u32 {
        make(&root.join(format!("專輯/0{i}.flac")), 1.0, 300 * i, &[("title", &format!("曲{i}")), ("artist", "水樹奈々"), ("album", "專輯")]);
    }
    make(&root.join("沒有標籤.wav"), 1.5, 500, &[]);
    let scan = async |n: usize| {
        assert_eq!(r.post("/api/scan", "{}").await.0, 200);
        until("掃描", async || r.json("/api/ids?kind=all").await.as_array().unwrap().len() == n).await;
        sleep(Duration::from_millis(300)).await;
    };
    assert_eq!(r.post("/api/folders", &json!({"folders": [root]}).to_string()).await.0, 200);
    until("掃描完成", async || r.json("/api/ids?kind=all").await.as_array().unwrap().len() == 4).await;
    let x = r.post("/api/pl", r#"{"name":"清單","add":{"kind":"all"}}"#).await.1["id"].clone();
    let titles = async || {
        let v = r.json(&format!("/api/pl/{x}")).await;
        let ids: Vec<String> = v["ids"].as_array().unwrap().iter().filter(|i| **i != 0).map(|i| i.to_string()).collect();
        let rows = r.json(&format!("/api/rows?ids={}", ids.join(","))).await;
        (rows.as_array().unwrap().iter().map(|t| t["title"].as_str().unwrap().to_string()).collect::<Vec<_>>(), v["lost"].as_object().unwrap().len())
    };
    let before = titles().await;
    std::fs::create_dir(root.join("新")).unwrap();
    std::fs::rename(root.join("專輯/01.flac"), root.join("新/第一首.flac")).unwrap();
    std::fs::rename(root.join("沒有標籤.wav"), root.join("新/改名.wav")).unwrap();
    std::fs::rename(root.join("專輯/02.flac"), tmp.path().join("02.flac")).unwrap();
    scan(3).await;
    let now = titles().await;
    assert!(now.1 == 1 && now.0.iter().any(|t| t == "改名") && now.0.iter().any(|t| t == "曲1") && !now.0.iter().any(|t| t == "曲2"), "{before:?} {now:?}");
    std::fs::rename(tmp.path().join("02.flac"), root.join("專輯/02.flac")).unwrap();
    scan(4).await;
    let now = titles().await;
    assert_eq!((now.1, now.0.len()), (0, 4));
    assert!(now.0.iter().zip(&before.0).all(|(a, b)| a == b || a == "改名"), "順序不變");
    r.stop().await;
}

/// 佇列：每種改動都能復原，換掉的可以切換回來，重開還在；歌不見了就不放回去。
#[tokio::test]
async fn queues_can_be_undone_and_switched() {
    let tmp = tempfile::tempdir().unwrap();
    let (data, root) = (tmp.path().join("資料"), tmp.path().join("音樂"));
    let Some(r) = Rig::new(&data, None).await else { return };
    for i in 1..=6u32 {
        make(&root.join(format!("專輯{}/0{i}.flac", i.div_ceil(3))), 30.0, 100 * i, &[("title", &format!("曲{i}")), ("artist", "水樹奈々"), ("album", &format!("專輯{}", i.div_ceil(3)))]);
    }
    assert_eq!(r.post("/api/folders", &json!({"folders": [root]}).to_string()).await.0, 200);
    let count = async |r: &Rig| r.json("/api/ids?kind=all").await.as_array().unwrap().len();
    until("掃描完成", async || count(&r).await == 6).await;
    let albums = r.json("/api/albums").await;
    let id = |n: usize| albums.as_array().unwrap().iter().find(|a| a["title"] == format!("專輯{n}")).unwrap()["id"].as_i64().unwrap();
    let act = async |r: &Rig, a: &str, b: Value| assert_eq!(r.post(&format!("/api/do/{a}"), &b.to_string()).await.0, 200, "{a}");
    act(&r, "play", json!({"album": id(1)})).await;
    let one = r.app.player.queue().0;
    assert_eq!(one.len(), 3);
    act(&r, "undo", json!({})).await;
    assert_eq!(r.app.player.queue().0, one, "一開始沒有東西可以復原");
    // 每種改動
    for (a, b) in [("add", json!({"album": id(2), "at": 0})), ("move", json!({"index": 0, "id": one[0], "to": 3})), ("remove", json!({"index": 1})), ("shuffle", json!({})), ("clear", json!({})), ("play", json!({"album": id(2)})), ("radio", json!({"album": id(2)}))] {
        act(&r, a, b).await;
        act(&r, "undo", json!({})).await;
        assert_eq!(r.app.player.queue().0, one, "{a}");
    }
    // 換掉之後按了暫停：復原只是放回去，不能自己出聲；接著按播放就從停下來的地方播
    act(&r, "play", json!({"album": id(2)})).await;
    act(&r, "toggle", json!({})).await;
    act(&r, "undo", json!({})).await;
    sleep(Duration::from_millis(300)).await;
    assert_eq!((r.app.player.queue().0, r.app.player.playing()), (one.clone(), false), "暫停中按復原");
    act(&r, "toggle", json!({})).await;
    until("按了才播", async || r.app.player.playing() && r.app.player.position().0 > 0.2).await;
    assert_eq!(r.json("/api/queues").await, json!([]), "復原之後不必再留");
    assert_eq!(r.post("/api/do/move", &json!({"index": 0, "id": 999_999, "to": 2}).to_string()).await.0, 500);
    // 切換
    act(&r, "play", json!({"album": id(2)})).await;
    let two = r.app.player.queue().0;
    act(&r, "goto", json!({"index": 2})).await;
    until("存好", async || r.json("/api/queues").await.as_array().unwrap().len() == 1).await;
    let l = r.json("/api/queues").await;
    assert!(l[0]["name"] == "專輯1" && l[0]["n"] == 3 && l[0]["title"] == "曲1", "{l}");
    act(&r, "switch", json!({"id": l[0]["id"]})).await;
    assert_eq!(r.app.player.queue(), (one.clone(), 0));
    until("換過來", async || r.json("/api/queues").await[0]["name"] == "專輯2").await;
    assert_eq!(r.post("/api/do/switch", r#"{"id":999}"#).await.0, 404);
    act(&r, "undo", json!({})).await;
    assert_eq!(r.app.player.queue(), (two.clone(), 2));
    act(&r, "play", json!({"kind": "all"})).await;
    until("兩份", async || r.json("/api/queues").await.as_array().unwrap().iter().any(|q| q["name"] == "專輯2")).await;
    // 清單自己就叫「最愛」的，和從最愛開始的分得出來：畫面只翻後面那種
    let made = r.post("/api/pl", &json!({"name": "最愛", "add": {"ids": &one[..2]}}).to_string()).await.1;
    act(&r, "play", json!({"list": made["id"]})).await;
    act(&r, "play", json!({"album": id(1)})).await;
    until("清單的名稱", async || r.json("/api/queues").await.as_array().unwrap().iter().any(|q| q["name"] == "最愛 ")).await;
    r.stop().await;

    // 重開之後還在；已經不在音樂庫的不放回去
    let r = Rig::new(&data, None).await.unwrap();
    let l = r.json("/api/queues").await;
    let q = l.as_array().unwrap().iter().find(|q| q["name"] == "專輯2").unwrap()["id"].clone();
    let db = lib::connect(&data.join("library.db")).unwrap();
    db.execute("DELETE FROM tracks WHERE id=?", [two[0]]).unwrap();
    act(&r, "switch", json!({"id": q})).await;
    assert_eq!(r.app.player.queue(), (two[1..].to_vec(), 1), "停在同一首");
    r.stop().await;
}

/// 這首歌的其他版本：說得出是哪一種，內容和曲目清單的一樣；沒有就是空的。
#[tokio::test]
async fn versions_of_a_song() {
    if !common::has_ffmpeg() { return }
    let tmp = tempfile::tempdir().unwrap();
    let (data, music) = (tmp.path().join("資料"), tmp.path().join("音樂"));
    for (i, (title, album)) in [("海へ (TV size)", "海へ"), ("海へ", "海へ"), ("海へ (off vocal)", "海へ"), ("海へ ～after～", "海へ"), ("海へ", "四季")].into_iter().enumerate() {
        make(&music.join(format!("{album}/{i}.flac")), if i == 0 { 3.0 } else { 9.0 }, 300, &[("title", title), ("album", album), ("artist", "星奈"), ("composer", "岡田透"), ("lyricist", "三咲"), ("track", &(i + 1).to_string())]);
    }
    let Some(r) = Rig::new(&data, None).await else { return };
    assert_eq!(r.post("/api/folders", &json!({"folders": [music]}).to_string()).await.0, 200);
    until("掃描完成", async || r.json("/api/tracks?limit=9").await.as_array().unwrap().len() == 5).await;
    let all = r.json("/api/tracks?limit=9").await;
    let id = |t: &str, a: &str| all.as_array().unwrap().iter().find(|x| x["title"] == t && x["album"] == a).unwrap()["id"].clone();
    let l = r.json(&format!("/api/versions/{}", id("海へ (TV size)", "海へ"))).await;
    // 「四季」收的是同一份錄音，只列同一張專輯的那一首
    assert_eq!(l.as_array().unwrap().iter().map(|x| (&x["id"], &x["is"])).collect::<Vec<_>>(), [(&id("海へ", "海へ"), &json!(["full"])), (&id("海へ (off vocal)", "海へ"), &json!(["inst"]))]);
    assert_eq!((&l[0]["album"], &l[0]["credits"][0]["name"]), (&json!("海へ"), &json!("星奈")));
    assert_eq!(r.json(&format!("/api/versions/{}", id("海へ ～after～", "海へ"))).await, json!([]));
    assert_eq!((r.json("/api/versions/999").await, r.get("/api/versions/x").await.0), (json!([]), 404));
    r.stop().await;
}

/// 進度條的波形：還沒好的說等一下，好了從即時連線通知；整軌裡的每一首只有自己那一段。
#[tokio::test]
async fn wave_is_announced_when_ready() {
    if !common::has_ffmpeg() { return }
    let tmp = tempfile::tempdir().unwrap();
    let (data, music) = (tmp.path().join("資料"), tmp.path().join("音樂"));
    std::fs::create_dir_all(&music).unwrap();
    // 第一首先無聲再有聲，第二首相反
    let ok = std::process::Command::new("ffmpeg").args(["-v", "error", "-y", "-f", "lavfi", "-i", "aevalsrc=between(t\\,5\\,15)*0.5*sin(2*PI*440*t):d=20:s=44100"]).arg(music.join("全.flac")).status().unwrap();
    assert!(ok.success());
    std::fs::write(music.join("全.cue"), "FILE \"全.flac\" WAVE\nTRACK 01 AUDIO\nTITLE \"一\"\nINDEX 01 00:00:00\nTRACK 02 AUDIO\nTITLE \"二\"\nINDEX 01 00:10:00\n").unwrap();
    let Some(r) = Rig::new(&data, None).await else { return };
    let mut ws = r.ws().await;
    assert_eq!(r.post("/api/folders", &json!({"folders": [music]}).to_string()).await.0, 200);
    until("掃描完成", async || r.json("/api/tracks?limit=5").await.as_array().unwrap().len() == 2).await;
    assert_eq!((r.get("/api/wave/999").await.0, r.get("/api/wave/x").await.0), (404, 404));
    for t in r.json("/api/tracks?limit=5").await.as_array().unwrap() {
        let path = format!("/api/wave/{}", t["id"]);
        assert_eq!(r.json(&path).await, json!({"wait": true}));
        timeout(Duration::from_secs(20), async { loop { let m = frame(&mut ws).await; if m["type"] == "wave" && m["id"] == t["id"] { break } } }).await.expect("算好要通知");
        let w = base64::Engine::decode(&base64::engine::general_purpose::STANDARD, r.json(&path).await["wave"].as_str().unwrap()).unwrap();
        let first = t["title"] == "一";
        let (quiet, loud) = if first { (&w[..390], &w[410..]) } else { (&w[410..], &w[..390]) };
        assert!(quiet.iter().all(|x| *x < 3) && loud.iter().all(|x| *x > 200), "{}", t["title"]);
    }
    assert!(data.join("waves.db").exists());
    r.stop().await;
}

/// 整份的回答會留著給下次用：不管哪裡改了，都要和重新算的一樣。
#[tokio::test]
async fn kept_answers_are_never_old() {
    let tmp = tempfile::tempdir().unwrap();
    if !common::has_ffmpeg() {
        return;
    }
    let (root, data) = (tmp.path().join("音樂"), tmp.path().join("資料"));
    std::fs::create_dir_all(&data).unwrap();
    for (i, who) in ["甲", "乙", "丙"].iter().enumerate() {
        make(&root.join(format!("{who}/1.flac")), 0.3, 300 + i as u32 * 50, &[("title", who), ("artist", who), ("album", who), ("genre", "Rock")]);
    }
    let Some(r) = Rig::new(&data, None).await else { return };
    let ready = async |n: usize| until("掃描完", async || { let s = r.json("/api/settings").await; s["tracks"] == n && !r.app.scanning() }).await;
    assert_eq!(r.post("/api/folders", &json!({"folders": [root]}).to_string()).await.0, 200);
    ready(3).await;
    let file = data.join("library.db");
    let check = async |what: &str| {
        // 寫入排在另一個執行緒，掃描後的整理也在背景，所以等到一樣為止
        let fresh = || {
            let db = lib::connect(&file).unwrap();
            let facets = rondo_core::browse::facets(&db).unwrap();
            [json!(rondo_core::browse::home(&db).unwrap()), json!(rondo_core::browse::albums(&db, &facets).unwrap()), json!(rondo_core::browse::people(&db, None).unwrap()), json!(lib::picked_ids(&db, "all", "", "", false).unwrap()),
                rondo_core::stats::full(&db, f64::MIN, f64::MAX, None, &rondo_core::works::all(&db).unwrap()).unwrap(), json!(lib::picked_ids(&db, "all", "", "artist", true).unwrap()), rondo_core::yomi::order(&db).map(|o| json!({"people": o.people, "albums": o.albums})).unwrap()]
                // 也經過一次文字：時間的最後一位小數讀回來時可能差一點
                .map(|v| serde_json::from_str::<Value>(&v.to_string()).unwrap())
        };
        until(what, async || {
            let mut same = true;
            for (u, want) in ["/api/home", "/api/browse/albums", "/api/browse/people", "/api/ids?kind=all", "/api/stats", "/api/ids?kind=all&sort=artist&desc=1", "/api/browse/yomi"].iter().zip(fresh()) {
                let (one, two) = (r.json(u).await, r.json(u).await);
                same &= one == want && two == want;
            }
            same
        }).await;
    };
    check("一開始").await;
    let ids: Vec<i64> = r.json("/api/ids?kind=all").await.as_array().unwrap().iter().map(|x| x.as_i64().unwrap()).collect();
    let path = |i: i64| lib::connect(&file).unwrap().query_row("SELECT path FROM files WHERE id=?", [i], |x| x.get::<_, String>(0)).unwrap();
    for _ in 0..3 {
        lib::connect(&file).unwrap().execute("INSERT INTO plays VALUES(?,?)", rusqlite::params![path(ids[1]), lib::now()]).unwrap();
        check("播放紀錄").await;
        assert_eq!(r.json("/api/home").await["resume"].as_array().unwrap().len(), 1);
    }
    // 和這些回答有關的，與無關的寫入
    for on in [true, false] {
        assert_eq!(r.post("/api/do/like", &json!({"id": ids[1], "on": on}).to_string()).await.0, 200);
        check("最愛").await;
        assert_eq!(r.json("/api/stats").await["tracks"][0]["liked"], i32::from(on));
    }
    lib::kv_set(&lib::connect(&file).unwrap(), "別的", &json!(1)).unwrap();
    check("無關的寫入").await;
    for sql in ["INSERT INTO pl_heard(batch,path,n) SELECT 1,path,70 FROM files", "UPDATE pl_heard SET gone=1", "UPDATE pl_heard SET gone=NULL WHERE id=1", "DELETE FROM pl_heard", "UPDATE plays SET at=at-1 WHERE rowid=1", "DELETE FROM plays WHERE rowid=1"] {
        lib::connect(&file).unwrap().execute(sql, []).unwrap();
        check(sql).await;
    }
    let art = |cover: &str| lib::connect(&file).unwrap().execute("INSERT OR REPLACE INTO x_art SELECT key,? FROM albums", [cover]).unwrap();
    for cover in ["0123456789abcdef0123", "3210fedcba9876543210"] {
        art(cover);
        check("線上的封面").await;
        assert!(r.json("/api/browse/albums").await.to_string().contains(cover));
    }
    let kind = async |set: Value| assert_eq!(r.post("/api/edit", &json!({"kind": "track", "ids": [ids[0]], "set": set}).to_string()).await.0, 200);
    kind(json!({"title": "戊"})).await;
    check("改歌名").await;
    kind(json!({"genre": "Jazz"})).await;
    check("改曲風").await;
    kind(json!({"album": "丁"})).await;
    check("改專輯").await;
    let key = lib::connect(&file).unwrap().query_row("SELECT key FROM people WHERE name='甲'", [], |x| x.get::<_, String>(0)).unwrap();
    rusqlite::Connection::open(data.join("external.db")).unwrap().execute("INSERT OR REPLACE INTO x_item(kind,key,state,data) VALUES('wiki',?,'ok','{\"photo\":{\"cover\":\"0123456789abcdef0123\"}}')", [&key]).unwrap();
    check("人物照片").await;
    assert!(r.json("/api/browse/people").await.to_string().contains("0123456789abcdef0123"));
    make(&root.join("己/1.flac"), 0.3, 500, &[("title", "己"), ("artist", "己"), ("album", "己")]);
    assert_eq!(r.post("/api/scan", "{}").await.0, 200);
    ready(4).await;
    check("新的檔案").await;
    std::fs::remove_file(root.join("乙/1.flac")).unwrap();
    assert_eq!(r.post("/api/scan", "{}").await.0, 200);
    ready(3).await;
    check("拿掉檔案").await;
    r.stop().await;
}

/// 網路硬碟的同一個資料夾用磁碟機代號與 `\\主機` 各加一次，每首歌會變成兩首。
#[cfg(unix)]
#[tokio::test]
async fn one_place_is_one_folder() {
    let tmp = tempfile::tempdir().unwrap();
    let (data, root, other) = (tmp.path().join("資料"), tmp.path().join("nas/音樂"), tmp.path().join("z"));
    std::fs::create_dir_all(&data).unwrap();
    wav(&root.join("a.wav"), 0.2, 1, &[("title", "歌")]);
    std::os::unix::fs::symlink(&root, &other).unwrap();
    let Some(r) = Rig::new(&data, None).await else { return };
    let set = async |l: Value| r.post("/api/folders", &json!({"folders": l}).to_string()).await;
    let idle = async || until("掃描完", async || r.app.scan_state()["running"] == false).await;
    assert_eq!(set(json!([root])).await.0, 200);
    idle().await;
    assert_eq!(set(json!([root, other])).await, (400, json!({"error": format!("和已經加入的資料夾是同一個地方：{}", root.display())})));
    assert_eq!(r.json("/api/settings").await["tracks"], 1);
    // 不在的資料夾還在清單裡時，改別的不受影響
    std::fs::rename(&root, tmp.path().join("斷線")).unwrap();
    let local = tmp.path().join("本機");
    std::fs::create_dir(&local).unwrap();
    assert_eq!(set(json!([root, local])).await.0, 200);
    idle().await;
    assert_eq!(r.json("/api/settings").await["tracks"], 1);
    r.stop().await;
}

/// 網路硬碟的磁碟還沒掛好時，資料夾打得開但是空的。東西回來之後，不能一直說「不見的檔案」。
#[tokio::test]
async fn songs_that_come_back_are_not_missing() {
    let tmp = tempfile::tempdir().unwrap();
    let (data, root, away) = (tmp.path().join("資料"), tmp.path().join("音樂"), tmp.path().join("還沒掛好"));
    std::fs::create_dir_all(&data).unwrap();
    for i in 1..=3u8 {
        wav(&root.join(format!("專輯/{i}.wav")), 0.2, i, &[("title", &format!("歌{i}"))]);
    }
    let Some(r) = Rig::new(&data, None).await else { return };
    let held = async |n: u64| r.json("/api/library").await["held"] == n;
    assert_eq!(r.post("/api/folders", &json!({"folders": [root]}).to_string()).await.0, 200);
    until("掃描完", async || r.app.scan_state()["running"] == false).await;
    std::fs::rename(root.join("專輯"), &away).unwrap();
    until("先留著", async || held(3).await).await;
    assert_eq!(r.json("/api/settings").await["tracks"], 3);
    std::fs::rename(&away, root.join("專輯")).unwrap();
    until("回來了", async || held(0).await).await;
    assert_eq!(r.json("/api/settings").await["tracks"], 3);
    r.stop().await;
}

/// 讀音要一個檔案一個檔案補讀，五萬首要好一陣子：讀到哪裡，照讀音排就用到哪裡，不能停在一開始的樣子。
#[cfg(unix)]
#[tokio::test]
async fn readings_show_up_while_the_rest_is_being_read() {
    let tmp = tempfile::tempdir().unwrap();
    let (root, data) = (tmp.path().join("音樂"), tmp.path().join("資料"));
    std::fs::create_dir_all(data.join("covers")).unwrap();
    let name = |i: usize| root.join(format!("{i:03}.wav"));
    for i in 0..210 {
        wav(&name(i), 0.1, i as u8, &[("title", &format!("曲{i}")), ("artist", "水樹奈奈"), ("artist_sort", "みずきなな"), ("album", "盤"), ("track", &(i + 1).to_string())]);
    }
    let file = data.join("library.db");
    lib::scan(&file, &data.join("covers"), &[root.to_str().unwrap().into()], &|_, _, _| (), None).unwrap();
    // 剛開啟時就不必重新整理人名，那也會讓留著的回答作廢
    lib::refresh(&mut lib::connect(&file).unwrap(), &[root.to_str().unwrap().into()]).unwrap();
    // 第二批裡有一個檔案一直讀不完，像很慢的硬碟
    let (last, slow) = lib::connect(&file).unwrap().query_row("SELECT id,path FROM files ORDER BY id DESC LIMIT 1", [], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?))).unwrap();
    std::fs::remove_file(&slow).unwrap();
    assert!(std::process::Command::new("mkfifo").arg(&slow).status().unwrap().success());
    let Some(r) = Rig::new(&data, None).await else { return };
    assert_eq!(r.json("/api/browse/yomi").await["people"], json!({}));
    until("讀完第一批", async || lib::connect(&file).unwrap().query_row("SELECT COUNT(*) FROM yomi", [], |r| r.get::<_, i64>(0)).unwrap() >= 200).await;
    let people = r.json("/api/browse/yomi").await["people"].clone();
    drop(std::fs::OpenOptions::new().write(true).open(&slow).unwrap());
    assert!(last >= 210 && people.as_object().unwrap().values().any(|x| x == "みずきなな"), "{people}");
    r.stop().await;
}
