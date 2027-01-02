//! 給網路播放機的音檔：原檔一個位元組都不改、換成 WAV 的逐取樣相同、整軌切開接得回去、別人拿不到、網址不會過期。
mod common;
use common::make;
use rondo_core::feed::Fed;
use rondo_core::server::{App, Config};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpSocket, TcpStream};
use tokio::task::JoinHandle;
use tokio::time::{sleep, timeout};

const ME: &str = "127.0.0.1";

struct Rig {
    app: Arc<App>,
    port: u16,
    task: JoinHandle<Result<(), String>>,
    ids: HashMap<String, i64>,
    dir: tempfile::TempDir,
    music: PathBuf,
}

struct Reply {
    code: u16,
    head: String,
    body: Vec<u8>,
}

impl Reply {
    fn header(&self, k: &str) -> Option<&str> {
        self.head.lines().find_map(|l| l.strip_prefix(k)?.strip_prefix(": "))
    }
}

/// 從 `from` 這個位址連過去。
async fn ask(url: &str, from: &str, method: &str, extra: &str) -> Reply {
    let (host, path) = url.strip_prefix("http://").unwrap().split_once('/').unwrap();
    let s = TcpSocket::new_v4().unwrap();
    s.bind(format!("{from}:0").parse().unwrap()).unwrap();
    let mut s = s.connect(host.parse().unwrap()).await.unwrap();
    s.write_all(format!("{method} /{path} HTTP/1.1\r\nHost: {host}\r\n{extra}Connection: close\r\n\r\n").as_bytes()).await.unwrap();
    let mut all = Vec::new();
    let _ = timeout(Duration::from_secs(120), s.read_to_end(&mut all)).await.unwrap();
    let cut = all.windows(4).position(|w| w == b"\r\n\r\n").expect("沒有回覆");
    let head = String::from_utf8_lossy(&all[..cut]).to_lowercase();
    Reply { code: head[9..12].parse().unwrap(), head, body: all[cut + 4..].to_vec() }
}

async fn get(url: &str, range: &str) -> Reply {
    ask(url, ME, "GET", &if range.is_empty() { String::new() } else { format!("Range: bytes={range}\r\n") }).await
}

async fn until(what: &str, f: impl AsyncFn() -> bool) {
    let end = Instant::now() + Duration::from_secs(60);
    while !f().await {
        assert!(Instant::now() < end, "等不到「{what}」");
        sleep(Duration::from_millis(20)).await;
    }
}

impl Rig {
    async fn new(fill: impl FnOnce(&Path)) -> Option<Self> {
        let mpv = common::mpv()?;
        let dir = tempfile::Builder::new().prefix("播放機").tempdir().unwrap();
        let (data, music) = (dir.path().join("資料"), dir.path().join("秘密資料夾"));
        std::fs::create_dir_all(&music).unwrap();
        fill(&music);
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let app = App::start(Config { data, mpv, null_audio: true, idle_exit: None, web: Arc::new(rondo_core::ext::net::Nowhere), remote_port: 0 }, port).await.unwrap();
        let me = app.clone();
        let task = tokio::spawn(async move { me.run(listener).await });
        let mut r = Self { app, port, task, ids: HashMap::new(), dir, music };
        r.scan().await;
        assert_eq!(r.app.feed.base(), None, "沒選播放機就不開");
        r.app.feed.open(&r.app, ME.parse().unwrap(), &[]).await.unwrap();
        Some(r)
    }

    async fn api(&self, method: &str, path: &str, b: Value) -> Value {
        let body = if b.is_null() { String::new() } else { b.to_string() };
        let r = ask(&format!("http://127.0.0.1:{}{path}", self.port), ME, method, &format!("Content-Type: application/json\r\nContent-Length: {}\r\n", body.len())).await;
        assert_eq!(r.code, 200);
        serde_json::from_slice(&r.body).unwrap_or_default()
    }

    async fn scan(&mut self) {
        let mut s = TcpStream::connect(("127.0.0.1", self.port)).await.unwrap();
        let b = json!({"folders": [self.music]}).to_string();
        s.write_all(format!("POST /api/folders HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{b}", self.port, b.len()).as_bytes()).await.unwrap();
        s.read_to_end(&mut Vec::new()).await.unwrap();
        until("掃描完", async || { let s = self.app.scan_state(); s["result"].is_object() && s["running"] == false }).await;
        for t in self.api("GET", "/api/tracks?limit=1000", Value::Null).await.as_array().unwrap() {
            self.ids.insert(t["title"].as_str().unwrap().into(), t["id"].as_i64().unwrap());
        }
    }

    async fn song(&self, title: &str) -> Fed {
        let id = self.ids.get(title).unwrap_or_else(|| panic!("沒有 {title}：{:?}", self.ids));
        self.app.feed.song(&self.app, *id).await.unwrap_or_else(|e| panic!("{title} {e}"))
    }

