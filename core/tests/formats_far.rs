//! TAK、TTA、WMA、Musepack、.aac、MKA 送到 LUMIN：一律換成 WAV，無損的一個取樣都不差；解不開的不送，跳過去並說出理由。
//! 播放機是模擬的（`lumin::fake`），其他都是真的 App。TAK 與 Musepack 用自己產生的聲音編好放在最後面，別的由 ffmpeg 編。
mod common;
#[path = "common/server.rs"]
mod server;
#[path = "common/tak.rs"]
mod tak;
use base64::Engine;
use lumin::fake::{Config, Fake};
use rondo_core::feed::Fed;
use serde_json::{json, Value};
use server::{until, within, Rig};
use std::collections::HashMap;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

struct Kit {
    r: Rig,
    fake: Fake,
    device: String,
    ids: HashMap<String, i64>,
    music: PathBuf,
    _dir: tempfile::TempDir,
}

impl Kit {
    /// 選好播放機，還沒播。`speed` 是它的時間走多快。
    async fn new(speed: f64, fill: impl FnOnce(&Path)) -> Option<Self> {
        common::mpv()?;
        let dir = tempfile::Builder::new().prefix("新格式").tempdir().unwrap();
        let (data, music) = (dir.path().join("資料"), dir.path().join("音樂"));
        std::fs::create_dir_all(&data).unwrap();
        std::fs::create_dir_all(&music).unwrap();
        fill(&music);
        let fake = Fake::start(Config { speed, ..Config::default() }).unwrap();
        let r = Rig::new(&data, None).await?;
        r.app.player.far.pace(|x| {
            (x.rate, x.remote, x.search) = (speed, fake.remote(), fake.search());
            (x.tick, x.lag, x.grace, x.wait) = (Duration::from_millis(30), Duration::from_millis(80), Duration::from_millis(600), Duration::from_millis(600));
            x.back = [Duration::from_millis(50); 6];
        });
        assert_eq!(r.post("/api/folders", &json!({"folders": [music]}).to_string()).await.0, 200);
        until("掃描完", async || { let s = r.app.scan_state(); s["result"].is_object() && s["running"] == false }).await;
        let ids = r.json("/api/tracks?limit=1000").await.as_array().unwrap().iter().map(|t| (t["title"].as_str().unwrap().into(), t["id"].as_i64().unwrap())).collect();
        let device = r.post("/api/outputs/at", &json!({"at": fake.url()}).to_string()).await.1["name"].as_str().unwrap().to_string();
        assert_eq!(r.post("/api/do/output", &json!({"device": device}).to_string()).await.0, 200);
        until("連上", async || r.app.feed.base().is_some()).await;
        Some(Self { r, fake, device, ids, music, _dir: dir })
    }

    fn id(&self, title: &str) -> i64 {
        *self.ids.get(title).unwrap_or_else(|| panic!("沒有 {title}：{:?}", self.ids))
    }

    async fn song(&self, title: &str) -> Fed {
        self.r.app.feed.song(&self.r.app, self.id(title)).await.unwrap_or_else(|e| panic!("{title} {e}"))
    }

    async fn play(&self, titles: &[&str]) {
        let ids: Vec<i64> = titles.iter().map(|t| self.id(t)).collect();
        assert_eq!(self.r.post("/api/do/play", &json!({"ids": ids}).to_string()).await.0, 200);
    }

    fn state(&self) -> Value {
        self.r.app.player.state()
    }

    async fn stop(self) {
        assert_eq!(self.state()["device"], self.device);
        self.r.stop().await;
    }
}

macro_rules! kit {
    ($speed:expr, $fill:expr) => {
        match Kit::new($speed, $fill).await { Some(k) => k, None => return }
    };
}

/// 和播放機一樣從 127.0.0.1 來拿。
async fn get(url: &str, range: &str) -> (u16, Vec<u8>) {
    let (host, path) = url.strip_prefix("http://").unwrap().split_once('/').unwrap();
    let mut s = TcpStream::connect(host).await.unwrap();
    let range = if range.is_empty() { String::new() } else { format!("Range: bytes={range}\r\n") };
    s.write_all(format!("GET /{path} HTTP/1.1\r\nHost: {host}\r\n{range}Connection: close\r\n\r\n").as_bytes()).await.unwrap();
    let mut all = Vec::new();
    let _ = tokio::time::timeout(Duration::from_secs(120), s.read_to_end(&mut all)).await.unwrap();
    let cut = all.windows(4).position(|w| w == b"\r\n\r\n").expect("沒有回覆");
    (std::str::from_utf8(&all[9..12]).unwrap().parse().unwrap(), all[cut + 4..].to_vec())
}

/// 取樣率、位元數、聲道與聲音；檔頭寫的長度要剛好。
fn open_wav(b: &[u8]) -> (u32, u32, u32, &[u8]) {
    let n = |i: usize| u32::from_le_bytes(b[i..i + 4].try_into().unwrap());
    let h = |i: usize| u32::from(u16::from_le_bytes(b[i..i + 2].try_into().unwrap()));
    assert!(&b[..4] == b"RIFF" && &b[8..16] == b"WAVEfmt " && &b[36..40] == b"data" && h(20) == 1);
    let size = n(40) as usize;
    assert_eq!((n(4) as usize + 8, 44 + size + size % 2), (b.len(), b.len()), "檔頭寫的長度");
    (n(24), h(34), h(22), &b[44..44 + size])
}

fn ffmpeg(args: &[&str], to: &Path) {
    std::fs::create_dir_all(to.parent().unwrap()).unwrap();
    assert!(Command::new("ffmpeg").args(["-v", "error", "-y"]).args(args).arg(to).stdin(std::process::Stdio::null()).status().unwrap().success(), "{args:?} {}", to.display());
}

