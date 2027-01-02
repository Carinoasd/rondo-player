//! TAK 整軌從中間開始，不必從頭讀：每個位置逐取樣相同，拉進度、換歌、手機、量音量都用得到，打不開時自己退回原檔。
//!
//! 檔案是把很小的樣本打散接成的（`common/tak.rs`），五千秒、17 MB，倉庫裡不放大檔。
mod common;
#[cfg(target_os = "linux")]
#[path = "common/heard.rs"]
mod heard;
#[path = "common/tak.rs"]
mod tak;
use rondo_core::leap::{self, Leap};
use rondo_core::player::safe_open;
use std::fs;
use std::path::Path;
use std::process::{Command, Stdio};

/// 替身檔放哪裡是整個程式共用的，一次只能測一個。
static ONE: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

const PLAIN: [&str; 6] = ["--no-config", "--no-video", "--no-terminal", "--ytdl=no", "--load-scripts=no", "--ao-pcm-waveheader=no"];

pub fn pcm(b: &[u8]) -> Vec<i16> {
    b.as_chunks::<2>().0.iter().map(|x| i16::from_le_bytes([x[0], x[1]])).collect()
}

fn play(mpv: &Path, song: &str, out: &Path, more: &[String]) -> Vec<i16> {
    let mut c = Command::new(mpv);
    if cfg!(windows) {
        c.arg("--media-controls=no");
    }
    let ok = c.args(PLAIN).args(["--ao=pcm", "--cache=no", "--audio-format=s16", &format!("--ao-pcm-file={}", out.display())]).args(more).args(safe_open("mka")).args(["--", song]).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).status().unwrap().success();
    let b = fs::read(out).unwrap_or_default();
    let _ = fs::remove_file(out);
    if ok { pcm(&b) } else { Vec::new() }
}

/// 每個位置都和從頭解的逐取樣相同，也就是和自己算的一樣；奇怪的檔名、前後的標籤都不影響。
#[test]
fn every_place_sounds_the_same() {
    let Some(mpv) = common::mpv() else { return };
    let _one = ONE.blocking_lock();
    const N: usize = 20_000;
    let dir = tempfile::Builder::new().prefix("快 跳 [100%] & ＡＢＣ’s, (初回)，#1;=").tempdir().unwrap();
    leap::home(dir.path());
    let ((data, at), want, out) = (tak::long(N), tak::sound(N), dir.path().join("o.pcm"));
    assert!(data.len() > 16 << 20);
    let id3 = common::id3(3, &[("title", "前面".into())]);
    let tail = [common::ape(&[("Title", "歌名".as_bytes())]), common::id3v1([b"a", b"b", b"c"])].concat();
    for (name, before, after) in [("ガラスの靴 1.tak", &[][..], &[][..]), ("a'b,c%20d.tak", &id3, &tail)] {
        let f = dir.path().join(name);
        fs::write(&f, [before, &data, after].concat()).unwrap();
        // 太前面的不必
        assert!(Leap::new(&f, 100.0).is_none());
        // 正中間、剛好在帶規格的那一格、它的前後一個取樣、最後一格
        for first in [20_001_234, 24_000_000, 24_000_000 - 1, 24_000_000 + 1, 30_000_000, 40_000_000 - 2500, 40_000_000 - 1999, 40_000_000 - 20] {
            let secs = (first as f64 + 0.5) / 8000.0;
            let l = Leap::new(&f, secs).unwrap();
            assert!(l.since < secs && secs - l.since < 4.5, "{first} {}", l.since);
            let got = play(&mpv, l.url(), &out, &[format!("--start={secs:.9}")]);
            assert!(got == want[first..], "{name} 從第 {first} 個取樣：{} 與 {}", got.len(), want.len() - first);
        }
        // 有結尾的，和往前往後再拉
        let l = Leap::new(&f, 2500.0).unwrap();
        assert!(play(&mpv, l.url(), &out, &["--start=2500.0000625".into(), "--end=2503".into()]) == want[20_000_000..20_024_000]);
    }
    assert_eq!(fs::read_dir(dir.path().join("leap")).unwrap().count(), 0, "用完就刪");
    // 少了後半、中間壞掉：聽到的不能是別的地方的
    let f = dir.path().join("壞.tak");
    fs::write(&f, &data[..at[15_000] + 100]).unwrap();
    if let Some(l) = Leap::new(&f, 3000.0) {
        assert!(play(&mpv, l.url(), &out, &["--start=3000.0000625".into(), "--end=3010".into()]) == want[24_000_000..24_080_000]);
    }
    let mut bad = data.clone();
    bad[at[14_500]..at[14_750]].fill(7);
    fs::write(&f, &bad).unwrap();
    for secs in [3500.0, 3700.0, 4100.0] {
        let l = Leap::new(&f, secs + 0.0000625).unwrap();
        let first = secs as usize * 8000;
        assert!(play(&mpv, l.url(), &out, &[format!("--start={:.7}", secs + 0.0000625), format!("--end={}", secs + 5.0)]).starts_with(&want[first..first + 30_000]), "{secs}");
    }
}