    async fn stop(self) {
        self.app.quit();
        self.task.await.unwrap().unwrap();
    }
}

macro_rules! rig {
    ($f:expr) => {
        match Rig::new($f).await { Some(r) => r, None => return }
    };
}

fn ffmpeg(args: &[&str], to: &Path) {
    std::fs::create_dir_all(to.parent().unwrap()).unwrap();
    assert!(Command::new("ffmpeg").args(["-v", "error", "-y"]).args(args).arg(to).stdin(std::process::Stdio::null()).status().unwrap().success(), "{args:?} {}", to.display());
}

/// 雜訊加上正弦：差一個取樣、少一個位元都看得出來。長度不是整數秒，結尾也不是無聲。
fn noise(to: &Path, rate: u32, secs: f64, channels: usize, args: &[&str]) {
    let one = |i: usize| format!("0.35*random({i})-0.17+0.3*sin(t*{})", 900 * (i + 1));
    let expr = (0..channels).map(one).collect::<Vec<_>>().join("|");
    ffmpeg(&[&["-f", "lavfi", "-i", &format!("aevalsrc='{expr}':s={rate}:d={secs}")], args].concat(), to);
}

/// 用 ffmpeg 解碼，和 mpv 是兩份不同的程式。
fn decode(f: &Path, kind: &str) -> Vec<u8> {
    let out = Command::new("ffmpeg").args(["-v", "error", "-i"]).arg(f).args(["-f", kind, "-"]).output().unwrap();
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    out.stdout
}

/// WAV 的檔頭要和內容完全相符；回傳取樣率、位元數、聲道與聲音。
fn open_wav(b: &[u8]) -> (u32, u16, u16, &[u8]) {
    let n = |i: usize| u32::from_le_bytes(b[i..i + 4].try_into().unwrap());
    let h = |i: usize| u16::from_le_bytes(b[i..i + 2].try_into().unwrap());
    assert!(&b[..4] == b"RIFF" && &b[8..16] == b"WAVEfmt " && &b[36..40] == b"data" && h(20) == 1);
    let (channels, rate, bits, size) = (h(22), n(24), h(34), n(40) as usize);
    assert_eq!((n(4) as usize + 8, 44 + size + size % 2), (b.len(), b.len()), "檔頭寫的長度");
    assert_eq!((h(32), n(28)), (bits / 8 * channels, rate * u32::from(bits / 8 * channels)));
    (rate, bits, channels, &b[44..44 + size])
}

fn first_difference(a: &[u8], b: &[u8]) -> Option<usize> {
    (a != b).then(|| a.iter().zip(b).position(|(x, y)| x != y).unwrap_or(a.len().min(b.len())))
}

fn dsd(len: usize) -> Vec<u8> {
    let mut x = 7u32;
    (0..len).map(|_| { x = x.wrapping_mul(1103515245).wrapping_add(12345); (x >> 16) as u8 }).collect()
}

fn dsf(rate: u32) -> Vec<u8> {
    let (blocks, per) = (40u64, 4096u64);
    let mut b = b"DSD ".to_vec();
    b.extend([28, 28 + 52 + 12 + blocks * per * 2, 0u64].iter().flat_map(|n| n.to_le_bytes()));
    b.extend(b"fmt ");
    b.extend(52u64.to_le_bytes());
    b.extend([1, 0, 2, 2, rate, 1].iter().flat_map(|n| n.to_le_bytes()));
    b.extend((blocks * per * 8).to_le_bytes());
    b.extend([4096u32, 0].iter().flat_map(|n| n.to_le_bytes()));
    b.extend(b"data");
    b.extend((12 + blocks * per * 2).to_le_bytes());
    b.extend(dsd((blocks * per * 2) as usize));
    b
}

fn dff(how: &[u8; 4]) -> Vec<u8> {
    let chunk = |id: &[u8], b: &[u8]| [id, &(b.len() as u64).to_be_bytes(), b].concat();
    let prop = [b"SND ".to_vec(), chunk(b"FS  ", &2_822_400u32.to_be_bytes()), chunk(b"CHNL", b"\0\x02SLFTSRGT"), chunk(b"CMPR", &[how, &b"\x0enot compressed\0"[..]].concat())].concat();
    chunk(b"FRM8", &[b"DSD ".to_vec(), chunk(b"FVER", &[1, 5, 0, 0]), chunk(b"PROP", &prop), chunk(b"DSD ", &dsd(300_000))].concat())
}

