//! 後來加的六種格式：TAK、TTA、WMA、Musepack、AAC（ADTS）、MKA。從掃描、播放、拉進度、CUE、手機、音量到訊號路徑走一遍。
//!
//! 聲音都是自己產生的。TAK 與 Musepack 沒有編碼器可用，放的是編好的（`fixtures/*.b64`）：
//! TAK 是下面 `noise` 的八千赫單聲道，Musepack 是一直往上的音，兩個都是六秒。
mod common;
#[cfg(target_os = "linux")]
#[path = "common/heard.rs"]
mod heard;
#[path = "common/tak.rs"]
mod tak;
use rondo_core::library as lib;
use rondo_core::loudness::{measure, Pace};
use rondo_core::player::safe_open;
use rondo_core::server::{App, Config};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::task::JoinHandle;
use tokio::time::{sleep, timeout};
use tak::{noise, stored};

const LOCKED: &str = "有版權保護，不能播放";

fn wav(rate: u32, channels: u16, data: &[i16]) -> Vec<u8> {
    let data: Vec<u8> = data.iter().flat_map(|v| v.to_le_bytes()).collect();
    let (n, step) = (data.len() as u32, u32::from(channels) * 2);
    [&b"RIFF"[..], &(n + 36).to_le_bytes(), b"WAVEfmt \x10\0\0\0\x01\0", &channels.to_le_bytes(), &rate.to_le_bytes(), &(rate * step).to_le_bytes(), &(step as u16).to_le_bytes(), b"\x10\0data", &n.to_le_bytes(), &data].concat()
}

/// 六秒的 CD 音質；`loud` 是最大的振幅。
fn cd(loud: i64) -> Vec<u8> {
    wav(44100, 2, &noise(44100 * 12).map(|v| (v % (loud * 2 + 1) - loud) as i16).collect::<Vec<_>>())
}

fn ffmpeg(args: &[&str], to: &Path) {
    fs::create_dir_all(to.parent().unwrap()).unwrap();
    assert!(Command::new("ffmpeg").args(["-v", "error", "-y"]).args(args).arg(to).stdin(Stdio::null()).status().unwrap().success(), "{}", to.display());
}

/// 每一種各一個，都是六秒。
fn song(kind: &str, to: &Path) {
    fs::create_dir_all(to.parent().unwrap()).unwrap();
    let args: &[&str] = match kind {
        "tak" => return fs::write(to, stored(include_str!("fixtures/noise.tak.b64"))).unwrap(),
        "mpc" => return fs::write(to, stored(include_str!("fixtures/sweep.mpc.b64"))).unwrap(),
        "tta" => &["-c:a", "tta"],
        "wma" => &["-c:a", "wmav2", "-b:a", "192k"],
        // 雜訊會被 AAC 換成別的雜訊，要用聽得出高低的
        "aac" => return ffmpeg(&["-f", "lavfi", "-i", "aevalsrc=0.4*sin(2*PI*(300+300*t)*t):s=44100:d=6", "-ac", "2", "-c:a", "aac", "-b:a", "192k", "-f", "adts"], to),
        "mka" => &["-c:a", "flac"],
        _ => panic!("{kind}"),
    };
    let src = to.with_extension("tmp.wav");
    fs::write(&src, cd(9000)).unwrap();
    ffmpeg(&[&["-i", src.to_str().unwrap()], args].concat(), to);
    fs::remove_file(src).unwrap();
}

/// 整軌分成三首，每首兩秒。
fn sheet(file: &str, names: [&str; 3]) -> String {
    let songs: String = names.iter().enumerate().map(|(i, n)| format!("TRACK {:02} AUDIO\nTITLE \"{n}\"\nINDEX 01 00:{:02}:00\n", i + 1, i * 2)).collect();
    format!("PERFORMER \"歌手\"\nTITLE \"整軌\"\nFILE \"{file}\" WAVE\n{songs}")
}

/// 假裝有版權鎖：打開聲音那一條的加密旗標，內容不動。照樣交給 mpv 的話，會放出聲音。
fn lock(path: &Path) {
    let mut b = fs::read(path).unwrap();
    let at = b.windows(16).position(|w| w == b"\x91\x07\xdc\xb7\xb7\xa9\xcf\x11\x8e\xe6\x00\xc0\x0c\x20\x53\x65").unwrap();
    b[at + 73] |= 0x80;
    fs::write(path, b).unwrap();
}

const PLAIN: [&str; 6] = ["--no-config", "--no-video", "--no-terminal", "--ytdl=no", "--load-scripts=no", "--ao-pcm-waveheader=no"];

/// 整個檔案解出來的聲音。`form` 是取樣格式。
fn decode(mpv: &Path, file: &Path, form: &[&str]) -> Vec<u8> {
    let out = file.with_extension("pcm");
    let mut c = Command::new(mpv);
    if cfg!(windows) {
        c.arg("--media-controls=no");
    }
    assert!(c.args(PLAIN).args(["--ao=pcm", &format!("--ao-pcm-file={}", out.display())]).args(form).args(safe_open("mka")).arg("--").arg(file).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).status().unwrap().success(), "{}", file.display());
    let b = fs::read(&out).unwrap();
    fs::remove_file(out).unwrap();
    b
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
}