#[cfg(target_os = "linux")]
mod whole {
    use super::*;
    use rondo_core::library as lib;
    use rondo_core::loudness::{measure, Pace};
    use rondo_core::server::{App, Config};
    use serde_json::{json, Value};
    use std::collections::HashMap;
    use std::os::unix::fs::PermissionsExt;
    use std::path::PathBuf;
    use std::sync::Arc;
    use std::time::{Duration, Instant};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::time::sleep;

    const N: usize = 20_000;

    /// 不收我們組的網址的播放核心：替身一定打不開。
    fn refusing(dir: &Path, mpv: &Path) -> PathBuf {
        let exe = dir.join("no.sh");
        fs::write(&exe, format!("#!/bin/sh\nexec '{}' --stream-lavf-o=protocol_whitelist=[file] \"$@\"\n", mpv.display())).unwrap();
        fs::set_permissions(&exe, fs::Permissions::from_mode(0o755)).unwrap();
        exe
    }

    async fn send(port: u16, method: &str, path: &str, extra: &str, body: &str) -> (u16, String, Vec<u8>) {
        let mut s = tokio::net::TcpStream::connect(("127.0.0.1", port)).await.unwrap();
        s.write_all(format!("{method} {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nContent-Type: application/json\r\n{extra}Content-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).as_bytes()).await.unwrap();
        let mut all = Vec::new();
        s.read_to_end(&mut all).await.unwrap();
        let cut = all.windows(4).position(|w| w == b"\r\n\r\n").unwrap();
        let head = String::from_utf8_lossy(&all[..cut]).into_owned();
        (head[9..12].parse().unwrap(), head, all[cut + 4..].to_vec())
    }

    async fn until(what: &str, f: impl AsyncFn() -> bool) {
        let end = Instant::now() + Duration::from_secs(30);
        while !f().await {
            assert!(Instant::now() < end, "等不到「{what}」");
            sleep(Duration::from_millis(5)).await;
        }
    }

    struct Rig {
        app: Arc<App>,
        port: u16,
        ids: HashMap<String, i64>,
        dir: PathBuf,
    }

    impl Rig {
        async fn new(dir: &Path, mpv: PathBuf) -> Self {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let port = listener.local_addr().unwrap().port();
            let app = App::start(Config { data: dir.join("資料"), mpv, null_audio: true, idle_exit: None, web: Arc::new(rondo_core::ext::net::Nowhere), remote_port: 0 }, port).await.unwrap();
            let me = app.clone();
            tokio::spawn(async move { me.run(listener).await });
            assert_eq!(send(port, "POST", "/api/folders", "", &json!({"folders": [dir.join("音樂")]}).to_string()).await.0, 200);
            until("掃描完", async || app.scan_state()["result"].is_object() && app.scan_state()["running"] == false).await;
            let db = lib::connect(&dir.join("資料/library.db")).unwrap();
            let ids = db.prepare("SELECT title,id FROM tracks").unwrap().query_map([], |r| Ok((r.get(0)?, r.get(1)?))).unwrap().map(Result::unwrap).collect();
            Self { app, port, ids, dir: dir.into() }
        }

        fn state(&self) -> Value {
            self.app.player.state()
        }

        async fn play(&self, titles: &[&str]) {
            self.app.player.play(titles.iter().map(|t| self.ids[*t]).collect(), 0, false).await.unwrap();
        }

        /// 播到第 `at` 秒之後。
        async fn past(&self, at: f64) {
            until(&format!("播過 {at}"), async || self.state()["pos"].as_f64().is_some_and(|p| p > at && p < at + 5.0) && self.state()["playing"] == true).await;
        }

        async fn over(&self) {
            until("播完", async || self.state()["idle"] == true).await;
        }

        fn left(&self) -> usize {
            fs::read_dir(self.dir.join("資料/leap")).map_or(0, |d| d.count())
        }
    }

    /// 一張整軌：三首短的在很後面，最後一首在結尾；另外一個整首的。
    fn album(dir: &Path) -> Vec<i16> {
        let (data, _) = tak::long(N);
        for d in ["整軌", "整首"] {
            fs::create_dir_all(dir.join("音樂").join(d)).unwrap();
            fs::write(dir.join("音樂").join(d).join("全.tak"), &data).unwrap();
        }
        let songs: String = [("一", "00:00"), ("二", "41:40"), ("三", "41:43"), ("四", "41:46"), ("五", "83:16")].iter().enumerate().map(|(i, (t, at))| format!("TRACK {:02} AUDIO\nTITLE \"{t}\"\nINDEX 01 {at}:00\n", i + 1)).collect();
        fs::write(dir.join("音樂/整軌/全.cue"), format!("TITLE \"整軌\"\nFILE \"全.tak\" WAVE\n{songs}")).unwrap();
        tak::sound(N)
    }

    /// 單聲道換成立體聲時，mpv 會小聲一點；換回原來的數字。
    fn real(x: f64) -> i16 {
        (x / 0.5f64.sqrt()).round() as i16
    }

    async fn heard(tap: &heard::Tap) -> Vec<i16> {
        tap.all().await.into_iter().map(|x| real(x * 32768.0)).collect()
    }

    fn at(want: &[i16], from: usize, to: usize) -> &[i16] {
        &want[from * 8000..to * 8000]
    }

    /// 前後差一個取樣以內。
    fn same(got: &[i16], want: &[i16]) -> bool {
        got == want || got.len() + 1 >= want.len() && want.len() + 1 >= got.len() && (got.ends_with(&want[1..]) || got.starts_with(&want[..want.len() - 1]) || want.ends_with(got) || want.starts_with(got) || got.len() == want.len() && (got[1..] == want[..want.len() - 1] || got[..got.len() - 1] == want[1..]))
    }

    /// 整軌的每一首、接著播、預載、往前往後拉、暫停中拉；打不開替身時一首也不會少。
    #[tokio::test]
    async fn an_album_plays_from_anywhere() {
        let Some(mpv) = common::mpv().filter(|m| heard::able(m)) else { return };
        let _one = ONE.lock().await;
        for fails in [false, true] {
            let tmp = tempfile::Builder::new().prefix("快 跳").tempdir().unwrap();
            let want = album(tmp.path());
            let (tap, exe) = heard::Tap::new(tmp.path(), &mpv, 8000);
            let r = Rig::new(tmp.path(), if fails { refusing(tmp.path(), &exe) } else { exe }).await;
            let before = Leap::made();
            // 兩首接著：同一個檔案播下去，中間不重新載入
            r.play(&["二", "三"]).await;
            r.over().await;
            let got = heard(&tap).await;
            assert!(same(&got, at(&want, 2500, 2506)), "接著播 {fails}");
            assert!(Leap::made() > before);
            // 一直重新安排下一首：前一個替身用不到了，不能越積越多（背景量音量的也算在裡面）。
            // 也不能看起來像一首歌，音樂資料夾可能包含這裡
            r.play(&["二", "四", "三"]).await;
            for i in 0..8 {
                r.app.player.set_repeat(["one", "off"][i % 2]).await.unwrap();
            }
            assert!(r.left() < 6, "{} 個", r.left());
            assert!(fs::read_dir(r.dir.join("資料/leap")).unwrap().all(|f| !rondo_core::tags::is_audio(f.unwrap().file_name().to_str().unwrap())));
            r.app.player.clear().await.unwrap();
            heard(&tap).await;
            // 整首：很遠的、往前的、附近的、最前面的
            r.play(&["全"]).await;
            r.past(0.3).await;
            for to in [3000.0, 2000.0, 2010.0, 10.0, 12.0, 4500.0] {
                r.app.player.seek(to).await.unwrap();
                r.past(to + 0.4).await;
                assert_eq!(r.state()["index"], 0);
            }
            // 暫停中拉：不出聲，按了才從那裡開始
            r.app.player.toggle().await.unwrap();
            r.app.player.seek(1500.0).await.unwrap();
            sleep(Duration::from_millis(700)).await;
            assert_eq!((&r.state()["playing"], r.state()["pos"].as_f64().unwrap().round()), (&json!(false), 1500.0));
            r.app.player.toggle().await.unwrap();
            r.past(1500.4).await;
            r.app.player.seek(4997.0).await.unwrap();
            r.over().await;
            let got = heard(&tap).await;
            let mut from = 0;
            for to in [0, 3000, 2000, 2010, 10, 12, 4500, 1500] {
                // 開頭差一個取樣以內
                let part = &want[to * 8000 + 1..to * 8000 + 2400];
                let i = got[from..].windows(part.len()).position(|w| w == part).unwrap_or_else(|| panic!("{fails}：沒有聽到第 {to} 秒"));
                from += i + part.len();
            }
            assert!(got[from..].ends_with(&at(&want, 4997, 5000)[1..]), "{fails}：最後一段");
            // 換了好幾次替身，還是只算聽一次
            until("記下播放", async || {
                let db = lib::connect(&r.dir.join("資料/library.db")).unwrap();
                db.query_row("SELECT plays FROM tracks t JOIN (SELECT ? AS id) x USING(id)", [r.ids["全"]], |x| x.get::<_, i64>(0)).unwrap_or(1) == 1
            }).await;
            r.play(&["全"]).await;
            r.past(0.2).await;
            until("用完就刪", async || r.left() == 0).await;
            r.app.quit();
        }
    }

    /// 手機拿到的每一首、量音量：和從頭讀的一樣；播放核心不收替身時也一樣。
    #[tokio::test]
    async fn the_phone_and_loudness_too() {
        let Some(mpv) = common::mpv() else { return };
        let _one = ONE.lock().await;
        let mut all = Vec::new();
        for fails in [false, true] {
            let tmp = tempfile::tempdir().unwrap();
            let want = album(tmp.path());
            let exe = if fails { refusing(tmp.path(), &mpv) } else { mpv.clone() };
            let r = Rig::new(tmp.path(), exe.clone()).await;
            assert_eq!(send(r.port, "POST", "/api/remote", "", r#"{"on":true}"#).await.0, 200);
            let about: Value = serde_json::from_slice(&send(r.port, "GET", "/api/remote", "", "").await.2).unwrap();
            let port = about["port"].as_u64().unwrap() as u16;
            let code: Value = serde_json::from_slice(&send(r.port, "POST", "/api/remote/invite", "", "{}").await.2).unwrap();
            let paired = send(port, "POST", "/pair", "", &json!({"code": code["code"]}).to_string()).await.1;
            let cookie = paired.lines().find_map(|l| l.split_once(": ").filter(|x| x.0.eq_ignore_ascii_case("set-cookie"))).unwrap().1.split(';').next().unwrap().to_string();
            let about: Value = serde_json::from_slice(&send(r.port, "GET", "/api/remote", "", "").await.2).unwrap();
            assert_eq!(send(r.port, "POST", "/api/remote/allow", "", &json!({"id": about["phones"][0]["id"], "play": true}).to_string()).await.0, 200);
            let before = Leap::made();
            for (title, from, to, range) in [("二", 2500, 2503, 0), ("五", 4996, 5000, 0), ("四", 2506, 2507, 0), ("四", 4000, 4001, 1494)] {
                let v: Value = serde_json::from_slice(&send(port, "POST", "/api/stream", &format!("Cookie: {cookie}\r\n"), &json!({"id": r.ids[title]}).to_string()).await.2).unwrap();
                let a = 44 + range * 8000 * 6;
                let (code, _, b) = send(port, "GET", v["url"].as_str().unwrap(), &format!("Range: bytes={a}-{}\r\n", a + (to - from) * 8000 * 6 - 1), "").await;
                assert_eq!(code, 206);
                let got: Vec<i16> = b.as_chunks::<6>().0.iter().map(|x| real(f64::from(i32::from_le_bytes([0, x[0], x[1], x[2]])) / 65536.0)).collect();
                let want = &want[from * 8000..to * 8000];
                assert!(got.len() == want.len() && (got == want || got[1..] == want[..want.len() - 1]), "{fails} {title} {range}");
            }
            assert!(Leap::made() > before);
            // 隔著的下一首先載入好，自己接過去
            r.play(&["二", "五"]).await;
            r.past(1.0).await;
            until("換到第五首", async || r.state()["index"] == 1 && r.state()["pos"].as_f64() > Some(0.3)).await;
            r.over().await;
            assert!(r.state()["error"].is_null(), "{fails}");
            let f = tmp.path().join("音樂/整軌/全.tak");
            let m = measure(&exe, &f, 5000.0, Some((4996.0, None)), &|| Pace::Go(1e12)).await.unwrap();
            assert!(m.peak > 1e-5, "{}", m.peak);
            all.push(m);
            until("用完就刪", async || r.left() == 0).await;
            r.app.quit();
        }
        assert!(all[0] == all[1]);
    }
}