#[tokio::test]
async fn originals_are_sent_untouched() {
    let r = rig!(|d: &Path| {
        noise(&d.join("flac.flac"), 44100, 2.0137, 2, &["-sample_fmt", "s16"]);
        noise(&d.join("hi.flac"), 384000, 1.0, 2, &["-sample_fmt", "s32"]);
        noise(&d.join("wav.wav"), 96000, 1.2, 2, &["-c:a", "pcm_s24le"]);
        noise(&d.join("wav32.wav"), 48000, 1.2, 1, &["-c:a", "pcm_s32le"]);
        noise(&d.join("alac.m4a"), 96000, 1.2, 2, &["-c:a", "alac", "-sample_fmt", "s32p"]);
        noise(&d.join("aiff.aiff"), 44100, 1.2, 2, &[]);
        noise(&d.join("mp3.mp3"), 44100, 3.0, 2, &["-b:a", "256k"]);
        std::fs::write(d.join("dsf.dsf"), dsf(22_579_200)).unwrap();
        std::fs::write(d.join("dff.dff"), dff(b"DSD ")).unwrap();
        // 副檔名寫錯：照內容
        std::fs::copy(d.join("mp3.mp3"), d.join("wrong.flac")).unwrap();
    });
    for (title, kind, end, codec, rate, bits) in [
        ("flac", "audio/flac", "flac", "FLAC", 44100, 16), ("hi", "audio/flac", "flac", "FLAC", 384_000, 24), ("wav", "audio/wav", "wav", "WAV", 96000, 24), ("wav32", "audio/wav", "wav", "WAV", 48000, 32),
        ("alac", "audio/mp4", "m4a", "ALAC", 96000, 24), ("aiff", "audio/aiff", "aiff", "AIFF", 44100, 16), ("mp3", "audio/mpeg", "mp3", "MP3", 44100, 0), ("dsf", "audio/x-dsf", "dsf", "DSF", 22_579_200, 1),
        ("dff", "audio/x-dff", "dff", "DFF", 2_822_400, 1), ("wrong", "audio/mpeg", "mp3", "MP3", 44100, 0),
    ] {
        let file = std::fs::read_dir(&r.music).unwrap().map(|f| f.unwrap().path()).find(|p| p.file_stem().unwrap() == title).unwrap();
        let want = std::fs::read(&file).unwrap();
        let n = want.len();
        let f = r.song(title).await;
        assert_eq!((f.mime, f.size, f.sent.converted, f.sent.exact, f.sent.codec, f.sent.rate, f.sent.bits), (kind, Some(n as u64), false, true, codec, rate, bits), "{title}");
        assert_eq!(f.url.rsplit('/').next(), Some(&*format!("{}.{end}", r.ids[title])), "看不出是哪個檔案");
        let all = get(&f.url, "").await;
        assert!(all.code == 200 && all.body == want, "{title} 每個位元組都要相同");
        assert_eq!((all.header("content-type"), all.header("accept-ranges"), all.header("content-length")), (Some(kind), Some("bytes"), Some(&*n.to_string())), "{title}");
        let head = ask(&f.url, ME, "HEAD", "").await;
        assert!(head.code == 200 && head.body.is_empty() && head.header("content-length") == Some(&n.to_string()) && head.header("content-type") == Some(kind), "{title} {}", head.head);
        for (range, a, b) in [("0-", 0, n), ("0-1", 0, 2), (&*format!("{}-", n / 2), n / 2, n), ("-128", n - 128, n), (&*format!("100-{}", n * 2), 100, n)] {
            let x = get(&f.url, range).await;
            assert!(x.code == 206 && x.body == want[a..b] && x.header("content-range") == Some(&format!("bytes {a}-{}/{n}", b - 1)), "{title} {range} {}", x.head);
        }
        assert_eq!(get(&f.url, &format!("{n}-")).await.code, 416);
    }
    let f = r.song("flac").await;
    assert_eq!(f.dur, f64::from((2.0137f64 * 44100.0).round() as u32) / 44100.0, "不是四捨五入過的");
    assert_eq!(r.app.feed.usage(), (0, 0), "原檔不經過暫存");
    r.stop().await;
}