async fn send(port: u16, method: &str, path: &str, extra: &str, body: &str) -> Reply {
    let mut s = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
    s.write_all(format!("{method} {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nContent-Type: application/json\r\n{extra}Content-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).as_bytes()).await.unwrap();
    let mut all = Vec::new();
    let _ = timeout(Duration::from_secs(60), s.read_to_end(&mut all)).await.unwrap();
    let cut = all.windows(4).position(|w| w == b"\r\n\r\n").expect("沒有回覆");
    let head = String::from_utf8_lossy(&all[..cut]).into_owned();
    Reply { code: head[9..12].parse().unwrap(), head, body: all[cut + 4..].to_vec() }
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
    task: JoinHandle<Result<(), String>>,
    ids: HashMap<String, i64>,
    dir: tempfile::TempDir,
}

impl Rig {
    async fn new(mpv: PathBuf, dir: tempfile::TempDir) -> Self {
        let (data, music) = (dir.path().join("資料"), dir.path().join("音樂"));
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let app = App::start(Config { data, mpv, null_audio: true, idle_exit: None, web: Arc::new(rondo_core::ext::net::Nowhere), remote_port: 0 }, port).await.unwrap();
        let me = app.clone();
        let task = tokio::spawn(async move { me.run(listener).await });
        let mut r = Self { app, port, task, ids: HashMap::new(), dir };
        assert_eq!(r.post("/api/folders", json!({"folders": [music]})).await.code, 200);
        until("掃描完", async || r.app.scan_state()["result"].is_object() && r.app.scan_state()["running"] == false).await;
        r.ids = r.songs().into_iter().map(|(t, id, ..)| (t, id)).collect();
        r
    }

    /// 歌名、編號、長度、取樣率、位元數
    fn songs(&self) -> Vec<(String, i64, f64, i64, i64)> {
        let db = lib::connect(&self.dir.path().join("資料/library.db")).unwrap();
        let mut q = db.prepare("SELECT title,id,ifnull(dur,0),ifnull(rate,0),ifnull(bits,0) FROM tracks ORDER BY title").unwrap();
        q.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?))).unwrap().map(Result::unwrap).collect()
    }

    async fn post(&self, path: &str, b: Value) -> Reply {
        send(self.port, "POST", path, "", &b.to_string()).await
    }

    fn state(&self) -> Value {
        self.app.player.state()
    }

    async fn stop(self) {
        self.app.quit();
        self.task.await.unwrap().unwrap();
    }
}

fn folder() -> tempfile::TempDir {
    let d = tempfile::Builder::new().prefix("新 格式").tempdir().unwrap();
    fs::create_dir(d.path().join("音樂")).unwrap();
    d
}

const KINDS: [&str; 6] = ["tak", "tta", "wma", "mpc", "aac", "mka"];

// ---------- 掃描與規格 ----------

#[tokio::test]
async fn every_kind_is_scanned_and_named() {
    let Some(mpv) = common::mpv() else { return };
    let dir = folder();
    for k in KINDS {
        song(k, &dir.path().join(format!("音樂/{k}/{k} 歌.{k}")));
    }
    let r = Rig::new(mpv.clone(), dir).await;
    let songs = r.songs();
    assert_eq!(songs.len(), 6, "{songs:?}");
    // 有損的長度可能多出編碼器補的一小段
    let want = [("aac", 44100, 0, "aac", false), ("mka", 44100, 16, "flac", true), ("mpc", 44100, 0, "musepack", false), ("tak", 8000, 16, "tak", true), ("tta", 44100, 16, "tta", true), ("wma", 44100, 0, "wma", false)];
    for (s, (kind, rate, bits, codec, lossless)) in songs.iter().zip(want) {
        assert_eq!((s.0.as_str(), s.3, s.4), (format!("{kind} 歌").as_str(), rate, bits));
        assert!((s.2 - 6.0).abs() < 0.12, "{s:?}");
        r.app.player.play(vec![s.1], 0, false).await.unwrap();
        until(kind, async || r.state()["pos"].as_f64() > Some(0.05) && r.state()["out"]["track"]["codec"].is_string() && !r.state()["out"]["out"].is_null()).await;
        // 進度條的長度：mpv 猜的 .aac、少一格的 Musepack 不能用
        assert!((r.state()["dur"].as_f64().unwrap() - s.2).abs() < 0.02, "{s:?} {}", r.state());
        let v = rondo_core::signal::path(&r.state(), Some(s.4), &Value::Null);
        assert_eq!((v["steps"][0]["codec"].as_str(), v["why"].as_array().unwrap().contains(&json!("lossy"))), (Some(codec), !lossless), "{v}");
        assert_eq!(v["steps"][0]["bits"].as_i64(), Some(bits).filter(|b| *b > 0), "{v}");
    }
    // 無損的和原來的聲音一個取樣都不差
    let own = |n: &str| r.dir.path().join(format!("音樂/{n}/{n} 歌.{n}"));
    let s16 = ["--audio-format=s16"];
    assert!(decode(&mpv, &own("tak"), &s16) == wav(8000, 1, &noise(48000).map(|v| (v % 7 - 3) as i16).collect::<Vec<_>>())[44..]);
    for k in ["tta", "mka"] {
        assert!(decode(&mpv, &own(k), &s16) == cd(9000)[44..], "{k}");
    }
    r.stop().await;
}

/// mpv 說的長度錯得離譜時，照我們數出來的；沒寫長度的 MKA 也是，不會邊播邊長。
#[tokio::test]
async fn length_does_not_come_from_a_guess() {
    let Some(mpv) = common::mpv() else { return };
    let dir = folder();
    let music = dir.path().join("音樂");
    // 前半無聲、後半很吵：開頭的位元率很低
    ffmpeg(&["-f", "lavfi", "-i", "aevalsrc='gt(t,10)*(random(0)-0.5)':s=44100:d=20", "-c:a", "aac", "-b:a", "128k", "-f", "adts"], &music.join("a/變.aac"));
    ffmpeg(&["-f", "lavfi", "-i", "sine=440:d=20", "-c:a", "flac", "-live", "1"], &music.join("b/沒寫.mka"));
    let r = Rig::new(mpv, dir).await;
    for t in ["變", "沒寫"] {
        r.app.player.play(vec![r.ids[t]], 0, false).await.unwrap();
        until(t, async || r.state()["pos"].as_f64() > Some(0.2)).await;
        assert!((r.state()["dur"].as_f64().unwrap() - 20.0).abs() < 0.1, "{t} {}", r.state()["dur"]);
    }
    r.stop().await;
}