/// 雜訊加上正弦：差一個取樣、少一個位元都看得出來。
fn noise(to: &Path, rate: u32, secs: f64, channels: usize, args: &[&str]) {
    let expr = (0..channels).map(|i| format!("0.35*random({i})-0.17+0.3*sin(t*{})", 900 * (i + 1))).collect::<Vec<_>>().join("|");
    ffmpeg(&[&["-f", "lavfi", "-i", &format!("aevalsrc='{expr}':s={rate}:d={secs}")], args].concat(), to);
}

/// 很長的 TAK 整軌不從頭讀：每一首、從每一首的中間要，還是剛好那幾個取樣。
#[tokio::test]
async fn a_long_tak_is_cut_exactly() {
    const N: usize = 20_000;
    let k = kit!(1.0, |d: &Path| {
        std::fs::write(d.join("全.tak"), tak::long(N).0).unwrap();
        let songs: String = [("一", "00:00:00"), ("二", "41:40:07"), ("三", "41:43:11"), ("四", "83:16:74")].iter().enumerate().map(|(i, (t, at))| format!("TRACK {:02} AUDIO\nTITLE \"{t}\"\nINDEX 01 {at}\n", i + 1)).collect();
        std::fs::write(d.join("全.cue"), format!("FILE \"全.tak\" WAVE\n{songs}")).unwrap();
    });
    let want: Vec<u8> = tak::sound(N).iter().flat_map(|v| v.to_le_bytes()).collect();
    let before = rondo_core::leap::Leap::made();
    let at = |frames: usize| frames * 8000 / 75 * 2;
    let starts = [2500 * 75 + 7, 2503 * 75 + 11, 4996 * 75 + 74].map(at);
    for (i, title) in ["二", "三", "四"].into_iter().enumerate() {
        let fed = k.song(title).await;
        // 第三首很長，只要前面一段，再從很後面要一段
        for skip in if i == 1 { vec![0, 1_600_000, 16_000_000] } else { vec![0] } {
            let len = if i == 1 { 40_000 } else { starts.get(i + 1).unwrap_or(&want.len()) - starts[i] };
            let (code, b) = get(&fed.url, &format!("{}-{}", 44 + skip, 44 + skip + len - 1)).await;
            let from = starts[i] + skip;
            assert!(code == 206 && b == want[from..from + len], "{title} {skip}：{:?}", difference(&b, &want[from..from + len]));
        }
    }
    assert!(rondo_core::leap::Leap::made() > before);
    k.stop().await;
}

/// 用 ffmpeg 解碼，和 mpv 是兩份不同的程式。
fn decode(f: &Path, kind: &str) -> Vec<u8> {
    let out = Command::new("ffmpeg").args(["-v", "error", "-i"]).arg(f).args(["-f", kind, "-"]).output().unwrap();
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    out.stdout
}

fn difference(a: &[u8], b: &[u8]) -> Option<usize> {
    (a != b).then(|| a.iter().zip(b).position(|(x, y)| x != y).unwrap_or(a.len().min(b.len())))
}

fn unpack(text: &str) -> Vec<u8> {
    let z = base64::engine::general_purpose::STANDARD.decode(text).unwrap();
    let mut out = Vec::new();
    flate2::read::ZlibDecoder::new(&z[..]).read_to_end(&mut out).unwrap();
    out
}

/// 編好的 TAK 原本是什麼聲音：取樣率、位元數、聲道、取樣數，以及第幾個取樣是多少。
struct Tone {
    name: &'static str,
    data: &'static str,
    rate: u32,
    bits: u32,
    channels: u32,
    frames: i32,
    at: fn(i32, u32) -> i32,
}

/// 直線上下的聲音：壓得很小，差一個取樣還是看得出來。
fn slope(i: i32) -> i32 {
    let i = i % 120_000;
    i.min(120_000 - i) - 30_000
}

const TONES: [Tone; 6] = [
    Tone { name: "cd", data: CD, rate: 44100, bits: 16, channels: 2, frames: 12 * 44100 + 77, at: |i, c| slope(i + 20011 * c as i32) },
    Tone { name: "hi", data: HI, rate: 96000, bits: 24, channels: 2, frames: 12 * 96000 + 7, at: |i, c| if c == 0 { i * 7 - 4_000_000 } else { -i * 6 } },
    Tone { name: "top", data: TOP, rate: 192_000, bits: 24, channels: 2, frames: 2 * 192_000 + 3, at: |i, c| if c == 0 { i * 21 - 4_000_000 } else { -i * 20 } },
    Tone { name: "mono", data: MONO, rate: 48000, bits: 24, channels: 1, frames: 2 * 48000 + 5, at: |i, _| i * 80 - 4_000_000 },
    // 8 位元的零點在 128，補成 16 位元是乘以 256
    Tone { name: "low", data: LOW, rate: 22050, bits: 8, channels: 2, frames: 2 * 22050 + 3, at: |i, c| if c == 0 { i / 300 - 128 } else { 127 - i / 400 } },
    Tone { name: "six", data: SIX, rate: 48000, bits: 16, channels: 6, frames: 24000, at: |i, c| if c % 2 == 0 { i } else { -i } + c as i32 * 100 },
];

impl Tone {
    /// 該送出去的聲音；8 位元補成 16。
    fn pcm(&self) -> Vec<u8> {
        let size = self.bits.max(16) as usize / 8;
        let up = if self.bits == 8 { 8 } else { 0 };
        (0..self.frames).flat_map(|i| (0..self.channels).flat_map(move |c| ((self.at)(i, c) << up).to_le_bytes().into_iter().take(size))).collect()
    }
}