#[tokio::test]
async fn wav_has_every_sample() {
    // DSD、浮點以外：每一種來源都和 ffmpeg 解出來的逐位元組相同
    // 檔名、取樣率、聲道、ffmpeg 的參數、比對用的格式、該有的位元數
    type Case = (&'static str, u32, usize, &'static [&'static str], &'static str, u16);
    let list: &[Case] = &[
        ("w16.wv", 44100, 2, &["-sample_fmt", "s16p"], "s16le", 16), ("w24.wv", 96000, 2, &["-sample_fmt", "s32p", "-bits_per_raw_sample", "24"], "s24le", 24), ("w32.wv", 192_000, 2, &["-sample_fmt", "s32p"], "s32le", 32),
        ("w8.wv", 44100, 2, &["-sample_fmt", "u8p"], "s16le", 16), ("mono.wv", 48000, 1, &["-sample_fmt", "s16p"], "s16le", 16), ("odd.wv", 48000, 1, &["-sample_fmt", "s32p", "-bits_per_raw_sample", "24"], "s24le", 24),
        ("float.wv", 88200, 2, &["-sample_fmt", "fltp"], "s32le", 32), ("float.wav", 44100, 2, &["-c:a", "pcm_f32le"], "s32le", 32), ("low.wav", 44100, 2, &["-c:a", "pcm_u8"], "s16le", 16),
        // 低位元組在前的 AIFF：有些播放機會當成一般的 AIFF
        ("sowt.aiff", 44100, 2, &["-c:a", "pcm_s16le", "-f", "aiff"], "s16le", 16),
    ];
    let r = rig!(|d: &Path| for (i, (name, rate, ch, args, ..)) in list.iter().enumerate() {
        noise(&d.join(name.replace('.', "_")).with_extension(name.rsplit('.').next().unwrap()), *rate, 2.0 + 0.1037 * i as f64, *ch, args);
    });
    for (name, rate, ch, _, kind, bits) in list {
        let title = name.replace('.', "_");
        let file = r.music.join(&title).with_extension(name.rsplit('.').next().unwrap());
        let f = r.song(&title).await;
        assert_eq!((f.mime, f.sent.converted, f.sent.codec, f.sent.rate, f.sent.bits), ("audio/wav", true, "WAV", *rate, u32::from(*bits)), "{name} {:?}", f.sent);
        let got = get(&f.url, "").await;
        assert_eq!((got.code, Some(got.body.len() as u64)), (200, f.size), "{name}");
        let (r2, b2, c2, pcm) = open_wav(&got.body);
        assert_eq!((r2, b2, usize::from(c2)), (*rate, *bits, *ch), "{name}");
        let want = decode(&file, kind);
        assert_eq!((first_difference(pcm, &want), pcm.len()), (None, want.len()), "{name} 每個取樣都要相同");
        assert_eq!(f.dur, (want.len() / (usize::from(*bits) / 8 * ch)) as f64 / f64::from(*rate), "{name} 長度");
        assert_eq!(f.sent.exact, !name.starts_with("float"), "{name}");
        eprintln!("{name}：{} 個取樣完全相同", want.len() / (usize::from(*bits) / 8 * ch));
    }
    r.stop().await;
}

/// 播放機說自己支援哪些：沒列的換成 WAV，換出來的和原檔相同；名稱用它寫的那一種。
#[tokio::test]
async fn the_player_says_what_it_can_play() {
    let r = rig!(|d: &Path| {
        noise(&d.join("a.flac"), 96000, 1.7, 2, &["-sample_fmt", "s32"]);
        noise(&d.join("b.m4a"), 44100, 1.7, 2, &["-c:a", "alac", "-sample_fmt", "s16p"]);
        noise(&d.join("c.aiff"), 44100, 1.7, 2, &[]);
        noise(&d.join("d.wav"), 44100, 1.7, 2, &[]);
        std::fs::write(d.join("e.dsf"), dsf(2_822_400)).unwrap();
    });
    let first = r.song("a").await;
    let open = async |a: &[&str]| r.app.feed.open(&r.app, ME.parse().unwrap(), &a.iter().map(|x| x.to_string()).collect::<Vec<_>>()).await.unwrap();
    open(&["http-get:*:audio/x-flac:*,http-get:*:audio/x-aiff:DLNA.ORG_PN=X"]).await;
    assert_eq!((r.song("a").await.mime, r.song("c").await.mime), ("audio/x-flac", "audio/x-aiff"));
    assert_eq!(get(&first.url, "").await.body, std::fs::read(r.music.join("a.flac")).unwrap(), "換清單之前給的網址照樣能用");
    // WAV 沒列也只能送 WAV
    assert_eq!((r.song("d").await.sent.converted, r.song("d").await.mime), (false, "audio/wav"));
    open(&["audio/mpeg", "audio/x-wav"]).await;
    for (title, file, kind) in [("a", "a.flac", "s24le"), ("b", "b.m4a", "s16le"), ("c", "c.aiff", "s16le")] {
        let f = r.song(title).await;
        assert_eq!((f.mime, f.sent.converted, f.sent.exact), ("audio/x-wav", true, true), "{title}");
        let got = get(&f.url, "").await.body;
        assert_eq!(first_difference(open_wav(&got).3, &decode(&r.music.join(file), kind)), None, "{title}");
        assert_eq!(got.len() as u64, f.size.unwrap());
    }
    let f = r.song("e").await;
    assert_eq!((f.sent.rate, f.sent.bits, f.sent.exact, f.sent.source), (176_400, 24, false, "DSF"));
    let got = get(&f.url, "").await.body;
    assert_eq!(open_wav(&got).3.len(), 40 * 4096 * 8 / 16 * 6);
    r.stop().await;
}

/// 有損的：長度要等轉完才知道，但要一個取樣都不差；播放機問的時候讓它等，不回錯誤。
#[tokio::test]
async fn lossy_formats_become_wav() {
    let r = rig!(|d: &Path| {
        noise(&d.join("aac.m4a"), 44100, 20.3, 2, &["-c:a", "aac", "-b:a", "256k", "-aac_pns", "0"]);
        noise(&d.join("mono.m4a"), 44100, 5.0, 1, &["-c:a", "aac", "-aac_pns", "0"]);
        noise(&d.join("vorbis.ogg"), 48000, 20.3, 2, &["-c:a", "libvorbis"]);
        noise(&d.join("opus.opus"), 48000, 20.3, 2, &["-c:a", "libopus"]);
        noise(&d.join("six.flac"), 48000, 2.0, 6, &[]);
    });
    for (title, end, codec, rate) in [("aac", "m4a", "AAC", 44100), ("mono", "m4a", "AAC", 44100), ("vorbis", "ogg", "Vorbis", 48000), ("opus", "opus", "Opus", 48000), ("six", "flac", "FLAC", 48000)] {
        let f = r.song(title).await;
        assert_eq!((f.sent.converted, f.sent.exact, f.sent.source, f.sent.rate, f.sent.channels), (true, false, codec, rate, 2), "{title}");
        let head = ask(&f.url, ME, "HEAD", "").await;
        let got = get(&f.url, "").await;
        assert_eq!((got.code, head.header("content-length")), (200, Some(&*got.body.len().to_string())), "{title}");
        let (_, bits, _, pcm) = open_wav(&got.body);
        let want = Command::new("ffmpeg").args(["-v", "error", "-i"]).arg(r.music.join(format!("{title}.{end}"))).args(["-ac", "2", "-f", &format!("s{bits}le"), "-"]).output().unwrap().stdout;
        // AAC 最後一個封包補滿的那一段，新的 ffmpeg 照檔案寫的長度剪掉，mpv 裡的留著（在電腦上播也一樣）：只能剛好多到補滿一包
        let packet = 1024 * 2 * usize::from(bits) / 8;
        let whole = if codec == "AAC" { want.len().next_multiple_of(packet) } else { want.len() };
        assert!([want.len(), whole].contains(&pcm.len()), "{title} 長度 {}，要 {} 或 {whole}", pcm.len(), want.len());
        if title != "six" {
            // 兩份解碼器的浮點運算會差一點點，但不能差一個取樣
            let n = |b: &[u8]| i32::from_le_bytes([0, b[0], b[1], b[2]]) >> 8;
            // AAC 最前面 576 個取樣，mpv 解出來是無聲（在電腦上播也一樣）
            let skip = if codec == "AAC" { 576 * 2 } else { 0 };
            let far = pcm.as_chunks::<3>().0.iter().zip(want.as_chunks::<3>().0.iter()).skip(skip).map(|(a, b)| (n(a) - n(b)).unsigned_abs()).max().unwrap();
            assert!(far < 64, "{title} 最多差 {far}");
        }
        let x = get(&f.url, "1000-1999").await;
        assert!(x.code == 206 && x.body == got.body[1000..2000]);
    }
    r.stop().await;
}

/// 切開的每一首接起來，就是整軌的那一段：不多、不少、交界沒有補無聲。
#[tokio::test]
async fn cue_songs_join_without_a_gap() {
    let images: &[(&str, u32, &[&str], &str)] = &[
        ("cd.flac", 44100, &["-sample_fmt", "s16"], "s16le"), ("hi.flac", 96000, &["-sample_fmt", "s32"], "s24le"), ("odd.wav", 32000, &["-c:a", "pcm_s24le"], "s24le"), ("wv.wv", 88200, &["-sample_fmt", "s32p", "-bits_per_raw_sample", "24"], "s24le"),
        ("alac.m4a", 48000, &["-c:a", "alac", "-sample_fmt", "s16p"], "s16le"), ("lossy.mp3", 44100, &["-b:a", "192k"], "s24le"),
    ];
    let r = rig!(|d: &Path| for (name, rate, args, _) in images {
        let (stem, _) = name.split_once('.').unwrap();
        noise(&d.join(stem).join(name), *rate, 40.0137, 2, args);
        // 起點不是整秒，而且第一首不從零開始
        let songs: String = ["00:00:32", "00:09:07", "00:21:74", "00:30:01"].iter().enumerate().map(|(i, t)| format!("  TRACK {:02} AUDIO\r\n    TITLE \"{stem} {}\"\r\n    INDEX 01 {t}\r\n", i + 1, i + 1)).collect();
        std::fs::write(d.join(stem).join(format!("{stem}.cue")), format!("TITLE \"{stem}\"\r\nFILE \"{name}\" WAVE\r\n{songs}")).unwrap();
    });
    for (name, rate, _, kind) in images {
        let (stem, _) = name.split_once('.').unwrap();
        let whole = decode(&r.music.join(stem).join(name), kind);
        let (mut all, mut secs) = (Vec::new(), 0.0);
        // 倒著抓，順序不影響內容
        let mut parts = Vec::new();
        for i in (1..=4).rev() {
            let f = r.song(&format!("{stem} {i}")).await;
            assert!(f.sent.converted && f.url.ends_with(".wav"));
            let b = get(&f.url, "").await.body;
            let (r2, bits, ch, pcm) = open_wav(&b);
            assert_eq!(r2, *rate);
            if *name != "lossy.mp3" || i < 4 {
                assert_eq!((f.size, f.dur), (Some(b.len() as u64), (pcm.len() / usize::from(bits / 8 * ch)) as f64 / f64::from(*rate)), "{name} {i}");
            }
            parts.push(pcm.to_vec());
        }
        for p in parts.iter().rev() {
            all.extend(p);
            secs += p.len() as f64;
        }
        let unit = if *kind == "s16le" { 4 } else { 6 };
        let from = 32 * *rate as usize / 75 * unit;
        if *name == "lossy.mp3" {
            // 兩份解碼器的捨入不同，比長度與最大的誤差；差一個取樣的話誤差會大到幾百萬
            let n = |b: &[u8]| i32::from_le_bytes([0, b[0], b[1], b[2]]) >> 8;
            let far = all.as_chunks::<3>().0.iter().zip(whole[from..].as_chunks::<3>().0.iter()).map(|(a, b)| (n(a) - n(b)).unsigned_abs()).max().unwrap();
            assert!(all.len() == whole.len() - from && far < 64, "{name} {} {} {far}", all.len(), whole.len() - from);
        } else {
            assert_eq!((first_difference(&all, &whole[from..]), all.len()), (None, whole.len() - from), "{name}");
        }
        eprintln!("{name}：四首接起來 {} 個取樣，{}", secs as usize / unit, if *kind == "s24le" && *name == "lossy.mp3" { "長度與位置和整軌相同" } else { "和整軌完全相同" });
    }
    r.stop().await;
}

/// 要從中間、兩條一起、抓到一半斷掉再接：每一段都和整首的同一段相同。
#[tokio::test]
async fn jumps_two_at_once_and_broken_downloads() {
    let r = rig!(|d: &Path| {
        // 高取樣率、五分鐘，跳過去的時候還沒轉到
        noise(&d.join("long.wv"), 192_000, 300.0, 2, &["-sample_fmt", "s32p", "-bits_per_raw_sample", "24"]);
        noise(&d.join("next.wv"), 44100, 30.0, 2, &["-sample_fmt", "s16p"]);
    });
    let (a, b) = (r.song("long").await, r.song("next").await);
    let n = a.size.unwrap() as usize;
    // 從沒轉到的地方要，不必等前面轉完；同時下一首、再從頭
    let begin = Instant::now();
    let mid = 44 + (n - 44) / 10 * 9 + 5; // 不在取樣的開頭
    let range = format!("{mid}-{}", mid + 999_999);
    let (jump, next, start) = tokio::join!(get(&a.url, &range), get(&b.url, ""), get(&a.url, "0-999999"));
    eprintln!("跳到九成的地方花了 {:?}，暫存 {} 份", begin.elapsed(), r.app.feed.usage().1);
    assert_eq!((jump.code, next.code, start.code), (206, 200, 206));
    // 抓到一半斷掉，從斷的地方接
    let (host, path) = a.url.strip_prefix("http://").unwrap().split_once('/').unwrap();
    let mut s = TcpStream::connect(host).await.unwrap();
    s.write_all(format!("GET /{path} HTTP/1.1\r\nHost: {host}\r\n\r\n").as_bytes()).await.unwrap();
    let mut part = vec![0; 3_000_000];
    s.read_exact(&mut part).await.unwrap();
    drop(s);
    let cut = part.windows(4).position(|w| w == b"\r\n\r\n").unwrap() + 4;
    let mut whole = part[cut..].to_vec();
    whole.extend(get(&a.url, &format!("{}-", whole.len())).await.body);
    assert_eq!(whole.len(), n);
    let want = decode(&r.music.join("long.wv"), "s24le");
    assert_eq!(first_difference(open_wav(&whole).3, &want), None);
    assert!(jump.body == whole[mid..mid + 1_000_000] && start.body == whole[..1_000_000], "跳過去的那份和從頭轉的要相同");
    assert_eq!(first_difference(open_wav(&next.body).3, &decode(&r.music.join("next.wv"), "s16le")), None);
    r.stop().await;
}

#[tokio::test]
async fn only_that_player_and_only_these_files() {
    let r = rig!(|d: &Path| {
        make(&d.join("專輯/曲.flac"), 2.0, 300, &[("title", "曲"), ("album", "專輯")]);
        ffmpeg(&["-f", "lavfi", "-i", "testsrc=s=1500x1500", "-frames:v", "1"], &d.join("專輯/cover.png"));
    });
    let f = r.song("曲").await;
    let cover = f.cover.clone().expect("有封面");
    assert_eq!((get(&f.url, "").await.code, get(&cover, "").await.code), (200, 200));
    let c = get(&cover, "").await;
    let img = image::load_from_memory(&c.body).unwrap();
    assert!(cover.ends_with(".jpg") && c.header("content-type") == Some("image/jpeg") && c.body.starts_with(&[0xff, 0xd8]) && img.width() == 900 && c.body.len() < 1 << 20);
    // 別的位址：網址對也沒有
    for from in ["127.0.0.2", "127.9.9.9"] {
        for url in [&f.url, &cover] {
            let x = ask(url, from, "GET", "").await;
            assert_eq!((x.code, x.body.len()), (404, 0), "{from}");
        }
    }
    // 亂猜的、改過的、別的東西
    let base = r.app.feed.base().unwrap();
    let (token, id) = (f.url.split('/').nth(3).unwrap(), r.ids["曲"]);
    let other = token.chars().rev().collect::<String>();
    let zero = "0".repeat(32);
    for path in ["", "/", "/api/albums", "/index.html", "/feed", &format!("/{id}.flac"), &format!("/{token}"), &format!("/{token}/"), &format!("/{token}/{id}"), &format!("/{token}/{id}.wav"), &format!("/{token}/{id}.mp3"),
                 &format!("/{other}/{id}.flac"), &format!("/{zero}/{id}.flac"), &format!("/{token}/{}.jpg", "a".repeat(20)), &format!("/{token}/..%2F..%2Flibrary.db"), &format!("/{token}/../library.db"), &format!("/{zero}/99999.flac")] {
        assert_eq!(get(&format!("{base}/{}", path.trim_start_matches('/')), "").await.code, 404, "{path}");
    }
    assert_eq!(ask(&f.url, ME, "POST", "Content-Length: 0\r\n").await.code, 404);
    // 本機的介面沒有這些網址；密鑰不出現在網址以外
    let path = f.url.splitn(4, '/').nth(3).unwrap();
    assert_ne!(get(&format!("http://127.0.0.1:{}/{path}", r.port), "").await.header("content-type"), Some("audio/flac"));
    assert!(r.app.feed.asked() > 10);
    // 關掉之後連不上，正在抓的也切斷；再開，同一個網址照樣能用
    let host = base.strip_prefix("http://").unwrap().to_string();
    let mut idle = TcpStream::connect(&host).await.unwrap();
    idle.write_all(b"GET / HTTP/1.1\r\nHost: x\r\n\r\n").await.unwrap();
    idle.read_u8().await.unwrap();
    r.app.feed.close();
    let mut rest = Vec::new();
    let _ = timeout(Duration::from_secs(5), idle.read_to_end(&mut rest)).await.expect("要切斷");
    until("不再聽", async || TcpStream::connect(&host).await.is_err()).await;
    assert_eq!((r.app.feed.base(), r.app.feed.usage()), (None, (0, 0)));
    assert!(r.app.feed.song(&r.app, id).await.is_err() && !r.dir.path().join("資料/feed").exists());
    let again = r.app.feed.open(&r.app, ME.parse().unwrap(), &[]).await.unwrap();
    assert_eq!(get(&format!("{again}/{path}"), "").await.code, 200, "密鑰有記下來");
    r.stop().await;
}

#[tokio::test]
async fn files_that_vanish_change_and_come_back() {
    let r = rig!(|d: &Path| {
        noise(&d.join("a/raw.flac"), 44100, 3.0, 2, &[]);
        noise(&d.join("b/big.wav"), 96000, 40.0, 2, &["-c:a", "pcm_s24le"]);
        noise(&d.join("a/made.wv"), 44100, 3.0, 2, &["-sample_fmt", "s16p"]);
        noise(&d.join("a/cold.wv"), 44100, 3.0, 2, &["-sample_fmt", "s16p"]);
    });
    let (raw, made, cold) = (r.song("raw").await, r.song("made").await, r.song("cold").await);
    let was = get(&raw.url, "").await.body;
    let wav = get(&made.url, "").await.body;
    // 整個資料夾不見（硬碟沒接）：很快回覆，不卡住；轉好的還在就照送
    let away = r.dir.path().join("拿走");
    std::fs::rename(r.music.join("a"), &away).unwrap();
    let begin = Instant::now();
    assert_eq!((get(&raw.url, "").await.code, get(&cold.url, "").await.code), (404, 404));
    assert!(begin.elapsed() < Duration::from_secs(2));
    assert!(get(&made.url, "").await.body == wav);
    std::fs::rename(&away, r.music.join("a")).unwrap();
    assert!(get(&raw.url, "").await.body == was && get(&cold.url, "").await.code == 200, "回來了就能拿，不必換網址");
    // 送到一半讀不到了：斷掉，不會補上別的東西
    let big = r.song("big").await;
    let (host, path) = big.url.strip_prefix("http://").unwrap().split_once('/').unwrap();
    let file = r.music.join("b/big.wav");
    let want = std::fs::read(&file).unwrap();
    let mut s = TcpStream::connect(host).await.unwrap();
    s.write_all(format!("GET /{path} HTTP/1.1\r\nHost: {host}\r\n\r\n").as_bytes()).await.unwrap();
    s.read_exact(&mut vec![0; 1000]).await.unwrap();
    std::fs::File::options().write(true).open(&file).unwrap().set_len(1 << 20).unwrap();
    let mut rest = Vec::new();
    let _ = timeout(Duration::from_secs(20), s.read_to_end(&mut rest)).await.expect("要斷掉");
    assert!(rest.len() < want.len() - 1000, "{}", rest.len());
    // 換了內容：網址不同，舊的不能用
    let file = r.music.join("a/raw.flac");
    let mut other = was.clone();
    other.extend([0; 100]);
    std::fs::write(&file, &other).unwrap();
    assert_eq!(get(&raw.url, "").await.code, 404);
    let new = r.song("raw").await;
    assert_ne!(new.url, raw.url);
    assert_eq!(get(&new.url, "").await.body, other);
    // 只動了修改時間也算換過
    std::fs::File::options().write(true).open(&file).unwrap().set_modified(std::time::SystemTime::now() - Duration::from_secs(9999)).unwrap();
    assert_eq!(get(&new.url, "").await.code, 404);
    // 解不開的：回錯誤，不送假的聲音；修好之後同一首可以再試
    let bad = r.music.join("a/cold.wv");
    let good = std::fs::read(&bad).unwrap();
    let keep = std::fs::metadata(&bad).unwrap().modified().unwrap();
    let put = |b: &[u8]| {
        std::fs::write(&bad, b).unwrap();
        std::fs::File::options().write(true).open(&bad).unwrap().set_modified(keep - Duration::from_secs(5)).unwrap();
    };
    put(&[&good[..200], &vec![0; good.len() - 200]].concat());
    let f = r.song("cold").await;
    let x = get(&f.url, "").await;
    assert!(x.code == 415 || x.body.len() < f.size.unwrap() as usize, "{} {}", x.code, x.body.len());
    put(&good);
    sleep(Duration::from_millis(2200)).await;
    assert_eq!(get(&f.url, "").await.body.len() as u64, f.size.unwrap(), "同一個網址再試一次就好了");
    r.stop().await;
}

/// 整晚播：暫存不超過上限，現在這首與下一首一直都在，早先的網址之後還是拿得到。
#[tokio::test]
async fn the_next_song_is_never_thrown_away() {
    let r = rig!(|d: &Path| for i in 0..12 {
        noise(&d.join(format!("s{i}.wv")), 44100, 10.0 + f64::from(i), 2, &["-sample_fmt", "s16p"]);
    });
    let cap = 12 << 20; // 一首約 2～3.5 MB
    r.app.feed.limit(cap);
    let id = |i: usize| r.ids[&format!("s{i}")];
    let first = r.song("s0").await;
    for i in 0..11 {
        r.app.feed.ahead(&r.app, &[id(i), id(i + 1)]).await;
        let f = r.song(&format!("s{i}")).await;
        assert_eq!(get(&f.url, "").await.body.len() as u64, f.size.unwrap());
        let next = r.song(&format!("s{}", i + 1)).await;
        until("下一首轉好", async || get(&next.url, "-10").await.body.len() == 10).await;
        // 播放機又去抓好幾首別的，也不會把下一首擠掉
        for k in 0..4 {
            let past = r.song(&format!("s{}", (i + 2 + k) % 12)).await;
            assert_eq!(get(&past.url, "").await.body.len() as u64, past.size.unwrap());
        }
        // 原檔拿走也拿得到，就是還在暫存裡
        let (from, to) = (r.music.join(format!("s{}.wv", i + 1)), r.dir.path().join("x.wv"));
        std::fs::rename(&from, &to).unwrap();
        let x = get(&next.url, "").await;
        std::fs::rename(&to, &from).unwrap();
        assert_eq!(x.body.len() as u64, next.size.unwrap(), "第 {i} 首的下一首被清掉了");
        assert!(r.app.feed.usage().0 <= cap, "{:?}", r.app.feed.usage());
    }
    assert_eq!(get(&first.url, "").await.body.len() as u64, first.size.unwrap(), "整晚之前給的網址還能用");
    r.stop().await;
}