/// 內嵌的 CUE：檔案裡寫的分成歌，每一首從自己的地方開始。
#[tokio::test]
async fn sheets_inside_the_file() {
    let Some(mpv) = common::mpv() else { return };
    let dir = folder();
    let cue = |k: &str| sheet("x", [&format!("{k} 一"), &format!("{k} 二"), &format!("{k} 三")]).replace(":02:00", ":00:00").replace("01 00:04", "01 05:00").replace("TRACK 02 AUDIO", "TRACK 02 AUDIO\nINDEX 00 01:00:00").replace("\nINDEX 01 00:00:00\nTRACK 03", "\nINDEX 01 02:00:00\nTRACK 03");
    let quiet = ["-f", "lavfi", "-i", "anullsrc=r=8000:cl=mono:d=660"];
    let at = |k: &str| dir.path().join(format!("音樂/{k}/長.{k}"));
    ffmpeg(&[&quiet[..], &["-c:a", "flac", "-metadata", &format!("CUESHEET={}", cue("mka"))]].concat(), &at("mka"));
    ffmpeg(&[&quiet[..], &["-c:a", "wmav2", "-ar", "44100", "-metadata", &format!("CUESHEET={}", cue("wma"))]].concat(), &at("wma"));
    ffmpeg(&[&quiet[..], &["-c:a", "tta"]].concat(), &at("tta"));
    let b = [fs::read(at("tta")).unwrap(), common::ape(&[("Cuesheet", cue("tta").as_bytes())])].concat();
    fs::write(at("tta"), b).unwrap();
    let r = Rig::new(mpv, dir).await;
    until("分好", async || r.songs().len() == 9).await;
    for (t, id, dur, ..) in r.songs() {
        let want = if t.ends_with('一') { 120.0 } else if t.ends_with('二') { 180.0 } else { 360.0 };
        assert!((dur - want).abs() < 0.1, "{t} {dur}");
        r.app.player.play(vec![id], 0, false).await.unwrap();
        until(&t, async || r.state()["track"] == id && r.state()["pos"].as_f64() > Some(0.1) && r.state()["pos"].as_f64() < Some(5.0)).await;
        assert!((r.state()["dur"].as_f64().unwrap() - want).abs() < 0.1, "{t}");
    }
    r.stop().await;
}

/// 截斷的、只剩檔頭的、內容是播放清單的、裡面放了少用的解碼器的：不出聲就跳過，不卡佇列，不開別的檔案。
#[tokio::test]
async fn damaged_and_disguised_files_do_not_stop_the_queue() {
    let Some(mpv) = common::mpv() else { return };
    let dir = folder();
    let bad = dir.path().join("音樂/壞");
    song("tta", &dir.path().join("音樂/好.tta"));
    ffmpeg(&["-f", "lavfi", "-i", "sine=d=0.3"], &bad.join("seg.ts"));
    ffmpeg(&["-f", "lavfi", "-i", "sine=d=0.3", "-c:a", "adpcm_yamaha"], &bad.join("少用.mka"));
    let mut names = vec!["少用.mka".to_string()];
    for k in KINDS {
        song(k, &bad.join(format!("全.{k}")));
        let b = fs::read(bad.join(format!("全.{k}"))).unwrap();
        fs::remove_file(bad.join(format!("全.{k}"))).unwrap();
        for (n, b) in [("頭", &b[..60]), ("空", &b[..0]), ("清單", &b"ffconcat version 1.0\nfile seg.ts\n"[..]), ("連網", b"#EXTM3U\n#EXT-X-TARGETDURATION:5\n#EXTINF:5,\nhttp://127.0.0.1:9/x.ts\n#EXT-X-ENDLIST\n"), ("參照", b"[Reference]\nRef1=http://127.0.0.1:9/x.asf\n")] {
            names.push(format!("{n}.{k}"));
            fs::write(bad.join(names.last().unwrap()), b).unwrap();
        }
        // 索引在檔尾的 Musepack，少了後半就整個放不出來；其他的放得出前半
        if k == "mpc" {
            names.push("半.mpc".into());
            fs::write(bad.join("半.mpc"), &b[..b.len() / 2]).unwrap();
        }
    }
    // 沒有防護時真的會開到別的檔案
    assert!(Command::new(&mpv).args(PLAIN).args(["--ao=null", "--demuxer=lavf"]).arg(bad.join("清單.tak")).stdout(Stdio::null()).stderr(Stdio::null()).status().unwrap().success());
    let r = Rig::new(mpv, dir).await;
    let paths: HashMap<String, i64> = {
        let db = lib::connect(&r.dir.path().join("資料/library.db")).unwrap();
        let mut q = db.prepare("SELECT path,id FROM tracks").unwrap();
        q.query_map([], |x| Ok((x.get::<_, String>(0)?.rsplit(['/', '\\']).next().unwrap().to_string(), x.get(1)?))).unwrap().map(Result::unwrap).collect()
    };
    let mut tried = 0;
    for n in names {
        // 讀不到的可能沒有進音樂庫
        let Some(id) = paths.get(&n) else { continue };
        tried += 1;
        r.app.player.play(vec![*id, paths["好.tta"]], 0, false).await.unwrap();
        until(&n, async || r.state()["index"] == 1 && r.state()["pos"].as_f64() > Some(0.03)).await;
    }
    assert!(tried > 20, "{tried}");
    r.stop().await;
}

/// 藍光抓下來的 MKA 常常是這兩種。
#[test]
fn bluray_sound_in_a_mka() {
    let Some(mpv) = common::mpv() else { return };
    let dir = tempfile::tempdir().unwrap();
    let src = dir.path().join("a.wav");
    ffmpeg(&["-f", "lavfi", "-i", "aevalsrc=0.4*random(0)-0.2|0.2*sin(t*999)|0.1*sin(t*2222)|0|0.3*random(1)-0.1|0.1:s=48000:d=1:c=5.1", "-c:a", "pcm_s24le"], &src);
    let form = ["--audio-format=s32", "--audio-channels=5.1"];
    let want = decode(&mpv, &src, &form);
    for codec in ["truehd", "mlp"] {
        let f = dir.path().join(format!("{codec}.mka"));
        ffmpeg(&["-i", src.to_str().unwrap(), "-c:a", codec, "-strict", "-2"], &f);
        assert!(decode(&mpv, &f, &form) == want, "{codec}");
    }
}

// ---------- 播放：整軌與拉進度 ----------