/// 無損的：換成 WAV 之後每個取樣都和原本的相同，長度一個取樣都不差，而且一開始就知道多長。
#[tokio::test]
async fn lossless_keeps_every_sample() {
    // 檔名、取樣率、聲道、ffmpeg 的參數、比對用的格式、該有的位元數
    type Case = (&'static str, u32, usize, &'static [&'static str], &'static str, u32);
    let list: &[Case] = &[
        ("t16.tta", 44100, 2, &["-sample_fmt", "s16"], "s16le", 16), ("t24.tta", 96000, 2, &["-sample_fmt", "s32"], "s24le", 24), ("t192.tta", 192_000, 2, &["-sample_fmt", "s32"], "s24le", 24),
        ("t8.tta", 44100, 2, &["-sample_fmt", "u8"], "s16le", 16), ("tmono.tta", 48000, 1, &["-sample_fmt", "s32"], "s24le", 24),
        ("f16.mka", 44100, 2, &["-c:a", "flac", "-sample_fmt", "s16"], "s16le", 16), ("f24.mka", 192_000, 2, &["-c:a", "flac", "-sample_fmt", "s32"], "s24le", 24), ("fmono.mka", 44100, 1, &["-c:a", "flac", "-sample_fmt", "s16"], "s16le", 16),
        ("p16.mka", 48000, 2, &["-c:a", "pcm_s16le"], "s16le", 16), ("p24.mka", 88200, 2, &["-c:a", "pcm_s24le"], "s24le", 24),
    ];
    let k = kit!(1.0, |d: &Path| {
        for (i, (name, rate, ch, args, ..)) in list.iter().enumerate() {
            noise(&d.join(name), *rate, 2.0 + 0.1037 * i as f64, *ch, args);
        }
        for t in &TONES {
            std::fs::write(d.join(format!("{}.tak", t.name)), unpack(t.data)).unwrap();
        }
    });
    let made = list.iter().map(|(name, rate, ch, _, kind, bits)| (*name, *rate, *ch as u32, *bits, decode(&k.music.join(name), kind)));
    let own = TONES.iter().filter(|t| t.channels <= 2).map(|t| (t.name, t.rate, t.channels, t.bits.max(16), t.pcm()));
    for (name, rate, ch, bits, want) in made.chain(own) {
        let f = k.song(name.split('.').next().unwrap()).await;
        let (code, got) = get(&f.url, "").await;
        let wav = open_wav(&got);
        assert_eq!((code, f.mime, wav.0, wav.1, wav.2), (200, "audio/wav", rate, bits, ch), "{name}");
        assert_eq!((difference(wav.3, &want), wav.3.len()), (None, want.len()), "{name} 每個取樣都要相同");
        assert!(f.sent.converted && f.sent.exact && (f.sent.rate, f.sent.bits, f.sent.channels) == (rate, bits, ch), "{name} {:?}", f.sent);
        // MKA 的長度可以不準，寫了就要剛好
        assert!(f.size == Some(got.len() as u64) || f.size.is_none() && name.ends_with(".mka"), "{name} {:?} {}", f.size, got.len());
        if f.size.is_some() {
            assert_eq!(f.dur, (want.len() as u32 / (bits / 8 * ch)) as f64 / f64::from(rate), "{name}");
        }
    }
    // 超過兩聲道的混成兩聲道，不能說是一模一樣
    let six = k.song("six").await;
    let (_, got) = get(&six.url, "").await;
    assert_eq!((six.sent.exact, open_wav(&got).2, open_wav(&got).3.len()), (false, 2, 24000 * 4));
    k.stop().await;
}

/// 有損的：24 位元、兩聲道，不管多短多長都不會被當成沒讀完；長度和 ffmpeg 解出來的相同。
#[tokio::test]
async fn lossy_of_any_length() {
    const SECS: [f64; 3] = [0.3, 3.017, 95.013];
    const KINDS: [(&str, &str, &[&str], &str); 6] = [
        ("wma", "wma", &["-c:a", "wmav2", "-b:a", "160k"], "WMA"), ("old", "wma", &["-c:a", "wmav1", "-b:a", "128k"], "WMA"), ("aac", "aac", &["-c:a", "aac", "-aac_pns", "0"], "AAC"), ("mono", "aac", &["-c:a", "aac", "-ac", "1", "-aac_pns", "0"], "AAC"),
        ("vorbis", "mka", &["-c:a", "libvorbis"], "MKA"), ("opus", "mka", &["-c:a", "libopus", "-ar", "48000"], "MKA"),
    ];
    let k = kit!(1.0, |d: &Path| {
        for secs in SECS {
            let src = d.join("src.wav");
            noise(&src, 44100, secs, 2, &[]);
            for (name, end, args, _) in KINDS {
                ffmpeg(&[&["-i", src.to_str().unwrap()], args].concat(), &d.join(format!("{name}{}.{end}", secs as u32)));
            }
            std::fs::remove_file(&src).unwrap();
        }
    });
    for secs in SECS {
        for (name, end, _, source) in KINDS {
            let title = format!("{name}{}", secs as u32);
            let f = k.song(&title).await;
            let (code, got) = get(&f.url, "").await;
            assert_eq!(code, 200, "{title}");
            let (rate, bits, ch, pcm) = open_wav(&got);
            let want = decode(&k.music.join(format!("{title}.{end}")), "s24le").len() / if name == "mono" { 3 } else { 6 };
            assert_eq!((f.sent.source, f.sent.exact, bits, ch, rate), (source, false, 24, 2, if name == "opus" { 48000 } else { 44100 }), "{title}");
            // MKA 最前面編碼器補的那一小段，mpv 多丟了一格
            let far = (pcm.len() / 6).abs_diff(want);
            assert!(far == 0 || end == "mka" && far <= 2048, "{title} 差 {far} 個取樣");
        }
    }
    k.stop().await;
}

/// Musepack 解出來前面固定多 481 個取樣：丟掉之後，開頭、結尾都和原本的對齊，曲子接曲子沒有空隙。
#[tokio::test]
async fn musepack_starts_and_ends_where_it_should() {
    let k = kit!(1.0, |d: &Path| std::fs::write(d.join("mpc.mpc"), unpack(MPC)).unwrap());
    let f = k.song("mpc").await;
    let (_, got) = get(&f.url, "").await;
    let (rate, bits, ch, pcm) = open_wav(&got);
    assert_eq!((f.sent.source, rate, bits, ch, pcm.len() / 6, f.size), ("Musepack", 44100, 24, 2, 44223, Some(got.len() as u64)));
    let heard: Vec<f64> = pcm.as_chunks::<6>().0.iter().map(|b| f64::from(i32::from_le_bytes([0, b[0], b[1], b[2]]) >> 16)).collect();
    let far = |late: usize| (2000..42000).map(|i| (heard[i + late] - 12000.0 * (i as f64 * 0.031).sin()).abs()).sum::<f64>() / 40000.0;
    let best = (0..1000).min_by(|a, b| far(*a).total_cmp(&far(*b))).unwrap();
    assert_eq!(best, 0, "差 {best} 個取樣，平均差 {}", far(best));
    assert!(far(0) < 200.0, "{}", far(0));
    k.stop().await;
}

/// 沒有聲音的 SV7：`n` 格，最後一格只用 `used` 個取樣。
fn sv7(n: u32, used: u32) -> Vec<u8> {
    let head = [&b"MP+\x07"[..], &n.to_le_bytes(), &[0; 12], &(1 << 31 | used << 20).to_le_bytes()].concat();
    // 最前面八個位元是編碼程式的版本；每一格是二十個位元的長度，與八個位元的「沒有任何頻帶」
    let bits: Vec<u8> = std::iter::repeat_n(0u8, 8).chain((0..n).flat_map(|_| (0..28).map(|i| u8::from(i == 16)))).collect();
    let words = bits.chunks(32).flat_map(|w| w.iter().enumerate().fold(0u32, |x, (i, b)| x | u32::from(*b) << (31 - i)).to_le_bytes());
    head.into_iter().chain(words).chain([0; 8]).collect()
}

/// SV7 的最後一格用得多時，解出來的會少一點點（最多 481 個取樣）：補上無聲，長度剛好，不能當成檔案不完整。
#[tokio::test]
async fn short_ends_of_old_musepack_are_filled() {
    let list = [1, 670, 671, 672, 900, 1151];
    let k = kit!(1.0, |d: &Path| for n in [2u32, 300] {
        for used in list {
            std::fs::write(d.join(format!("s{n}-{used}.mpc")), sv7(n, used)).unwrap();
        }
    });
    for n in [2u32, 300] {
        for used in list {
            let f = k.song(&format!("s{n}-{used}")).await;
            let (code, got) = get(&f.url, "").await;
            assert_eq!((code, f.size, open_wav(&got).3.len() as u32 / 6), (200, Some(got.len() as u64), (n - 1) * 1152 + used), "{n} {used}");
        }
    }
    k.stop().await;
}

/// 整軌加 CUE：每一首都跳到剛好的取樣，接起來就是整軌的那一段，不多也不少；要從中間拿的也對。
#[tokio::test]
async fn cue_songs_join_without_a_gap() {
    let images: &[(&str, u32, &[&str], &str)] = &[
        ("tta.tta", 44100, &["-sample_fmt", "s16"], "s16le"), ("flac.mka", 44100, &["-c:a", "flac", "-sample_fmt", "s16"], "s16le"), ("alac.mka", 96000, &["-c:a", "alac", "-sample_fmt", "s32p"], "s24le"),
        ("aac.aac", 44100, &["-c:a", "aac", "-aac_pns", "0"], "s24le"), ("wma.wma", 44100, &["-c:a", "wmav2", "-b:a", "192k"], "s24le"),
    ];
    const AT: [&str; 6] = ["00:00:32", "00:01:07", "00:04:74", "00:05:00", "00:08:01", "00:11:07"];
    let sheet = |stem: &str, name: &str| {
        let songs: String = AT.iter().enumerate().map(|(i, t)| format!("  TRACK {:02} AUDIO\r\n    TITLE \"{stem} {}\"\r\n    INDEX 01 {t}\r\n", i + 1, i + 1)).collect();
        format!("TITLE \"{stem}\"\r\nFILE \"{name}\" WAVE\r\n{songs}")
    };
    let k = kit!(1.0, |d: &Path| {
        for (name, rate, args, _) in images {
            let stem = name.split_once('.').unwrap().0;
            noise(&d.join(stem).join(name), *rate, 13.0137, 2, args);
            std::fs::write(d.join(stem).join(format!("{stem}.cue")), sheet(stem, name)).unwrap();
        }
        for t in &TONES[..2] {
            std::fs::create_dir_all(d.join(t.name)).unwrap();
            std::fs::write(d.join(t.name).join(format!("{}.tak", t.name)), unpack(t.data)).unwrap();
            std::fs::write(d.join(t.name).join(format!("{}.cue", t.name)), sheet(t.name, &format!("{}.tak", t.name))).unwrap();
        }
    });
    let made = images.iter().map(|(name, rate, _, kind)| (name.split_once('.').unwrap().0, *rate, if *kind == "s16le" { 4 } else { 6 }, decode(&k.music.join(name.split_once('.').unwrap().0).join(name), kind)));
    let own = TONES[..2].iter().map(|t| (t.name, t.rate, (t.bits / 4) as usize, t.pcm()));
    for (stem, rate, unit, whole) in made.chain(own) {
        let exact = !["aac", "wma"].contains(&stem);
        let mut parts = Vec::new();
        // 倒著拿，順序不影響內容；第一次就從中間要
        for i in (1..=AT.len()).rev() {
            let f = k.song(&format!("{stem} {i}")).await;
            assert_eq!(f.sent.exact, exact, "{stem} {i}");
            let part = get(&f.url, "1003-").await;
            let (code, all) = get(&f.url, "").await;
            assert_eq!((part.0, code, difference(&part.1, &all[1003..])), (206, 200, None), "{stem} {i} {} {}", part.1.len(), all.len());
            assert!(f.size.is_none_or(|n| n == all.len() as u64));
            parts.push(open_wav(&all).3.to_vec());
        }
        let all: Vec<u8> = parts.into_iter().rev().flatten().collect();
        let want = &whole[32 * rate as usize / 75 * unit..];
        assert_eq!(all.len(), want.len(), "{stem} 長度");
        if exact {
            assert_eq!(difference(&all, want), None, "{stem}");
        } else {
            // 兩份解碼器的捨入不同；差一個取樣的話會差到幾百萬
            let n = |b: &[u8]| i32::from_le_bytes([0, b[0], b[1], b[2]]) >> 8;
            let far = all.as_chunks::<3>().0.iter().zip(want.as_chunks::<3>().0.iter()).map(|(a, b)| (n(a) - n(b)).unsigned_abs()).max().unwrap();
            assert!(far < 64, "{stem} 最多差 {far}");
        }
    }
    k.stop().await;
}

/// 要密碼的 TTA：檔頭寫著加密，後面是真的聲音。
fn secret(to: &Path) {
    noise(to, 44100, 5.0, 2, &["-sample_fmt", "s16"]);
    let mut b = std::fs::read(to).unwrap();
    let at = b.windows(4).position(|w| w == b"TTA1").unwrap();
    b[at + 4] = 2;
    let mut crc = flate2::Crc::new();
    crc.update(&b[at..at + 18]);
    b[at + 18..at + 22].copy_from_slice(&crc.sum().to_le_bytes());
    std::fs::write(to, b).unwrap();
}

/// 有版權鎖的 WMA：檔頭多一塊「內容加密」，聲音那一條標著加密。
fn protected(to: &Path) {
    noise(to, 44100, 5.0, 2, &["-c:a", "wmav2", "-b:a", "128k"]);
    let mut b = std::fs::read(to).unwrap();
    let stream = b.windows(8).position(|w| w == [0x91, 0x07, 0xdc, 0xb7, 0xb7, 0xa9, 0xcf, 0x11]).unwrap();
    b[stream + 73] |= 0x80;
    let part = |s: &[u8]| [&(s.len() as u32).to_le_bytes(), s].concat();
    let body = [part(&[7; 16]), part(b"DRM\0"), part(b"KEY\0"), part(b"http://example.invalid/\0")].concat();
    let lock = [&[0xfb, 0xb3, 0x11, 0x22, 0x23, 0xbd, 0xd2, 0x11, 0xb4, 0xb7, 0, 0xa0, 0xc9, 0x55, 0xfc, 0x6e][..], &(body.len() as u64 + 24).to_le_bytes(), &body].concat();
    let size = u64::from_le_bytes(b[16..24].try_into().unwrap()) + lock.len() as u64;
    let count = u32::from_le_bytes(b[24..28].try_into().unwrap()) + 1;
    b[16..24].copy_from_slice(&size.to_le_bytes());
    b[24..28].copy_from_slice(&count.to_le_bytes());
    b.splice(30..30, lock);
    std::fs::write(to, b).unwrap();
}

/// 解不開的不送：跳過去、說出理由，前後的照播；整個佇列都是的話停下來，不會一直試。
#[tokio::test]
async fn locked_files_are_skipped_and_explained() {
    let k = kit!(8.0, |d: &Path| {
        for i in 1..=3 {
            noise(&d.join(format!("good{i}.tta")), 44100, 6.0, 2, &["-sample_fmt", "s16"]);
        }
        for i in 1..=4 {
            secret(&d.join(format!("secret{i}.tta")));
            protected(&d.join(format!("drm{i}.wma")));
        }
        for e in ["mp3", "flac", "m4a"] {
            std::fs::copy(d.join("drm1.wma"), d.join(format!("renamed {e}.{e}"))).unwrap();
        }
    });
    let say = async |t: &str| k.r.app.feed.song(&k.r.app, k.id(t)).await.map(|f| f.url).unwrap_err();
    let (secret, drm) = (say("secret1").await, say("drm1").await);
    assert!(secret.contains("密碼") && drm.contains("版權") && k.r.app.feed.usage() == (0, 0), "{secret} {drm}");
    // 改成別的副檔名，標籤看不出來：也拿不到聲音，不能是雜音
    for e in ["mp3", "flac", "m4a"] {
        if let Ok(f) = k.r.app.feed.song(&k.r.app, k.id(&format!("renamed {e}"))).await {
            let (code, b) = get(&f.url, "").await;
            assert!(code >= 400, "{e} {code} {}", b.len());
        }
    }
    // 第一首、中間的都是解不開的
    let said = std::cell::RefCell::new(Vec::<String>::new());
    k.play(&["secret1", "good1", "drm1", "good2", "good3"]).await;
    within(60, "播完", async || {
        let s = k.state();
        if let Some(e) = s["error"].as_str().filter(|e| said.borrow().last().is_none_or(|x| x != e)) {
            said.borrow_mut().push(e.to_string());
        }
        s["idle"] == true
    }).await;
    assert_eq!(said.into_inner(), [secret.clone(), drm.clone()], "跳過時要說為什麼");
    let heard: Vec<i64> = k.fake.played().iter().filter(|p| p.ended).map(|p| p.uri.rsplit('/').next().unwrap().split('.').next().unwrap().parse().unwrap()).collect();
    assert_eq!(heard, [k.id("good1"), k.id("good2"), k.id("good3")]);
    // 整個佇列都解不開，不管有沒有重複播放
    for repeat in ["off", "all", "one"] {
        assert_eq!(k.r.post("/api/do/repeat", &json!({"mode": repeat}).to_string()).await.0, 200);
        k.fake.forget();
        let n = k.fake.fetches().len();
        k.play(&["secret1", "secret2", "drm1", "drm2", "secret3", "secret4", "drm3", "drm4"]).await;
        within(20, "停下來", async || k.state()["far"]["why"] == "failed").await;
        tokio::time::sleep(Duration::from_millis(500)).await;
        let s = k.state();
        assert!(s["playing"] == false && [&secret, &drm].iter().any(|w| s["error"] == ***w), "{repeat} {s}");
        assert_eq!((k.fake.count("SeekId"), k.fake.count("Insert"), k.fake.fetches().len()), (0, 0, n), "{repeat} 一首都沒有給");
    }
    assert_eq!(k.r.post("/api/do/repeat", r#"{"mode": "off"}"#).await.0, 200);
    // 停下來之後還能播別的
    k.play(&["good1"]).await;
    until("又播了", async || k.state()["playing"] == true && k.fake.now().uri.ends_with(&format!("/{}.wav", k.id("good1")))).await;
    k.stop().await;
}

// ---------- 編好的聲音 ----------
// 官方的 Takc 2.3.3（-p4）與 mpcenc 編的，內容見 `TONES` 與上面 Musepack 的算式；zlib 再壓一次，寫成 base64。
const CD: &str = "\
    eNptVWtQVGUYfs7ZI3vYBdpAcVMuCxmXQIK8RAq4YgIaCGmFF8KFvE0mkm5GNiMHbBouljQlo4TxjRHZCHkZR4wxQTJUTCGdHHJKMbOgUhAdMUf4+nbPnrML9f74Zvc83+77Pu/zvs+xJuY8z3kCfNpVgYc5zV1X2LVeqwemiABCgZX+XwhaQKPhhXt/39ZMAyJhi4Xz\
    kpKMC0zInP3y3FXrrCYDe8aBx3P1gOEgDwEGrMix5txNM+Fkc7DtJ5Twrolw6rPFZNyclHyTmYGWwJkQl/UnUMISh7i1ta5VEKnIBNFaspESlmP6oZ9/O6Eg5PoTEGNKz1BiBNZPyHQz6iZ4+4nsmviQOqJQZy/Xz35ifEMu/679Qq0dDbQ/ldxtp0fH9VJKTIDv5d6w\
    PF6qOGTwjjSw74h+bF0kJWFA+obc+SfL3AzBLLspekhJ4ZLA3DM2atJiW3Wmfhn1YU8PyCAsA/s+oCQaWN5W8GJTYorB/vf9fQYIfNYAJbGAW96dp1coSHdCAIQ7F89Skjiic4NV9QYv5VLn+xMhHBz+hpIU4JE94q3G8ke9BYG1URi2ynkl+7lz4hz2iYPUUjNMXSPQ\
    UR3HDreiZzhKMoBAX+/vc8o9Za4Vw4UOCmAp21fqA7xTXUk6Ily5ZCNt/LZuMyWLgaTjuyoDFc1ajjOdw4xMZwswa0vo0TcVpNsUBPFG7juUrAFWXaq/fFZBsDUEYsSKLErygU25Rx4GlRlH6dwbC2ek/POkyVxiY1rkgLWpTlQz6LeEkgLgqfb4gAIePgdUnU23T1FS\
    PKLVWbunm8/rxtjbYOl2UuXU//PKeGFRfYWlyN5ZG1TjpWJskTT7z6VTUgJs53/JPqCIZmbDLPxlaaekAqg5cipuqYJE9/lDqO9opmQn0BaQOkFQEFPCMqtk4NgSFfVqoI6VGR8/e5MSAjRfGbjfoJFWtxlkdWBZqI2iZC/w+6a3L2XqPZwsWPkGpcjmyRtSop3lO8LG\
    YqdKxC11WiUlLOG91le3hSvCmLLjIFqOBVNyFNj/Ws9XhQpibmFiXvOopqR1RDtfr23t/FHd+eBQiCURbOtOA3V1PgMRZb4jdL0oJ9fKgxcUYZRVxdCoyQ2x72/hkkFKOoEj3u5ji3lpR4Oq6w/Xb1HSBfQ1FU/v0mmUmXZhq3XmkdxS30gsHsMLrHDHTEtjHG3w6A93\
    p6QbqNwct6ZOEaYig4nZt5FNVQ/QcaExKUNBpBomZtc7SynpB66uapj0oNxf2U3XxbE6x1PA+Vf0nqpSzjnD2hnz/6DkPvDe+RC+VoMbp1WdZ5o8mLtyrp02JMd1p+l1Mlezk6QtRFg+adwbdEJQSDpiqnLBti7GPXm7mRtzyCslxVNUNx5ikudW+TM35rAlvqm2VHXj\
    5cEQ/QZ/Ym7MIXRHTNtVdedPMJ03Z09l7soh+6XtPdPKxrronJ7v5NiSvLQIifYG1bn0R1ZYdqnLh5czM+agHRJ023gY96kyP95Ww9yVw/h5AZG/Jjq8jt79P69jEYvAiO9Ed1+5jnRnAk7iDBc6mBtzWHBtx4Zq1Y3ZyghD5x4wNx7RadOW0xlJqhunM8XHXWBrl8Ih\
    eXJeVH/5xP8qvsjpykDXIr3eZSTtKskTJ3ExXzYxN+aQucvqUaWRcs+qkifP/pS5KwevGPrnHL048p2ktb+N5Y7OOFoyWmlmzy2C0nF8uP0Sc2MOb92eXRCvunF1PMTDn19jbswhakl71UeqG1Om8+TWMObGHBJudh7rVe0gJwzi1/kzmbtyWD132ZVZOh9VZ4crtshl\
    eTbugf1FbLxPR6+hY5814VnDlGzl2DC6GkhsEyp5qWovU91MbKqTM9X/ArCh2Bk=";
const HI: &str = "\
    eNqFmHtQlFUYh39nFxdUNEJRtALLAq+lpaZTJmpq5g1vIKAIqIiEBxNExCS8oea9NEknOVZecvCSjqtDqdQQMGJCOqNhqJh4z2NqXtD0dPwP/vB9v5n9Z7/9nm/2mX3Peb5N7RM7SDQCHBVikgdQ4+fd033NsyHg5wcgAkgJnu/hCTidDo97f99ydgU64OkxYmD//kPT\
    pyC8d1i/+KmprXzsewIOYKYAjnjBBX9MjE2NbWc/s7Ty0dNLjHLUvhFmeftAL1weU+VchWccXvbV2v+B17POI/KXEqPs6SBXEeQShhXyKcnKPTTRKPs9uu2phF7GsLIySdabLxwwyh9IbhkOuYphFcwhWSUnMo1qBTQ7fRX6C84XzcJJp1FtgGHT4yDXcb4+IVkf5j40\
    qhMwvigdej3nazbJ2r5quVHdAZe8A7mR85VBsqoqUo0KAcIazIfexPmiWaGuLKM+AJ77xgtyM+drFsl67EwwKhQIbOYLvY3zlU6yulR0MCqyzji1/qkYMo9TN5PElqZ9a1QM0CszGHoXp45mOVPOGpUAxJ/Mg9zLqUsjWQH36xs1DUiLc0O7OXUzSNaogEKj0oE3jvSE\
    zOd8pZKsjDabjcqyU7U9DPog54tmwXeNUYuBlY4zkD9zvlJIVkJaqVH28lx3MXQh52s6yfr1RHOjcoCigMGQJZyvj0mW9/eTjVLA4bO3oUs5XzSrMK+lUduAS2mzIMs4X9NI1oqLF4zaU2ecurXqAX2cU5dMYmu8bxh1ANiVeAXyJKdOkqy9/ZoaVWB30cY50BWcOpq1\
    AweNKgG2bGkCeYZTN5X+2dYbbVQ54PatD13F+UoiWZP7DTbqD+Bm/jzIas7XRyTLoyLbqCrgy4x3oS9zvmjW0cpHRl0Byo7vh7zO+UokWX9dW2/UP8C5+B3QmvM1hWRtc4Yb9QDIPhYEeZvzlUCy9i2yO51NuLdfbg99l/NFs8oO/mBUA1F7nBYnJ0LWcOom0yv31C02\
    0AQye+ZD/8epi6dHsyTDBppA8NrOkFjGqJtEsi7kn7aBJhA9eiW0k2GBZrU/vNUGmoDnYw9IT4YVMpFkxd6LtoEm0HxgAHQDhpU1gWTNrWlrA01g6Pm1kI05X3F0Zewut4EmELDwIvTznC+adWlAmQ00gQEdJaQf5yuWZA3qE2wDTSD8q1Rof85XDMmalzPBqDECjTsb\
    yBc5X+NJ1rHj/xoVV2ecXL89hA7k1NFY16klNtAEXo84YvcLTl00ycqevc8GmsB7N8qhgzh14+jV9vN0G2jC7gZRkO04dWPp1fa7FjbQBDa+1gm6I+eLZuVsbGMDTaB4+Y+QnTlfUSQrr+yoDTSBUz02QXfhfEWSLJHoYwNNYMXqdpDdOV8R9LOmT4wNNIH7w9dAv8P5\
    olnwe8kGmsDOmkDIXpyvMfSz5thqo3YLHBpSD7oP5yucZEVc/tOo/DrjVNy3L2R/Tl0YiW2y8xUbaAL75z6BHsipo1mNri+1gSag286AHMKpG02ylLYrUbnAk6+ToUM5daPov1uyV9tAE9jatRpyFOdrJMnq0TLKBprA2buR0OGcL5p1KzDIBprAonG/Q0ZxvkaQrHNt\
    B9hAE1h3tRQ6mvM1nGStLfjMBprAsd4hkHGcr1CS5ZfktoHmwM3dWdCTOF80KzlskVFeDrj9G0JO4XwNo5fr8/Y5zNdRe5w2lFZDJ3HqhtLx8n6RDTQHjMd6yGmcuiEka8My2EBzILvwVegUTh3NGrlkjg00B84l7YKcyakbTLJaFCww6i0HXE1ryavMXQidwckbRNdt\
    2Z3/AUpDHao=";
const TOP: &str = "\
    eNqd1l9I01EUB/DvNtlmrjILWRE2MEowqwcTC6ppNPqL1sN+gwi3FSOjbiFD10tIfyijPz5EllAehGBFUPQwImENiQkRRa1ms832EIVhF8oQiuL0881Xz4H7crmHz+XCl3uizaHdlvmANYcuC9Be5+r7Vu4oA9aZCz1AX1mgxAHYbNaS6ckftg3AGszU/p0+X0NNNYwm\
    //bI8ain3NyzwApoc11fBDvcOByKhirMM/9CR2ZamKyzIRzoOQd9/kqwaIs7MLdyASmnfYsHcy1vRyuTE1hlT0P1Cu3gJ5Fd27+JyXynhsd56H6hnRoX2WfufWdyAyeWGVB3hbZHZj/x5ZjMtsqxCeiHQru7ILJH62NMNUBLRxjqqdAu5kV2ZridaT3Qlo5BPxfaXpk9\
    dXUbUyNgV1NQr4U2fRTZL/dtZPIC/nlnoXPSfMvsll+7mHYACwedUJ+l+R4T2WsjtUytwIrKCmgtzXdOZDctucQUAHzJW1C/pfmW2VUDr5iCwNbTq6Ftl4X5/iCy422LmczfJZJ9ALVAaBdHRfa1kaNMJ4HOcALaLbS9MtsVXsoUM7/pF5uhqoU2ZUX2jb8rmbqB7H0/\
    dJ3QhsweSP5humi+vbUA1Si0g+9F9sHS20y95h0SI9DNQjv1TmQX6pNMN4F01R6ovULbI7OdAYOJgGfjP6ENab4zIvvrZIYpDnzpPAUVlub7rchGPsv0CJgePgR9TJpvmV16x8k0ZI7Ly2cNzBODCaguadjfiC6SuGD8B7veD5M=";
const MONO: &str = "\
    eNorcUr0ZuRlYGDyPRjLwMDgyMXC2ezPzs3AcBrIY1BnYCi7ZMnCzsDAzMzE8u3NR2ZTBgYdkAxDkKebm3EqC0O4Y5hrWm6JggBQjBEIG3YzMDQYMTEwM0gwpCSWJPID1WRsSgBp+b+ACdkiBj0WfvZ3rc4eBg4KDiD5FMOW/ws4GBjU2I6xWy1GiMttBYoDzTfbdIe9\
    7QBC/P6tVf8XSDAw5EuFs1+6ixAvun38/wIFBgaxWy/Z5X4jxLOs2v8v0GBg8C9KYs+ScEKotzz2f4EBA0P8sQr2baYIcdZTV/8vsGBgYMv7zM4UjBBP2/Hy/wJnBgYWZM/s5fnMoG4RoG6xQN3ig7qFg4aFDlclAAVvV7E=";
const LOW: &str = "\
    eNorcUr0ZuRlYGA6K6jNwKDwmplD31GLnZuBQYePgYFBjYEh+8NSFnYGBmZmJpZvbz4ymwJlGEAgyNPNbVMEI0O4Y5hrWm6JggBQjJGBiUEpjIHBZQ3QQAYOhpTEksQ+oBrT3liQlv8LmJAtYuD/dZah+cDLl/P9/n/54r/8fwnYYAcw2cCABBgZ0AATEpsFTHIgiQig\
    K1dwQLD/NR3QObts85S5acFmc5dOWaa5FF07mnVMMCsYMB0GBBsIa8dwLJJJG9CMQzeJgHbyHYJVO4pDsGo3KJKo+L8AaI0a2zGV5sb/Jb+WL6+3+nv5sjxS+CugR4ADprsZcToNzZ8cSHG6M0HBN9jrZua0tMuRXpmzfG9mItvBgWYKNyq3AS1hKOB0IsQkDO04k5gC\
    Nu1oDsGvnYEkf6CaRLw/EkoqRP8vAGox23THo5nBFhht9nP/ATPgPCb0yMAVA9hcTGwEI8xs0JEwSV0eOcs3XdP67LIcK29jrGnBASOVM6I7QgdPyeCAEWyMePygQ1g7BQ4hpJ00h2Bolwjm7vy/QIKBIV8qPK/5gL8/LGOqI1nhgKf0wB9fmEkanslXK0w4dwkYgzcz\
    zVLBmVKIpCJpJBetPPfnVP5fAAxHsVsvJzUf+AKtB+urqpDinvKIwkhqkHQwoYlhqYmvJjQbLgVGHzuWoMCsCBgSGNEtwB2SWIINUzu+KMUT6hCTBIhLEUT5A3fSxHRIA6OT+YX/CzQYGPyLkraBmzHz/r38Asp56DkXS1uGCaczsbZlFDBKg7KmxpvANkwmsA3zxmT2\
    ppc6rFQohEZkYcpz1hmYCw0YGOKPVdxpZoDXiX711Gy54Ko3o5oYZqOUn1IE8gTDASZ0gzASKoXa8WXOA2jGKeDLr1R1CDbtDBKL04EtGgsGBra8zwxNDlZ/l1+2BzZrYC0azOghungksZp8oMyxYcolk6XQPDll2c0pTJR7D9lpVI0m2qUXgv4gmF4aGFduTf6/wBkY\
    qci9RSPrH0JAICwsLAgB2QwvAPIz+to=";
const SIX: &str = "\
    eNorcUr0ZuRlYGDhLRBnYGBw5NKKaHzDzs3A4ATkMbgwMBQdesPCzsDAzMzE8u3NR2ZTBgYdkAxDkKebm0oqC0O4Y5hrWm6JggBQjJGBjaFhN5BxioOBh0GAISWxJJEBqMbKeiZIy/8FTMgWMUyNsuv24FBKDZrIKCng1MTMCJRmOAE0hcGBwUEeKNIAYjNMa2Bo4FFg\
    YDiQ8vb/AqDL7ushmVEVnA0zg10YZsYKfUaGHd4MDoayMDPUXjI0GFgxMGQe3AwAIToxNg==";
const MPC: &str = "\
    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";