/// 整軌：一首接一首就是整個檔案；從任何一首開始、換上下首、拉進度，都落在該落的地方。
/// `early`、`late`：從中間開始時，最多早幾個取樣、晚幾個。
#[cfg(target_os = "linux")]
async fn an_image(kind: &str, hz: u32, early: i64, late: i64) {
    let Some(mpv) = common::mpv().filter(|m| heard::able(m)) else { return };
    let dir = folder();
    let file = dir.path().join(format!("音樂/整軌/全.{kind}"));
    song(kind, &file);
    fs::write(dir.path().join("音樂/整軌/全.cue"), sheet(&format!("全.{kind}"), ["一", "二", "三"])).unwrap();
    let whole = heard::left(&decode(&mpv, &file, &heard::FORM));
    let (tap, exe) = heard::Tap::new(dir.path(), &mpv, hz);
    let r = Rig::new(exe, dir).await;
    let ids = ["一", "二", "三"].map(|t| r.ids[t]).to_vec();
    let p = &r.app.player;
    let over = async || until("播完", async || r.state()["idle"] == true).await;
    let check = async |what: &str, second: f64| {
        let got = tap.all().await;
        let at = heard::begins(&got, &whole, (second * f64::from(hz)) as usize);
        println!("{kind} {what}：差 {at:?} 個取樣");
        assert!(at.is_some_and(|d| (-early..=late).contains(&d)), "{kind} {what}：{at:?}，聽到 {} 個取樣", got.len());
        got
    };
    // 從頭一首一首接著播
    p.play(ids.clone(), 0, false).await.unwrap();
    for i in 0..3 {
        until("每一首", async || r.state()["index"] == i && r.state()["pos"].as_f64() > Some(0.1)).await;
        assert!((r.state()["dur"].as_f64().unwrap() - 2.0).abs() < 0.12, "{}", r.state());
    }
    over().await;
    let got = tap.all().await;
    assert!(got.len() == whole.len() && got.iter().zip(&whole).all(|(a, b)| a == b), "{kind}：接著播的要和整個檔案一樣，{} 與 {}", got.len(), whole.len());
    // 直接點中間的：從那一首的開頭，接著播到最後
    p.play(ids.clone(), 1, false).await.unwrap();
    over().await;
    let got = check("從第二首", 2.0).await;
    assert!((got.len() as i64 - (whole.len() - 2 * hz as usize) as i64).abs() <= early.max(late), "{kind}：不多也不少 {}", got.len());
    // 只播中間那一首：到它的結尾為止
    p.play(vec![ids[1]], 0, false).await.unwrap();
    over().await;
    let n = tap.all().await.len() as i64;
    assert!((n - 2 * i64::from(hz)).abs() <= if kind == "mka" { 45 } else { 2 }, "{kind}：只有兩秒 {n}");
    // 下一首、上一首
    p.play(ids.clone(), 0, false).await.unwrap();
    until("開始", async || r.state()["pos"].as_f64() > Some(0.2)).await;
    p.next().await.unwrap();
    until("第二首", async || r.state()["index"] == 1 && r.state()["pos"].as_f64() > Some(0.2)).await;
    p.next().await.unwrap();
    over().await;
    check("跳到第三首", 4.0).await;
    p.play(ids.clone(), 2, false).await.unwrap();
    until("第三首", async || r.state()["index"] == 2 && r.state()["pos"].as_f64() > Some(0.2)).await;
    p.prev().await.unwrap();
    until("退回第二首", async || r.state()["index"] == 1).await;
    over().await;
    check("退回第二首", 2.0).await;
    // 拉進度：往後、往前、拉到這一首的最前面
    for (what, i, to) in [("往後拉", 1, 1.25), ("往前拉", 2, 0.05), ("拉到檔案最前面", 0, 0.0)] {
        p.play(ids.clone(), i, false).await.unwrap();
        until("開始", async || r.state()["index"] == i && r.state()["pos"].as_f64() > Some(0.4)).await;
        p.seek(to).await.unwrap();
        over().await;
        check(what, i as f64 * 2.0 + to).await;
    }
    r.stop().await;
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn an_image_in_tak() {
    an_image("tak", 8000, 1, 1).await;
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn an_image_in_tta() {
    an_image("tta", 44100, 1, 1).await;
}

/// Musepack 直接跳會晚到兩秒，要先跳到前面。
#[cfg(target_os = "linux")]
#[tokio::test]
async fn an_image_in_musepack() {
    an_image("mpc", 44100, 1, 1).await;
}

/// WMA 的時間不準：固定早一點，但不能少掉開頭。
#[cfg(target_os = "linux")]
#[tokio::test]
async fn an_image_in_wma() {
    an_image("wma", 44100, 44100 / 5, 0).await;
}

/// MKA 的時間只記到毫秒。
#[cfg(target_os = "linux")]
#[tokio::test]
async fn an_image_in_mka() {
    an_image("mka", 44100, 45, 45).await;
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn an_image_in_aac() {
    an_image("aac", 44100, 1, 1).await;
}

// ---------- 解不開的 ----------

/// 有版權鎖的：看得到歌名與長度，說得出理由，不出聲，自己換到下一首；整個佇列都是也會停。
#[cfg(target_os = "linux")]
#[tokio::test]
async fn locked_songs_are_skipped_in_silence() {
    let Some(mpv) = common::mpv().filter(|m| heard::able(m)) else { return };
    let dir = folder();
    for n in ["鎖一", "鎖二"] {
        let f = dir.path().join(format!("音樂/{n}.wma"));
        song("wma", &f);
        // 沒有先問的話，這個檔案真的放得出聲音
        lock(&f);
        assert!(!decode(&mpv, &f, &[]).is_empty());
    }
    song("tta", &dir.path().join("音樂/好.tta"));
    fs::copy(dir.path().join("音樂/好.tta"), dir.path().join("音樂/記.tta")).unwrap();
    let whole = heard::left(&decode(&mpv, &dir.path().join("音樂/好.tta"), &heard::FORM));
    let bad = dir.path().join("音樂/鎖一.wma");
    let (tap, exe) = heard::Tap::new(dir.path(), &mpv, 44100);
    let r = Rig::new(exe, dir).await;
    let id = |t: &str| r.ids[t];
    let p = &r.app.player;
    // 夾在中間：前後都照常
    p.play(vec![id("鎖一"), id("好"), id("鎖二"), id("好")], 0, false).await.unwrap();
    for i in [1, 3] {
        until("換到好的", async || r.state()["index"] == i && r.state()["pos"].as_f64() > Some(0.05)).await;
        // 換歌之後還看得到理由，畫面才來得及說
        assert_eq!(r.state()["error"], LOCKED);
    }
    until("理由會消失", async || r.state()["error"].is_null()).await;
    until("播完", async || r.state()["idle"] == true).await;
    let got = tap.all().await;
    // 下一首打不開時，mpv 會丟掉已經送進裝置、還沒播的那一小段（這裡是十分之一秒）；直接用 mpv 播也一樣。
    // 放出雜音的話會多出來，而且對不上
    let (n, all) = (got.len(), whole.len() * 2);
    assert!((all - 44100 * 3 / 20..=all).contains(&n) && got[..n - whole.len()] == whole[..n - whole.len()] && got[n - whole.len()..] == whole, "只有好的那首的聲音：{n} 與 {all}");
    // 全部都是：停下來，不會一直試
    for repeat in ["off", "all", "one"] {
        p.set_repeat(repeat).await.unwrap();
        p.play(vec![id("鎖一"), id("鎖二")], 0, false).await.unwrap();
        until("停下來", async || r.state()["idle"] == true && r.state()["error"] == LOCKED).await;
        sleep(Duration::from_millis(200)).await;
        let s = r.state();
        assert_eq!((&s["idle"], &s["error"], &s["playing"]), (&json!(true), &json!(LOCKED), &json!(false)), "{repeat}");
        assert!(tap.all().await.is_empty(), "{repeat}");
    }
    // 之後照常能播
    p.set_repeat("off").await.unwrap();
    p.play(vec![id("好")], 0, false).await.unwrap();
    until("還能播", async || r.state()["pos"].as_f64() > Some(0.1) && r.state()["error"].is_null()).await;
    // 音樂庫記著不能播的，不管檔案實際如何都不交給播放核心：有的檔頭會碰到它還沒修的弱點
    r.app.player.play(vec![id("好")], 0, false).await.unwrap();
    until("播完", async || r.state()["idle"] == true).await;
    tap.all().await;
    for why in ["不支援這種檔案", "檔案不完整", "有加密，不能播放"] {
        let db = lib::connect(&r.dir.path().join("資料/library.db")).unwrap();
        db.busy_timeout(Duration::from_secs(10)).unwrap();
        assert_eq!(db.execute("UPDATE files SET tags=json_set(tags,'$.ok',json('false'),'$.err',?) WHERE path LIKE '%記.tta'", [why]).unwrap(), 1);
        p.play(vec![id("記"), id("好")], 0, false).await.unwrap();
        until("換到好的", async || r.state()["index"] == 1 && r.state()["pos"].as_f64() > Some(0.05)).await;
        assert_eq!(r.state()["error"], why);
        until("播完", async || r.state()["idle"] == true).await;
        assert!(tap.all().await == whole, "{why}");
    }
    // 量音量與波形：馬上說出理由，不解碼
    assert_eq!(measure(&mpv, &bad, 6.0, None, &|| Pace::Go(1e12)).await, Err(rondo_core::loudness::Stop::Bad(LOCKED.into())));
    r.stop().await;
}

/// 有版權鎖的 WMA 改成別的副檔名，看標籤的時候認不出來；播放核心也不能認得，不然會放出滿格的雜音。
#[cfg(target_os = "linux")]
#[tokio::test]
async fn a_renamed_locked_file_stays_silent() {
    let Some(mpv) = common::mpv().filter(|m| heard::able(m)) else { return };
    let dir = folder();
    let music = dir.path().join("音樂");
    const OLD: [&str; 12] = ["flac", "wav", "dsf", "dff", "m4a", "mp3", "ogg", "opus", "aif", "aiff", "ape", "wv"];
    song("wma", &music.join("好.wma"));
    fs::copy(music.join("好.wma"), dir.path().join("鎖.wma")).unwrap();
    lock(&dir.path().join("鎖.wma"));
    for e in OLD {
        fs::create_dir_all(music.join(e)).unwrap();
        fs::copy(dir.path().join("鎖.wma"), music.join(format!("{e}/改名 {e}.{e}"))).unwrap();
        assert!(matches!(measure(&mpv, &music.join(format!("{e}/改名 {e}.{e}")), 6.0, None, &|| Pace::Go(1e12)).await, Err(rondo_core::loudness::Stop::Bad(_))), "{e}");
    }
    let (tap, exe) = heard::Tap::new(dir.path(), &mpv, 44100);
    let r = Rig::new(exe, dir).await;
    let p = &r.app.player;
    let mut tried = 0;
    for e in OLD {
        let Some(id) = r.ids.get(&format!("改名 {e}")) else { continue };
        tried += 1;
        // 前面剛播過放寬的，這首也不能沿用
        p.play(vec![r.ids["好"], *id], 0, false).await.unwrap();
        until("好的開始", async || r.state()["pos"].as_f64() > Some(0.2)).await;
        p.next().await.unwrap();
        until("停下來", async || r.state()["idle"] == true && r.state()["error"].is_string()).await;
        tap.all().await;
        p.play(vec![*id], 0, false).await.unwrap();
        until("停下來", async || r.state()["idle"] == true && r.state()["error"].is_string()).await;
        assert!(tap.all().await.is_empty(), "{e}");
    }
    assert!(tried >= 6, "{tried}");
    r.stop().await;
}

/// 前面疊著兩個 ID3 標籤：播放核心認不出來，要自己跳過。不算失敗，不換下一首，暫停與位置也留著。
async fn tags_in_front(kinds: &[&str]) {
    let Some(mpv) = common::mpv() else { return };
    let dir = folder();
    let music = dir.path().join("音樂");
    let two = common::id3(3, &[("title", "前面".into())]).repeat(2);
    let src = dir.path().join("a.wav");
    fs::write(&src, cd(9000)).unwrap();
    song("tta", &music.join("好.tta"));
    let mut plain = Vec::new();
    for &e in kinds {
        let args: &[&str] = if e == "m4a" { &["-c:a", "alac"] } else { &[] };
        let own = dir.path().join(format!("原 {e}.{e}"));
        if KINDS.contains(&e) { song(e, &own) } else { ffmpeg(&[&["-i", src.to_str().unwrap()], args].concat(), &own) }
        fs::create_dir_all(music.join(e)).unwrap();
        fs::write(music.join(format!("{e}/前 {e}.{e}")), [&two[..], &fs::read(&own).unwrap()].concat()).unwrap();
        plain.push((e, own));
    }
    let r = Rig::new(mpv.clone(), dir).await;
    let p = &r.app.player;
    let by: HashMap<String, i64> = {
        let db = lib::connect(&r.dir.path().join("資料/library.db")).unwrap();
        let mut q = db.prepare("SELECT ext,id FROM tracks WHERE path LIKE '%前 %'").unwrap();
        q.query_map([], |x| Ok((x.get(0)?, x.get(1)?))).unwrap().map(Result::unwrap).collect()
    };
    let good = r.ids["好"];
    for (e, own) in &plain {
        let id = by[*e];
        // 第二次直接就對
        for _ in 0..2 {
            p.play(vec![id, good], 0, false).await.unwrap();
            until(e, async || r.state()["index"] == 0 && r.state()["pos"].as_f64() > Some(0.2)).await;
            assert!(r.state()["error"].is_null(), "{e} {}", r.state());
        }
        p.take_over(vec![id, good], 0, 3.0, true, "off", false).await.unwrap();
        sleep(Duration::from_millis(300)).await;
        assert!(r.state()["playing"] == false && (r.state()["pos"].as_f64().unwrap() - 3.0).abs() < 0.3 && r.state()["index"] == 0, "{e} {}", r.state());
        p.toggle().await.unwrap();
        until(e, async || r.state()["pos"].as_f64() > Some(3.1)).await;
        assert_eq!(r.state()["index"], 0, "{e}");
        // 量音量：和沒有標籤的一樣
        let f = r.dir.path().join(format!("音樂/{e}/前 {e}.{e}"));
        let go = || Pace::Go(1e12);
        assert_eq!(measure(&mpv, &f, 6.0, None, &go).await, measure(&mpv, own, 6.0, None, &go).await, "{e}");
    }
    r.stop().await;
}

#[tokio::test]
async fn tags_in_front_of_newer_kinds() {
    tags_in_front(&["tak", "tta", "mpc", "mka"]).await;
}
/// 原本的格式只有播放核心說認不出來時才這樣做。
#[tokio::test]
async fn tags_in_front_of_older_kinds() {
    tags_in_front(&["flac", "wv", "wav", "aiff", "m4a"]).await;
}

/// WMA 前面有標籤的，mpv 不會說認不出來：標籤小的說錯長度，封面大的說沒有聲音。
/// 剛換成有版權鎖的，音樂庫還不知道，也不能放出來。
#[tokio::test]
async fn a_wma_is_looked_at_before_it_plays() {
    let Some(mpv) = common::mpv() else { return };
    let dir = folder();
    let music = dir.path().join("音樂");
    song("wma", &music.join("原.wma"));
    let own = fs::read(music.join("原.wma")).unwrap();
    // 一個很長的框：內容什麼都不像
    let tag = |n: usize| {
        let long = |n: usize| [21, 14, 7, 0].map(|s| (n >> s & 127) as u8);
        [&b"ID3\x04\0\0"[..], &long(n + 10), b"PRIV", &long(n), b"\0\0", &noise(n).map(|v| v as u8).collect::<Vec<_>>()].concat()
    };
    for (n, name) in [(300_000, "小"), (3_000_000, "大")] {
        fs::write(music.join(format!("{name}.wma")), [tag(n), own.clone()].concat()).unwrap();
    }
    let r = Rig::new(mpv, dir).await;
    let by: HashMap<String, i64> = {
        let db = lib::connect(&r.dir.path().join("資料/library.db")).unwrap();
        let mut q = db.prepare("SELECT path,id FROM tracks").unwrap();
        q.query_map([], |x| Ok((Path::new(&x.get::<_, String>(0)?).file_stem().unwrap().to_string_lossy().into_owned(), x.get(1)?))).unwrap().map(Result::unwrap).collect()
    };
    let p = &r.app.player;
    let mut wrong = Vec::new();
    for name in ["小", "大"] {
        p.play(vec![by[name]], 0, false).await.unwrap();
        until(name, async || r.state()["pos"].as_f64() > Some(0.2) || r.state()["error"].is_string()).await;
        let s = r.state();
        if !s["error"].is_null() || (s["dur"].as_f64().unwrap() - 6.0).abs() > 0.2 {
            wrong.push(format!("{name} {} {}", s["error"], s["dur"]));
        }
    }
    let f = r.dir.path().join("音樂/原.wma");
    lock(&f);
    p.play(vec![by["原"]], 0, false).await.unwrap();
    until("換掉的", async || r.state()["pos"].as_f64() > Some(0.0) || r.state()["idle"] == true && r.state()["error"].is_string()).await;
    if r.state()["error"] != LOCKED {
        wrong.push(format!("有鎖的放出來了 {}", r.state()["pos"]));
    }
    assert!(wrong.is_empty(), "{wrong:?}");
    r.stop().await;
}

/// 第一次就停在中間、還沒跳過標籤的，也要從那裡開始。
#[tokio::test]
async fn a_paused_place_survives_the_second_try() {
    let Some(mpv) = common::mpv() else { return };
    let dir = folder();
    let src = dir.path().join("a.wav");
    fs::write(&src, cd(9000)).unwrap();
    let f = dir.path().join("音樂/前.flac");
    ffmpeg(&["-i", src.to_str().unwrap()], &f);
    fs::write(&f, [common::id3(3, &[]).repeat(3), fs::read(&f).unwrap()].concat()).unwrap();
    // 標籤後面什麼都認不得的：照樣跳過這首，只試一次
    fs::write(dir.path().join("音樂/亂.flac"), [common::id3(3, &[]).repeat(2), vec![7; 9000]].concat()).unwrap();
    let r = Rig::new(mpv, dir).await;
    let by: HashMap<String, i64> = {
        let db = lib::connect(&r.dir.path().join("資料/library.db")).unwrap();
        let mut q = db.prepare("SELECT path,id FROM tracks").unwrap();
        q.query_map([], |x| Ok((x.get::<_, String>(0)?.rsplit(['/', '\\']).next().unwrap().to_string(), x.get(1)?))).unwrap().map(Result::unwrap).collect()
    };
    let p = &r.app.player;
    p.take_over(vec![by["前.flac"]], 0, 4.0, true, "off", true).await.unwrap();
    sleep(Duration::from_millis(500)).await;
    assert!(r.state()["playing"] == false && (r.state()["pos"].as_f64().unwrap() - 4.0).abs() < 0.3 && p.counted(), "{}", r.state());
    p.toggle().await.unwrap();
    until("接著播", async || r.state()["pos"].as_f64() > Some(4.1) && r.state()["error"].is_null()).await;
    p.play(vec![by["亂.flac"], by["前.flac"]], 0, false).await.unwrap();
    until("換到後面的", async || r.state()["index"] == 1 && r.state()["pos"].as_f64() > Some(0.1)).await;
    p.set_repeat("all").await.unwrap();
    p.play(vec![by["亂.flac"]], 0, false).await.unwrap();
    until("停下來", async || r.state()["idle"] == true && r.state()["error"] == "不支援這種檔案").await;
    r.stop().await;
}

/// 錄下聲音：前面疊著標籤的那首從頭到尾都在，它開始之前不能先聽到下一首。
#[cfg(target_os = "linux")]
#[tokio::test]
async fn the_next_song_does_not_sound_first() {
    let Some(mpv) = common::mpv().filter(|m| heard::able(m)) else { return };
    let dir = folder();
    let music = dir.path().join("音樂");
    let src = dir.path().join("a.wav");
    fs::write(&src, wav(44100, 2, &noise(44100 * 4).map(|v| (v % 2001 - 1000) as i16).collect::<Vec<_>>())).unwrap();
    // 兩首聽得出是哪一首
    for (i, k) in ["一", "二", "三"].iter().enumerate() {
        let f = music.join(format!("{k}.flac"));
        ffmpeg(&["-i", src.to_str().unwrap(), "-metadata", &format!("title={k}"), "-af", &format!("volume={}", i + 2)], &f);
        fs::write(&f, [common::id3(3, &[]).repeat(2), fs::read(&f).unwrap()].concat()).unwrap();
    }
    let good = music.join("好.tta");
    ffmpeg(&["-i", src.to_str().unwrap(), "-c:a", "tta"], &good);
    let sound = |f: &Path, front: usize| {
        let own = f.with_file_name("原.tmp").with_extension(f.extension().unwrap());
        fs::write(&own, &fs::read(f).unwrap()[front..]).unwrap();
        let v = heard::left(&decode(&mpv, &own, &heard::FORM));
        fs::remove_file(own).unwrap();
        v
    };
    let front = common::id3(3, &[]).len() * 2;
    let (one, two, three, ok) = (sound(&music.join("一.flac"), front), sound(&music.join("二.flac"), front), sound(&music.join("三.flac"), front), sound(&good, 0));
    fs::write(music.join("亂.flac"), [3; 5000]).unwrap();
    let (tap, exe) = heard::Tap::new(dir.path(), &mpv, 44100);
    let r = Rig::new(exe, dir).await;
    let by: HashMap<String, i64> = {
        let db = lib::connect(&r.dir.path().join("資料/library.db")).unwrap();
        let mut q = db.prepare("SELECT path,id FROM tracks").unwrap();
        q.query_map([], |x| Ok((Path::new(&x.get::<_, String>(0)?).file_stem().unwrap().to_string_lossy().into_owned(), x.get(1)?))).unwrap().map(Result::unwrap).collect()
    };
    let play = async |names: &[&str]| {
        r.app.player.play(names.iter().map(|n| by[*n]).collect(), 0, false).await.unwrap();
        until("到最後一首", async || r.state()["index"] == names.len() as i64 - 1 && r.state()["pos"].as_f64() > Some(0.5)).await;
        until("播完", async || r.state()["idle"] == true).await;
        tap.all().await
    };
    // 每一首的開頭都在，而且一個接一個；換檔案時前一首最後的十分之一秒可能被 mpv 丟掉
    let follow = |got: &[f64], songs: &[&[f64]], what: &str| {
        let mut at = 0;
        for (i, s) in songs.iter().enumerate() {
            let most = got.len().saturating_sub(at).min(s.len());
            let n = (0..most).find(|k| got[at + k] != s[*k]).unwrap_or(most);
            assert!(n == s.len() || i + 1 < songs.len() && n + 44100 * 3 / 20 > s.len(), "{what} 第 {i} 首只聽到 {n}，共 {}", s.len());
            at += n;
        }
        assert_eq!(at, got.len(), "{what} 多出來的");
    };
    follow(&play(&["一", "好"]).await, &[&one, &ok], "第一首");
    follow(&play(&["好", "二", "三", "好"]).await, &[&ok, &two, &three, &ok], "夾在中間");
    follow(&play(&["亂", "好"]).await, &[&ok], "真的不支援");
    r.stop().await;
}

// ---------- 手機 ----------

#[tokio::test]
async fn phones_get_every_kind() {
    let Some(mpv) = common::mpv() else { return };
    let dir = folder();
    for k in KINDS {
        song(k, &dir.path().join(format!("音樂/{k}/{k} 歌.{k}")));
        song(k, &dir.path().join(format!("音樂/{k} 整軌/全.{k}")));
        fs::write(dir.path().join(format!("音樂/{k} 整軌/全.cue")), sheet(&format!("全.{k}"), [&format!("{k} 一"), &format!("{k} 二"), &format!("{k} 三")])).unwrap();
    }
    let bad = dir.path().join("音樂/鎖.wma");
    song("wma", &bad);
    lock(&bad);
    fs::copy(&bad, bad.with_file_name("改名.m4a")).unwrap();
    // 前面疊著標籤的
    let front = dir.path().join("音樂/前/a.flac");
    song("tta", &front.with_extension("tta"));
    ffmpeg(&["-i", front.with_extension("tta").to_str().unwrap()], &front);
    fs::write(&front, [common::id3(3, &[]).repeat(2), fs::read(&front).unwrap()].concat()).unwrap();
    fs::remove_file(front.with_extension("tta")).unwrap();
    let r = Rig::new(mpv.clone(), dir).await;
    assert_eq!(r.post("/api/remote", json!({"on": true})).await.code, 200);
    let about = send(r.port, "GET", "/api/remote", "", "").await.json();
    let port = about["port"].as_u64().unwrap() as u16;
    let code = r.post("/api/remote/invite", json!({})).await.json()["code"].clone();
    let paired = send(port, "POST", "/pair", "", &json!({"code": code}).to_string()).await;
    let cookie = paired.head.lines().find_map(|l| l.split_once(": ").filter(|x| x.0.eq_ignore_ascii_case("set-cookie"))).unwrap().1.split(';').next().unwrap().to_string();
    let phone = send(r.port, "GET", "/api/remote", "", "").await.json()["phones"][0]["id"].clone();
    assert_eq!(r.post("/api/remote/allow", json!({"id": phone, "play": true})).await.code, 200);
    let ask = async |title: &str| send(port, "POST", "/api/stream", &format!("Cookie: {cookie}\r\n"), &json!({"id": r.ids[title], "quality": "original"}).to_string()).await;
    let fetch = async |v: &Value, range: &str| send(port, "GET", v["url"].as_str().unwrap(), range, "").await;
    let mono = |b: &[u8]| -> Vec<i32> { b.as_chunks::<6>().0.iter().map(|x| i32::from_le_bytes([0, x[0], x[1], x[2]]) >> 8).collect() };
    for (k, codec, rate) in [("tak", "PCM", 8000), ("tta", "PCM", 44100), ("mka", "PCM", 44100), ("wma", "MP3", 48000), ("mpc", "MP3", 48000), ("aac", "MP3", 48000)] {
        let v = ask(&format!("{k} 歌")).await.json();
        assert_eq!((&v["format"]["codec"], &v["format"]["rate"], &v["format"]["converted"]), (&json!(codec), &json!(rate), &json!(true)), "{k} {v}");
        // 長度寫在檔頭的，手機馬上知道多長；.aac 是數出來或估的，轉完才說
        assert_eq!(v["size"].is_null(), k == "aac", "{k} {v}");
        let all = fetch(&v, "").await;
        assert_eq!(all.code, 200, "{k}");
        let part = ask(&format!("{k} 二")).await.json();
        assert!((part["dur"].as_f64().unwrap() - 2.0).abs() < 0.01, "{k} {part}");
        let two = fetch(&part, "").await.body;
        if codec == "PCM" {
            // 無損的逐取樣相同，每一首也是
            let form = ["--audio-format=s32", "--audio-channels=stereo"];
            let raw = decode(&mpv, &r.dir.path().join(format!("音樂/{k}/{k} 歌.{k}")), &form);
            let want: Vec<i32> = raw.as_chunks::<8>().0.iter().map(|x| i32::from_le_bytes(x[..4].try_into().unwrap()) >> 8).collect();
            assert!(mono(&all.body[44..]) == want, "{k}");
            let two = mono(&two[44..]);
            let at = (0..50i64).flat_map(|d| [-d, d]).find(|d| { let a = (2 * rate + d) as usize; want[a..a + 60000.min(rate as usize)] == two[..60000.min(rate as usize)] });
            assert!(at.is_some_and(|d| d.abs() <= if k == "mka" { 45 } else { 1 }), "{k} {at:?}");
            // 從第三首的中間要起
            let v = ask(&format!("{k} 三")).await.json();
            let tail = fetch(&v, &format!("Range: bytes={}-\r\n", 44 + rate * 6)).await;
            assert_eq!(tail.code, 206);
            let (tail, n) = (mono(&tail.body), rate as usize / 2);
            assert!((0..50i64).flat_map(|d| [-d, d]).any(|d| { let a = (5 * rate + d) as usize; want[a..a + n] == tail[..n] }), "{k}：從中間開始");
        } else {
            let secs = |b: &[u8]| b.len() as f64 / 40000.0;
            assert!((secs(&all.body) - 6.0).abs() < 0.2 && (secs(&two) - 2.0).abs() < 0.2, "{k} {} {}", secs(&all.body), secs(&two));
            // 音一直往上，聽音高就知道是第幾秒；雜訊的那個聽不出來
            let pitch = |b: &[u8], second: f64| {
                let f = r.dir.path().join("聽.mp3");
                fs::write(&f, b).unwrap();
                let o = Command::new("ffmpeg").args(["-v", "error", "-i"]).arg(&f).args(["-ss", &format!("{second}"), "-t", "0.2", "-ac", "1", "-f", "s16le", "-"]).output().unwrap().stdout;
                let x: Vec<i16> = o.as_chunks::<2>().0.iter().map(|x| i16::from_le_bytes([x[0], x[1]])).collect();
                x.windows(2).filter(|w| w[0] < 0 && w[1] >= 0).count() as f64 / 0.2
            };
            let at = |t: f64| if k == "mpc" { 300.0 + 400.0 * t } else { 300.0 + 600.0 * t };
            if k != "wma" {
                let hz = pitch(&two, 0.1);
                assert!((hz - at(2.2)).abs() < 60.0, "{k} 第二首：{hz} 與 {}", at(2.2));
                // 第三首的中間，從那裡開始轉
                let v = ask(&format!("{k} 三")).await.json();
                if !v["size"].is_null() {
                    let tail = fetch(&v, "Range: bytes=40320-\r\n").await;
                    let hz = pitch(&tail.body, 0.1);
                    assert!(tail.code == 206 && (hz - at(5.21)).abs() < 60.0, "{k} 第三首中間：{hz} 與 {}", at(5.21));
                }
            }
        }
    }
    let v = ask("a").await.json();
    let b = fetch(&v, "").await;
    // 標籤的讀法和 0.11 相同，不知道規格，所以換成預設的取樣率；聲音是完整的
    let secs = b.body.len() as f64 / (v["format"]["rate"].as_f64().unwrap() * 6.0);
    assert!(b.code == 200 && (secs - 6.0).abs() < 0.2 && mono(&b.body[44..]).iter().any(|x| *x > 1 << 20), "前面有標籤的：{secs} {v}");
    // 改名的有鎖檔案：轉不出聲音
    let v = ask("改名").await;
    assert!(v.code == 415 || fetch(&v.json(), "").await.code == 415);
    let no = ask("鎖").await;
    assert_eq!((no.code, &no.json()["error"]), (415, &json!(LOCKED)));
    r.stop().await;
}

// ---------- 音量 ----------

/// 每一種都量得到，和直接量原來的聲音一樣；從中間開始的只算自己那一段。
#[tokio::test]
async fn loudness_of_every_kind() {
    let Some(mpv) = common::mpv() else { return };
    let dir = folder();
    let go = || Pace::Go(1e12);
    // TAK 那個小聲到不算有聲音，看峰值
    let level = async |f: &Path, cut| { let m = measure(&mpv, f, 6.0, cut, &go).await.unwrap(); m.lufs.unwrap_or(20.0 * m.peak.log10()) };
    let src = dir.path().join("a.wav");
    fs::write(&src, cd(9000)).unwrap();
    let want = level(&src, None).await;
    for k in KINDS {
        let f = dir.path().join(format!("a.{k}"));
        song(k, &f);
        let (all, two) = (level(&f, None).await, level(&f, Some((2.0, Some(4.0)))).await);
        // 有損的高頻會少一些；這幾個內容不同
        assert!(matches!(k, "tak" | "mpc" | "aac") || (all - want).abs() < if k == "wma" { 1.0 } else { 0.01 }, "{k}：{all} 與 {want}");
        assert!((all - two).abs() < match k { "mpc" => 3.0, "aac" => 1.0, _ => 0.3 }, "{k}：{all} 與 {two}");
    }
}
