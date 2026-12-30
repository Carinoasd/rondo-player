//! 音量平衡：量測和 ffmpeg 比對，關閉時的輸出與原本逐位元相同，背景分析可以中斷再接著做。
mod common;
use rondo_core::db::Db;
use rondo_core::library as lib;
use rondo_core::loudness::{self, measure, Around, Desk, Level, Loudness, Mode, Pace, Stop};
use rondo_core::tags;
use rondo_core::wave::{Got, CELLS};
use rusqlite::params;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::time::sleep;

const GO: fn() -> Pace = || Pace::Go(1e12);

fn ffmpeg(args: &[&str]) -> String {
    let o = Command::new("ffmpeg").args(["-hide_banner", "-nostats", "-y"]).args(args).stdin(Stdio::null()).output().unwrap();
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    String::from_utf8_lossy(&o.stderr).into_owned()
}

/// ffmpeg 的 ebur128 量到的響度與真實峰值（dBFS）。
fn reference(file: &Path, before: &str) -> (f64, f64) {
    let text = ffmpeg(&["-i", file.to_str().unwrap(), "-af", &format!("{before}ebur128=peak=true"), "-f", "null", "-"]);
    let sum = &text[text.rfind("Summary:").unwrap()..];
    let n = |k: &str| sum.split(k).nth(1).unwrap().split_whitespace().next().unwrap().parse::<f64>().unwrap_or(f64::NEG_INFINITY);
    (n("I:"), n("Peak:"))
}

/// 有大小起伏的假音樂：雜訊加上忽大忽小的和弦。
const MUSIC: &str = "aevalsrc=exprs='(0.05+0.4*between(mod(t,7),2,5))*(sin(2*PI*110*t)+0.5*sin(2*PI*880*t)+0.3*sin(2*PI*3520*t))/2+0.05*(random(0)-0.5)|(0.04+0.3*between(mod(t,5),1,3))*(sin(2*PI*146*t)+0.6*sin(2*PI*5000*t))/2+0.05*(random(1)-0.5)'";

fn music(to: &Path, rate: u32, seconds: u32, extra: &[&str]) {
    let src = format!("{MUSIC}:s={rate}:d={seconds}");
    let mut a = vec!["-f", "lavfi", "-i", &src];
    a.extend(extra);
    a.push(to.to_str().unwrap());
    ffmpeg(&a);
}

/// 把聲音轉成 DSD64：二階雜訊整形，只為了測試。
fn dsf(to: &Path, seconds: f64, level: f64) {
    let (rate, block) = (2_822_400f64, 4096usize);
    let n = (rate * seconds / 8.0) as usize;
    let (mut a, mut b) = (0f64, 0f64);
    let mut data: Vec<u8> = (0..n).map(|i| (0..8).fold(0u8, |byte, k| {
        let x = level * ((i * 8 + k) as f64 / rate * 1000.0 * 2.0 * std::f64::consts::PI).sin();
        let y = if b >= 0.0 { 1.0 } else { -1.0 };
        a += x - y;
        b += a - y;
        byte | u8::from(y > 0.0) << k
    })).collect();
    data.resize(n.div_ceil(block) * block, 0x69);
    let mut f = Vec::new();
    f.extend_from_slice(b"DSD ");
    [28u64, 28 + 52 + 12 + data.len() as u64, 0].iter().for_each(|x| f.extend_from_slice(&x.to_le_bytes()));
    f.extend_from_slice(b"fmt ");
    f.extend_from_slice(&52u64.to_le_bytes());
    [1, 0, 1, 1, rate as u32, 1].iter().for_each(|x: &u32| f.extend_from_slice(&x.to_le_bytes()));
    f.extend_from_slice(&((n * 8) as u64).to_le_bytes());
    [4096u32, 0].iter().for_each(|x| f.extend_from_slice(&x.to_le_bytes()));
    f.extend_from_slice(b"data");
    f.extend_from_slice(&(12 + data.len() as u64).to_le_bytes());
    f.extend(data);
    fs::write(to, f).unwrap();
}

#[tokio::test]
async fn agrees_with_ffmpeg() {
    let Some(mpv) = common::mpv() else { return };
    let tmp = tempfile::Builder::new().prefix("音 量").tempdir().unwrap();
    let cases: [(&str, u32, &[&str]); 9] = [
        ("cd.flac", 44100, &["-sample_fmt", "s16"]), ("hi.flac", 96000, &["-sample_fmt", "s32"]), ("top.flac", 192_000, &["-sample_fmt", "s32"]),
        ("48.wav", 48000, &[]), ("low.wav", 22050, &[]), ("lossy.mp3", 44100, &["-b:a", "192k"]), ("aac.m4a", 44100, &["-b:a", "192k"]),
        ("mono.flac", 44100, &["-ac", "1"]), ("loud.flac", 44100, &["-af", "volume=9dB"]),
    ];
    for (name, rate, extra) in cases {
        let f = tmp.path().join(name);
        music(&f, rate, 15, extra);
        let got = measure(&mpv, &f, 15.0, None, &GO).await.unwrap();
        let (lufs, peak) = reference(&f, "");
        let (l, p) = (got.lufs.unwrap(), 20.0 * got.peak.log10());
        println!("{name}：{l:.2} LUFS（ffmpeg {lufs}），峰值 {p:.2} dB（ffmpeg {peak}）");
        assert!((l - lufs).abs() < 0.2, "{name}：{l} 與 {lufs}");
        assert!((p - peak).abs() < 0.3, "{name} 峰值：{p} 與 {peak}");
        // 套用之後再量一次：接近目標，而且沒有超過滿刻度
        let gain = (loudness::TARGET - l).min(-p);
        let (after, top) = reference(&f, &format!("volume={gain}dB:precision=double,"));
        assert!(top <= 0.3 && (after - (lufs + gain)).abs() < 0.2, "{name}：{after} {top}");
    }
    // DSD：標準定義在 48 kHz，聽不到的整形雜訊不算
    let f = tmp.path().join("sacd.dsf");
    dsf(&f, 4.0, 0.25);
    let got = measure(&mpv, &f, 4.0, None, &GO).await.unwrap();
    let (lufs, _) = reference(&f, "aresample=48000,");
    println!("DSD：{:.2} LUFS（ffmpeg {lufs}）", got.lufs.unwrap());
    assert!((got.lufs.unwrap() - lufs).abs() < 0.5, "{got:?} {lufs}", got = got.lufs);
}

#[tokio::test]
async fn silent_short_and_broken_files() {
    let Some(mpv) = common::mpv() else { return };
    let tmp = tempfile::tempdir().unwrap();
    let f = |n: &str| tmp.path().join(n);
    ffmpeg(&["-f", "lavfi", "-i", "anullsrc=r=44100:cl=stereo", "-t", "3", f("quiet.flac").to_str().unwrap()]);
    let q = measure(&mpv, &f("quiet.flac"), 3.0, None, &GO).await.unwrap();
    assert_eq!((q.lufs, q.peak), (None, 0.0));
    // 0.01 秒的 FLAC 連 mpv 自己都放不出聲音，WAV 可以
    for (name, t) in [("tiny.wav", "0.01"), ("tiny.flac", "0.01"), ("short.flac", "0.3")] {
        ffmpeg(&["-f", "lavfi", "-i", "sine=f=1000:r=44100", "-t", t, f(name).to_str().unwrap()]);
        let m = match measure(&mpv, &f(name), 0.0, None, &GO).await {
            Err(Stop::Bad(_)) if name == "tiny.flac" => continue,
            m => m.unwrap(),
        };
        assert!(m.lufs.is_none() && m.peak > 0.05, "{name}：{:?} {}", m.lufs, m.peak);
    }
    fs::write(f("noise.flac"), (0..50_000u32).map(|i| (i.wrapping_mul(2_654_435_761) >> 13) as u8).collect::<Vec<_>>()).unwrap();
    fs::write(f("empty.flac"), "").unwrap();
    fs::write(f("list.flac"), "#EXTM3U\nhttp://127.0.0.1:9/x\n").unwrap();
    for n in ["noise.flac", "empty.flac", "list.flac"] {
        assert!(matches!(measure(&mpv, &f(n), 0.0, None, &GO).await, Err(Stop::Bad(_))), "{n}");
    }
    // 只剩前半段：量得到的部分照量，不會卡住
    music(&f("whole.flac"), 44100, 10, &[]);
    let b = fs::read(f("whole.flac")).unwrap();
    fs::write(f("half.flac"), &b[..b.len() / 2]).unwrap();
    assert!(measure(&mpv, &f("half.flac"), 10.0, None, &GO).await.unwrap().lufs.is_some());
    // 解碼程式不見了不是檔案的錯
    assert!(matches!(measure(&f("沒有 mpv"), &f("whole.flac"), 10.0, None, &GO).await, Err(Stop::Tool(_))));
}

/// 中途換格式的檔（接起來的 MP3，或壞掉的地方剛好像另一種格式）：mpv 會在管道裡再寫一次檔頭，不能當成聲音。
#[tokio::test]
async fn format_changes_midway() {
    let Some(mpv) = common::mpv() else { return };
    let tmp = tempfile::tempdir().unwrap();
    let f = |n: &str| tmp.path().join(n);
    let part = |name: &str, rate, extra: &[&str]| {
        music(&f(name), rate, 6, &[&["-write_xing", "0", "-id3v2_version", "0"][..], extra].concat());
        fs::read(f(name)).unwrap()
    };
    let (mono, stereo, other) = (part("單.mp3", 44100, &["-ac", "1"]), part("雙.mp3", 44100, &[]), part("48.mp3", 48000, &[]));
    for (name, parts) in [("單到雙.mp3", [&mono, &stereo]), ("雙到單.mp3", [&stereo, &mono]), ("44到48.mp3", [&stereo, &other]), ("48到44.mp3", [&other, &stereo])] {
        fs::write(f(name), parts.map(|p| &p[..]).concat()).unwrap();
        let m = measure(&mpv, &f(name), 12.0, None, &GO).await.unwrap();
        println!("{name}：{:?} LUFS，峰值 {}", m.lufs, m.peak);
        // 兩段分開量都在 -16 到 -20 左右；先單聲道的那種，後半會先混成單聲道
        assert!((-21.0..-15.0).contains(&m.lufs.unwrap()) && (0.38..0.55).contains(&m.peak), "{name}：{:?} {}", m.lufs, m.peak);
        assert!(m.wave.chunks(CELLS / 2).all(|half| half.iter().filter(|x| **x > 20).count() > 100), "{name}：{:?}", m.wave);
    }
}

/// 大到不可能是音樂的，是解壞了，不能存成結果；真的很大聲的照量。
#[tokio::test]
async fn absurd_peaks_are_not_results() {
    let Some(mpv) = common::mpv() else { return };
    let tmp = tempfile::tempdir().unwrap();
    let f = tmp.path().join("a.wav");
    let (square, song) = ("aevalsrc=exprs='sgn(sin(2*PI*1000*t))|sgn(sin(2*PI*1000*t))':s=44100:d=3", format!("{MUSIC}:s=44100:d=6"));
    // 滿刻度的方波、沒有壓過的浮點檔：響度都高於 0 LUFS
    for (src, volume) in [(square, 0), (square, 12), (&song[..], 30)] {
        ffmpeg(&["-f", "lavfi", "-i", src, "-af", &format!("volume={volume}dB"), "-c:a", "pcm_f32le", f.to_str().unwrap()]);
        let m = measure(&mpv, &f, 0.0, None, &GO).await.unwrap();
        println!("加 {volume} dB：{:?} LUFS，峰值 {}", m.lufs, m.peak);
        assert!(m.lufs > Some(0.0), "{volume}：{:?} {}", m.lufs, m.peak);
    }
    ffmpeg(&["-f", "lavfi", "-i", square, "-af", "volume=60dB", "-c:a", "pcm_f32le", f.to_str().unwrap()]);
    assert!(matches!(measure(&mpv, &f, 0.0, None, &GO).await, Err(Stop::Bad(_))));
}

#[tokio::test]
async fn gives_way_and_respects_the_limit() {
    let Some(mpv) = common::mpv() else { return };
    let tmp = tempfile::tempdir().unwrap();
    let f = tmp.path().join("a.wav");
    music(&f, 44100, 30, &[]);
    let size = fs::metadata(&f).unwrap().len() as f64;
    let t = Instant::now();
    measure(&mpv, &f, 30.0, None, &move || Pace::Go(size)).await.unwrap();
    // 上限放寬：機器忙的時候光是啟動 mpv 就要好幾秒
    assert!((0.8..30.0).contains(&t.elapsed().as_secs_f64()), "應該至少花一秒左右：{:?}", t.elapsed());
    let t = Instant::now();
    assert_eq!(measure(&mpv, &f, 30.0, None, &|| Pace::Stop).await, Err(Stop::Yield));
    assert!((4.5..8.0).contains(&t.elapsed().as_secs_f64()), "停太久要放開檔案：{:?}", t.elapsed());
    assert_eq!(measure(&mpv, &f, 30.0, None, &|| Pace::Quit).await, Err(Stop::Yield));
}

#[test]
fn reads_existing_tags() {
    if !common::has_ffmpeg() { return }
    let tmp = tempfile::tempdir().unwrap();
    let rg = ["-metadata", "REPLAYGAIN_TRACK_GAIN=-7.25 dB", "-metadata", "replaygain_track_peak=0.987654", "-metadata", "REPLAYGAIN_ALBUM_GAIN=+1.5 dB", "-metadata", "REPLAYGAIN_ALBUM_PEAK=1.01"];
    let make = |name: &str, tail: &[&str]| {
        let f = tmp.path().join(name);
        let mut a = vec!["-f", "lavfi", "-i", "sine=d=1:r=48000"];
        a.extend(tail);
        a.push(f.to_str().unwrap());
        ffmpeg(&a);
        tags::gains(&f)
    };
    let want = (Some(-7.25), Some(0.987654), Some(1.5), Some(1.01));
    let parts = |g: tags::Gains| (g.track, g.track_peak, g.album, g.album_peak);
    for name in ["a.flac", "a.mp3", "a.ogg", "a.wv", "a.aiff"] {
        let mut tail = rg.to_vec();
        if name == "a.aiff" { tail.extend(["-write_id3v2", "1"]) }
        assert_eq!(parts(make(name, &tail)), want, "{name}");
    }
    let r128 = ["-c:a", "libopus", "-metadata", "R128_TRACK_GAIN=-1280", "-metadata", "R128_ALBUM_GAIN=256"];
    assert_eq!(parts(make("a.opus", &r128)), (Some(0.0), None, Some(6.0), None));
    // 看不懂或離譜的數字當作沒有
    let bad = make("b.flac", &["-metadata", "REPLAYGAIN_TRACK_GAIN=很大聲", "-metadata", "REPLAYGAIN_TRACK_PEAK=nan", "-metadata", "REPLAYGAIN_ALBUM_GAIN=900 dB", "-metadata", "REPLAYGAIN_ALBUM_PEAK=-1"]);
    assert_eq!(parts(bad), (None, None, None, None));
    // 不可能是音樂的也不採用（寫壞的、寫成百分比的）；最吵與最安靜的歌都在範圍內
    for (gain, peak, want) in [("-45.00 dB", "98.0", (None, None)), ("+64.82 dB", "0.000000", (None, None)), ("-28.00 dB", "3.6", (Some(-28.0), Some(3.6))), ("+29.50 dB", "0.0009", (Some(29.5), Some(0.0009)))] {
        let tail = [("TRACK_GAIN", gain), ("TRACK_PEAK", peak), ("ALBUM_GAIN", gain), ("ALBUM_PEAK", peak)].map(|(k, v)| format!("REPLAYGAIN_{k}={v}"));
        let tail: Vec<&str> = tail.iter().flat_map(|t| ["-metadata", t]).collect();
        assert_eq!(parts(make("c.flac", &tail)), (want.0, want.1, want.0, want.1), "{gain} {peak}");
    }
    let r128 = ["-c:a", "libopus", "-metadata", "R128_TRACK_GAIN=-25600", "-metadata", "R128_ALBUM_GAIN=32767"];
    assert_eq!(parts(make("b.opus", &r128)), (None, None, None, None));
    // m4a 的自訂欄位 ffmpeg 寫不出來，自己接上
    let f = tmp.path().join("a.m4a");
    ffmpeg(&["-f", "lavfi", "-i", "sine=d=1", "-metadata", "title=x", f.to_str().unwrap()]);
    let mut b = fs::read(&f).unwrap();
    let atom = |name: &[u8; 4], body: &[u8]| [&(body.len() as u32 + 8).to_be_bytes()[..], name, body].concat();
    let own = |k: &str, v: &str| atom(b"----", &[atom(b"mean", b"\0\0\0\0com.apple.iTunes"), atom(b"name", &[b"\0\0\0\0", k.as_bytes()].concat()), atom(b"data", &[&[0, 0, 0, 1, 0, 0, 0, 0], v.as_bytes()].concat())].concat());
    let add = [own("replaygain_track_gain", "-3.00 dB"), own("OTHER", "x"), own("replaygain_track_peak", "0.5")].concat();
    for name in [b"ilst", b"meta", b"udta", b"moov"] {
        let at = b.windows(4).rposition(|w| w == name).unwrap() - 4;
        let n = u32::from_be_bytes(b[at..at + 4].try_into().unwrap());
        if name == b"ilst" {
            b.splice(at + n as usize..at + n as usize, add.iter().copied());
        }
        b[at..at + 4].copy_from_slice(&(n + add.len() as u32).to_be_bytes());
    }
    fs::write(&f, b).unwrap();
    assert_eq!(parts(tags::gains(&f)), (Some(-3.0), Some(0.5), None, None));
    assert_eq!(tags::read(&f)["title"], "x");
}

// ---------- 背景分析 ----------

struct Test {
    pace: Arc<Mutex<Pace>>,
    done: Arc<AtomicUsize>,
    soon: Vec<i64>,
    asked: Arc<AtomicUsize>,
    spare: Arc<Mutex<Pace>>,
    waved: Arc<Mutex<Vec<i64>>>,
}

impl Desk for Test {
    fn pace(&self, urgent: bool) -> Pace {
        let p = *self.pace.lock().unwrap();
        if urgent && p == Pace::Stop { Pace::Go(1e12) } else { p }
    }
    fn upcoming(&self) -> Vec<i64> {
        self.asked.fetch_add(1, Ordering::SeqCst);
        self.soon.clone()
    }
    fn changed(&self, done: bool) { self.done.fetch_add(usize::from(done), Ordering::SeqCst); }
    fn spare(&self) -> Pace { *self.spare.lock().unwrap() }
    fn waved(&self, id: i64) { self.waved.lock().unwrap().push(id) }
}

#[cfg_attr(not(unix), allow(dead_code))]
struct Lab {
    db: Arc<Db>,
    loud: Arc<Loudness>,
    pace: Arc<Mutex<Pace>>,
    done: Arc<AtomicUsize>,
    asked: Arc<AtomicUsize>,
    spare: Arc<Mutex<Pace>>,
    waved: Arc<Mutex<Vec<i64>>>,
}

impl Lab {
    async fn new(dir: &Path, mpv: &Path, pace: Pace, soon: Vec<i64>) -> Self {
        let db = Arc::new(Db::open(dir.join("library.db")).unwrap());
        let loud = Loudness::open(db.clone(), mpv.into()).unwrap();
        let (pace, done, asked) = (Arc::new(Mutex::new(pace)), Arc::new(AtomicUsize::new(0)), Arc::new(AtomicUsize::new(0)));
        let (spare, waved) = (Arc::new(Mutex::new(Pace::Stop)), Arc::new(Mutex::new(Vec::new())));
        loud.start(Box::new(Test { pace: pace.clone(), done: done.clone(), soon, asked: asked.clone(), spare: spare.clone(), waved: waved.clone() }));
        Self { db, loud, pace, done, asked, spare, waved }
    }

    fn rows(&self) -> i64 {
        self.db.read(|db| db.query_row("SELECT COUNT(*) FROM au_loud", [], |r| r.get(0)).map_err(|e| e.to_string())).unwrap()
    }

    async fn until(&self, what: &str, f: impl Fn(&Self) -> bool) {
        let end = Instant::now() + Duration::from_secs(20);
        while !f(self) {
            assert!(Instant::now() < end, "等不到「{what}」：{}", self.loud.status());
            sleep(Duration::from_millis(20)).await;
        }
    }
}

fn library(dir: &Path, n: usize) -> PathBuf {
    let music_dir = dir.join("音樂");
    fs::create_dir_all(music_dir.join("甲")).unwrap();
    for i in 1..=n {
        let gain = format!("volume=-{}dB", i * 3);
        music(&music_dir.join(format!("甲/{i:02} 曲.flac")), 44100, 4, &["-af", &gain, "-metadata", "album=甲", "-metadata", &format!("track={i}"), "-metadata", &format!("title=曲{i}")]);
    }
    rescan(dir);
    music_dir
}

fn rescan(dir: &Path) {
    fs::create_dir_all(dir.join("covers")).unwrap();
    lib::scan(&dir.join("library.db"), &dir.join("covers"), &[dir.join("音樂").to_str().unwrap().to_string()], &|_, _, _| {}, None).unwrap();
}

#[tokio::test]
async fn resumes_without_doing_anything_twice() {
    let Some(mpv) = common::mpv() else { return };
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    let songs = library(dir, 5);
    let hash = |d: &Path| { let mut v: Vec<_> = fs::read_dir(d.join("甲")).unwrap().flatten().map(|e| (e.path(), fs::read(e.path()).unwrap(), e.metadata().unwrap().modified().unwrap())).collect(); v.sort(); v };
    let before = hash(&songs);
    {
        let lab = Lab::new(dir, &mpv, Pace::Go(1e12), vec![]).await;
        // 預設關閉：什麼都不做
        sleep(Duration::from_millis(400)).await;
        assert_eq!((lab.rows(), lab.loud.mode()), (0, Mode::Off));
        lab.loud.set(Some(Mode::Track), None).await.unwrap();
        lab.until("兩首", |l| l.rows() >= 2).await;
        // 播放中、掃描中：停下來
        *lab.pace.lock().unwrap() = Pace::Stop;
        sleep(Duration::from_millis(300)).await;
        let n = lab.rows();
        sleep(Duration::from_millis(500)).await;
        assert!(lab.rows() == n && n < 5, "{n}");
        // 分析到一半關掉程式
        *lab.pace.lock().unwrap() = Pace::Go(100_000.0);
        lab.until("正在分析", |l| l.loud.status()["running"] == true).await;
        lab.loud.stop();
    }
    let lab = Lab::new(dir, &mpv, Pace::Go(1e12), vec![]).await;
    let had = lab.rows() as usize;
    assert_eq!(lab.loud.mode(), Mode::Track, "設定要記得");
    lab.until("全部", |l| l.loud.status()["done"] == 5).await;
    assert_eq!(lab.done.load(Ordering::SeqCst), 5 - had, "分析過的不重做");
    // 沒有變動就不再分析；換了內容的只重做那一首
    rescan(dir);
    lab.loud.rescanned();
    sleep(Duration::from_millis(400)).await;
    assert_eq!(lab.done.load(Ordering::SeqCst), 5 - had);
    assert_eq!(hash(&songs), before, "音檔不能被動到");
    fs::write(songs.join("甲/03 曲.flac"), "壞掉了").unwrap();
    rescan(dir);
    lab.loud.rescanned();
    lab.until("重做一首", |l| l.done.load(Ordering::SeqCst) == 6 - had && l.loud.status()["failed"] == 1).await;
    // 暫停
    lab.loud.set(None, Some(true)).await.unwrap();
    fs::write(songs.join("甲/04 曲.flac"), "也壞了").unwrap();
    rescan(dir);
    lab.loud.rescanned();
    sleep(Duration::from_millis(400)).await;
    assert_eq!(lab.done.load(Ordering::SeqCst), 6 - had);
    lab.loud.stop();
}

#[tokio::test]
async fn only_the_next_song_while_playing() {
    let Some(mpv) = common::mpv() else { return };
    let tmp = tempfile::tempdir().unwrap();
    library(tmp.path(), 4);
    let lab = Lab::new(tmp.path(), &mpv, Pace::Stop, vec![3]).await;
    lab.loud.set(Some(Mode::Auto), None).await.unwrap();
    lab.until("接下來那首", |l| l.rows() == 1).await;
    sleep(Duration::from_millis(400)).await;
    assert_eq!(lab.rows(), 1);
    lab.loud.stop();
}

/// 舊版存下的離譜數字：不拿來用，也只重量那幾首。怎麼量都離譜的記成失敗，不一直重來。
#[tokio::test]
async fn absurd_rows_are_measured_again() {
    let Some(mpv) = common::mpv() else { return };
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    let songs = library(dir, 4);
    music(&songs.join("甲/05 曲.wav"), 44100, 2, &["-c:a", "pcm_f32le", "-af", "volume=60dB"]);
    rescan(dir);
    type Kept = (String, Option<f64>, Option<f64>, Option<Vec<u8>>, f64);
    let rows = |lab: &Lab| -> Vec<Kept> {
        lab.db.read(|db| db.prepare("SELECT path,lufs,peak,hist,at FROM au_loud ORDER BY path").and_then(|mut q| q.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)))?.collect()).map_err(|e| e.to_string())).unwrap()
    };
    let good = {
        let lab = Lab::new(dir, &mpv, Pace::Go(1e12), vec![]).await;
        lab.loud.set(Some(Mode::Album), None).await.unwrap();
        lab.until("全部", |l| l.loud.status()["done"] == 5 && l.loud.status()["running"] == false).await;
        assert_eq!(lab.loud.status()["failed"], 1);
        let good = rows(&lab);
        lab.db.write(|db| db.execute_batch("UPDATE au_loud SET lufs=29.95,peak=1.537e30 WHERE path LIKE '%02 曲%'; UPDATE au_loud SET lufs=29.95,peak=9e999 WHERE path LIKE '%03 曲%';
            UPDATE au_loud SET lufs=29.95,peak=1.2e4,hist=x'0000',err=NULL WHERE path LIKE '%05 曲%'").map_err(|e| e.to_string())).await.unwrap();
        lab.loud.stop();
        good
    };
    let lab = Lab::new(dir, &mpv, Pace::Stop, vec![]).await;
    let id = lab.db.read(|db| lib::ids(db, "SELECT id FROM tracks ORDER BY path LIMIT 2", vec![])).unwrap();
    for (mode, id) in [(Mode::Album, id[0]), (Mode::Track, id[1])] {
        assert_eq!(lab.db.read(|db| loudness::level(db, mode, Around { prev: None, id, next: None }, None)).unwrap().unwrap().gain(), None, "{mode:?}");
    }
    *lab.pace.lock().unwrap() = Pace::Go(1e12);
    lab.loud.nudge();
    lab.until("補量三首", |l| l.done.load(Ordering::SeqCst) == 3).await;
    sleep(Duration::from_millis(700)).await;
    let s = lab.loud.status();
    assert_eq!((lab.done.load(Ordering::SeqCst), s["done"].as_i64(), s["failed"].as_i64()), (3, Some(5), Some(1)), "量完就停");
    for (new, old) in rows(&lab).iter().zip(&good) {
        let again = ["02", "03", "05"].iter().any(|n| old.0.contains(&format!("{n} 曲")));
        assert!((&new.0, new.1, new.2, &new.3) == (&old.0, old.1, old.2, &old.3) && (new.4 != old.4) == again, "{}：{:?} {:?}", old.0, new.1, new.2);
    }
    lab.loud.stop();
}

/// 以前存下的離譜標籤：量過的改用量到的，沒量過的補量；合理的標籤照用，不重量。
#[tokio::test]
async fn absurd_tags_are_measured_instead() {
    let Some(mpv) = common::mpv() else { return };
    let tmp = tempfile::tempdir().unwrap();
    library(tmp.path(), 4);
    let track = |lab: &Lab| {
        let ids = lab.db.read(|db| lib::ids(db, "SELECT id FROM tracks ORDER BY no", vec![])).unwrap();
        ids.into_iter().map(|id| lab.db.read(|db| loudness::level(db, Mode::Track, Around { prev: None, id, next: None }, None)).unwrap().unwrap().gain()).collect::<Vec<_>>()
    };
    let own = {
        let lab = Lab::new(tmp.path(), &mpv, Pace::Go(1e12), vec![]).await;
        lab.loud.set(Some(Mode::Track), None).await.unwrap();
        lab.until("全部", |l| l.loud.status()["done"] == 4 && l.loud.status()["running"] == false).await;
        lab.loud.stop();
        let own = track(&lab);
        lab.db.write(|db| {
            for (n, gain, peak, measured) in [("01", -45.0, 1.0, true), ("02", -45.0, 1.0, false), ("03", 5.0, 98.0, false), ("04", -8.0, 0.9, false)] {
                db.execute("UPDATE au_loud SET tag_track=?1,tag_track_peak=?2,tag_album=?1,tag_album_peak=?2 WHERE path LIKE ?3", params![gain, peak, format!("%{n} 曲%")]).map_err(|e| e.to_string())?;
                if !measured {
                    db.execute("UPDATE au_loud SET lufs=NULL,peak=NULL,hist=NULL WHERE path LIKE ?", [format!("%{n} 曲%")]).map_err(|e| e.to_string())?;
                }
            }
            Ok(())
        }).await.unwrap();
        own
    };
    let lab = Lab::new(tmp.path(), &mpv, Pace::Go(1e12), vec![]).await;
    lab.until("補量兩首", |l| l.done.load(Ordering::SeqCst) == 2).await;
    sleep(Duration::from_millis(700)).await;
    assert_eq!((lab.done.load(Ordering::SeqCst), lab.loud.status()["done"].as_i64()), (2, Some(4)), "量完就停");
    assert_eq!(track(&lab), [own[0], own[1], own[2], Some(-8.0)]);
    lab.loud.stop();
}

/// 磁碟拔掉、檔案都不在時，不能一直重試把 CPU 吃滿；插回來重新掃描就繼續。
#[tokio::test]
async fn missing_files_do_not_spin() {
    let Some(mpv) = common::mpv() else { return };
    let tmp = tempfile::tempdir().unwrap();
    let songs = library(tmp.path(), 4);
    fs::rename(&songs, tmp.path().join("拔掉")).unwrap();
    for pace in [Pace::Go(1e12), Pace::Stop] {
        let lab = Lab::new(tmp.path(), &mpv, pace, vec![1, 2, 3]).await;
        lab.loud.set(Some(Mode::Auto), None).await.unwrap();
        sleep(Duration::from_millis(500)).await;
        let n = lab.asked.load(Ordering::SeqCst);
        assert!((1..20).contains(&n), "{n}");
        lab.loud.stop();
    }
    fs::rename(tmp.path().join("拔掉"), &songs).unwrap();
    let lab = Lab::new(tmp.path(), &mpv, Pace::Go(1e12), vec![1, 2, 3]).await;
    lab.until("全部", |l| l.rows() == 4).await;
    lab.loud.stop();
}

/// 解碼的程式中途死掉，不能把前半段當成整首的結果。
#[cfg(unix)]
#[tokio::test]
async fn killed_decoder_is_not_a_result() {
    use std::os::unix::fs::PermissionsExt;
    let Some(mpv) = common::mpv() else { return };
    let tmp = tempfile::tempdir().unwrap();
    let (song, fake) = (tmp.path().join("a.flac"), tmp.path().join("mpv"));
    music(&song, 44100, 10, &[]);
    fs::write(&fake, format!("#!/bin/sh\n'{}' \"$@\" | head -c 1000000\nexit 4\n", mpv.display())).unwrap();
    fs::set_permissions(&fake, fs::Permissions::from_mode(0o755)).unwrap();
    assert!(measure(&mpv, &song, 10.0, None, &GO).await.is_ok());
    assert!(matches!(measure(&fake, &song, 10.0, None, &GO).await, Err(Stop::Bad(_))));
}

#[tokio::test]
async fn album_track_and_auto() {
    let Some(mpv) = common::mpv() else { return };
    let tmp = tempfile::tempdir().unwrap();
    library(tmp.path(), 4);
    let lab = Lab::new(tmp.path(), &mpv, Pace::Go(1e12), vec![]).await;
    let ids = lab.db.read(|db| lib::ids(db, "SELECT id FROM tracks ORDER BY no", vec![])).unwrap();
    let get = |mode, prev: Option<usize>, i: usize, next: Option<usize>, last: Option<&Level>| {
        let at = Around { prev: prev.map(|i| ids[i]), id: ids[i], next: next.map(|i| ids[i]) };
        lab.db.read(|db| loudness::level(db, mode, at, last)).unwrap()
    };
    assert_eq!(get(Mode::Off, None, 0, Some(1), None), None);
    // 還沒分析：不加不減
    let none = get(Mode::Album, None, 0, Some(1), None).unwrap();
    assert!(none.db.is_none() && none.album.is_some());
    lab.loud.set(Some(Mode::Album), None).await.unwrap();
    lab.until("全部", |l| l.loud.status()["done"] == 4).await;
    let track: Vec<f64> = (0..4).map(|i| get(Mode::Track, None, i, None, None).unwrap().db.unwrap()).collect();
    assert!(track.windows(2).all(|w| (w[1] - w[0] - 3.0).abs() < 0.2), "{track:?}");
    let album: Vec<Level> = (0..4).map(|i| get(Mode::Album, None, i, None, None).unwrap()).collect();
    assert!(album.iter().all(|a| *a == album[0]) && album[0].db.unwrap() > track[0] && album[0].db.unwrap() < track[3]);
    // 自動：照專輯順序相鄰才算整張連播
    for (prev, i, next, whole) in [(None, 0, Some(1), true), (Some(2), 3, None, true), (Some(3), 0, Some(2), false), (None, 1, None, false), (Some(1), 2, Some(0), true)] {
        assert_eq!(get(Mode::Auto, prev, i, next, None).unwrap().album.is_some(), whole, "{prev:?} {i} {next:?}");
    }
    // 播到一半才分析好：這張專輯接下來仍照開頭的音量
    assert_eq!(get(Mode::Album, Some(0), 1, Some(2), Some(&none)).unwrap(), none);
    assert_eq!(get(Mode::Track, Some(0), 1, Some(2), Some(&none)).unwrap().db, Some(track[1]));
    // 播到一半才多出來、已經量好的那首更大聲：沿用的增益沒有算到它，最多加到它自己的峰值；前後幾首不變
    lab.db.write(|db| db.execute("UPDATE au_loud SET peak=0.98 WHERE path LIKE '%04 曲%'", []).map(drop).map_err(|e| e.to_string())).await.unwrap();
    assert!(album[0].db > Some(1.0), "{:?}", album[0]);
    let late = get(Mode::Album, Some(2), 3, None, Some(&album[2])).unwrap();
    assert_eq!((late.gain(), get(Mode::Album, Some(3), 2, None, Some(&late)).unwrap()), (Some(0.17), album[2].clone()));
    lab.db.write(|db| db.execute("UPDATE au_loud SET tag_album=-2.5,tag_album_peak=0.5,tag_track=?", params![1.0]).map(drop).map_err(|e| e.to_string())).await.unwrap();
    assert_eq!(get(Mode::Album, None, 0, Some(1), None).unwrap().json(), serde_json::json!({"db": -2.5, "by": "album", "from": "tag", "capped": false}));
    // 專輯增益來自 tag 也一樣：開頭是照原音量播的，中途讀到 tag 不能突然變小聲
    assert_eq!(get(Mode::Album, Some(0), 1, Some(2), Some(&none)).unwrap(), none);
    lab.loud.stop();
}

/// 沒分析成功的那首不知道峰值，跟著整張專輯加大就會破音：只有它自己不加，前後幾首照舊。
#[tokio::test]
async fn a_failed_song_is_not_boosted_with_its_album() {
    let Some(mpv) = common::mpv() else { return };
    let tmp = tempfile::tempdir().unwrap();
    library(tmp.path(), 4);
    let lab = Lab::new(tmp.path(), &mpv, Pace::Go(1e12), vec![]).await;
    lab.loud.set(Some(Mode::Album), None).await.unwrap();
    lab.until("全部", |l| l.loud.status()["done"] == 4).await;
    lab.loud.stop();
    let ids = lab.db.read(|db| lib::ids(db, "SELECT id FROM tracks ORDER BY no", vec![])).unwrap();
    let sql = async |s: &'static str| lab.db.write(move |db| db.execute_batch(s).map_err(|e| e.to_string())).await.unwrap();
    // 從第幾首開始接著播到最後，每首的增益
    let play = |mode, from: usize| {
        let mut last: Option<Level> = None;
        (from..4).map(|i| {
            let at = Around { prev: i.checked_sub(1).map(|i| ids[i]), id: ids[i], next: ids.get(i + 1).copied() };
            last = lab.db.read(|db| loudness::level(db, mode, at, last.as_ref())).unwrap();
            last.as_ref().unwrap().gain().unwrap()
        }).collect::<Vec<_>>()
    };
    sql("UPDATE au_loud SET lufs=NULL,peak=NULL,hist=NULL,err='解碼中斷' WHERE path LIKE '%03 曲%'").await;
    for mode in [Mode::Album, Mode::Auto] {
        let g = play(mode, 0)[0];
        assert!(g > 1.0, "這張要加大才測得到：{g}");
        assert_eq!(play(mode, 0), [g, g, 0.0, g], "{mode:?}");
        assert_eq!(play(mode, 2), [0.0, g], "{mode:?}：從它開始播");
        // 標籤寫了它自己的峰值：加到那裡為止
        sql("UPDATE au_loud SET tag_track_peak=0.9 WHERE path LIKE '%03 曲%'").await;
        assert_eq!(play(mode, 0), [g, g, 0.91, g], "{mode:?}");
        sql("UPDATE au_loud SET tag_track_peak=NULL").await;
    }
    // 畫面上看得出少加了；等化器會再加大聲時先扣掉
    let one = lab.db.read(|db| loudness::level(db, Mode::Album, Around { prev: None, id: ids[2], next: None }, None)).unwrap().unwrap();
    assert_eq!(one.json(), serde_json::json!({"db": 0.0, "by": "album", "from": "scan", "capped": true}));
    assert_eq!(Level { over: 2.0, ..one }.gain(), Some(-2.0));
    // 整張都有專輯標籤，卻沒寫峰值
    sql("UPDATE au_loud SET tag_album=3").await;
    assert_eq!(play(Mode::Album, 0), [3.0, 3.0, 0.0, 3.0]);
    // 標籤寫了整張的峰值就相信它；要減的照減
    sql("UPDATE au_loud SET tag_album_peak=0.5").await;
    assert_eq!(play(Mode::Album, 0), [3.0; 4]);
    sql("UPDATE au_loud SET tag_album=-4,tag_album_peak=NULL").await;
    assert_eq!(play(Mode::Album, 0), [-4.0; 4]);
}

/// 沒有專輯標籤、也沒有曲號的散檔，只是放在同一個資料夾：每首各調各的。看得出是一張專輯的照舊一起調。
#[tokio::test]
async fn loose_files_are_not_an_album() {
    let Some(mpv) = common::mpv() else { return };
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    let all = [("散檔", ["夜", "月光", "7 rings", "朝"], false), ("有曲號", ["01 夜", "02 月光", "附錄", "03 朝"], true), ("擷取", ["Track01", "Track02", "Track03", "Track04"], true),
        ("號碼在中間", ["甲 - 01 - 夜", "甲 - 02 - 月光", "甲 - 03 - 虹", "甲 - 04 - 朝"], true), ("唱片", ["A1 夜", "A2 月光", "B1 虹", "B2 朝"], true), ("只有號碼", ["01", "02", "03", "04"], true)];
    for (folder, names, _) in all {
        fs::create_dir_all(dir.join("音樂").join(folder)).unwrap();
        for (i, n) in names.iter().enumerate() {
            music(&dir.join(format!("音樂/{folder}/{n}.flac")), 44100, 2, &["-af", &format!("volume=-{}dB", i * 5)]);
        }
    }
    rescan(dir);
    let lab = Lab::new(dir, &mpv, Pace::Go(1e12), vec![]).await;
    lab.loud.set(Some(Mode::Auto), None).await.unwrap();
    for n in [8, 16, 24] {
        lab.until("全部", |l| l.loud.status()["done"].as_i64() >= Some(n)).await;
    }
    lab.loud.stop();
    // 照專輯頁的順序播完一個資料夾，每首是不是用專輯增益、加多少
    let play = |folder: &str, mode| {
        let ids = lab.db.read(|db| lib::ids(db, "SELECT t.id FROM tracks t JOIN albums a ON a.id=t.album_id WHERE a.title=? ORDER BY t.disc,t.no,t.title", vec![folder.to_string().into()])).unwrap();
        let mut last: Option<Level> = None;
        (0..ids.len()).map(|i| {
            let at = Around { prev: i.checked_sub(1).map(|i| ids[i]), id: ids[i], next: ids.get(i + 1).copied() };
            last = lab.db.read(|db| loudness::level(db, mode, at, last.as_ref())).unwrap();
            let l = last.as_ref().unwrap();
            (l.album.is_some(), l.gain().unwrap())
        }).collect::<Vec<_>>()
    };
    for (folder, _, one) in all {
        let track = play(folder, Mode::Track);
        for mode in [Mode::Album, Mode::Auto] {
            let got = play(folder, mode);
            assert_eq!(got.len(), 4, "{folder}");
            if one { assert!(got.iter().all(|x| *x == (true, got[0].1)), "{folder} {mode:?}：{got:?}") } else { assert_eq!(got, track, "{folder} {mode:?}") }
        }
    }
    // 使用者自己填了專輯名稱，就是一張專輯
    lab.db.write(|db| db.execute("INSERT INTO lb_edit SELECT 'track',path,'album','\"精選\"',1 FROM files WHERE path LIKE '%月光%'", []).map(drop).map_err(|e| e.to_string())).await.unwrap();
    assert!(play("散檔", Mode::Album).iter().all(|x| x.0));
}

// ---------- 波形 ----------

/// 三段一樣長：無聲、大聲、小聲一半。
fn steps(to: &Path, rate: u32, each: f64, extra: &[&str]) {
    let one = format!("(between(t,{each},{end})+0.5*gt(t,{end}))*0.8*sin(2*PI*440*t)", end = each * 2.0);
    let src = format!("aevalsrc=exprs='{one}|{one}':s={rate}:d={}", each * 3.0);
    let mut a = vec!["-f", "lavfi", "-i", &src];
    a.extend(extra);
    a.push(to.to_str().unwrap());
    ffmpeg(&a);
}

/// 三段各自的平均高度，避開交界。
fn stepped(name: &str, w: &[u8]) {
    assert_eq!(w.len(), CELLS, "{name}");
    let [a, b, c] = [0, 1, 2].map(|i| { let p = &w[CELLS * i / 3 + 40..CELLS * (i + 1) / 3 - 40]; p.iter().map(|x| f64::from(*x)).sum::<f64>() / p.len() as f64 });
    assert!(a < 3.0 && b > 235.0 && (110.0..145.0).contains(&c), "{name}：{a} {b} {c}");
}

#[tokio::test]
async fn wave_follows_the_sound_in_every_format() {
    let Some(mpv) = common::mpv() else { return };
    let tmp = tempfile::tempdir().unwrap();
    let cases: [(&str, u32, f64, &[&str]); 9] = [
        ("cd.flac", 44100, 3.0, &[]), ("top.flac", 192_000, 1.0, &["-sample_fmt", "s32"]), ("low.wav", 8000, 3.0, &[]), ("lossy.mp3", 44100, 3.0, &["-b:a", "192k"]), ("aac.m4a", 44100, 3.0, &[]),
        ("mono.flac", 44100, 3.0, &["-ac", "1"]), ("six.flac", 48000, 2.0, &["-af", "pan=5.1|FL=FL|FR=FR|BL=FL|BR=FR"]), ("short.wav", 44100, 1.0, &[]), ("long.flac", 8000, 900.0, &[]),
    ];
    for (name, rate, each, extra) in cases {
        let f = tmp.path().join(name);
        steps(&f, rate, each, extra);
        stepped(name, &measure(&mpv, &f, each * 3.0, None, &GO).await.unwrap().wave);
    }
    // 整軌裡的一首只算自己那一段：這裡從無聲的中間到大聲的結尾
    let w = measure(&mpv, &tmp.path().join("cd.flac"), 9.0, Some((1.5, Some(6.0))), &GO).await.unwrap().wave;
    assert!(w[..240].iter().all(|x| *x < 3) && w[290..780].iter().all(|x| *x > 230));
    // DSD 聽不到的整形雜訊不算：穩定的聲音就是平的
    let f = tmp.path().join("sacd.dsf");
    dsf(&f, 3.0, 0.25);
    let w = measure(&mpv, &f, 3.0, None, &GO).await.unwrap().wave;
    assert!(w[20..780].iter().all(|x| *x > 200), "{w:?}");
    // 很短的、完全無聲的
    for (name, src) in [("tiny.wav", "sine=f=1000:r=44100:d=0.01"), ("quiet.flac", "anullsrc=r=44100:cl=stereo:d=3")] {
        ffmpeg(&["-f", "lavfi", "-i", src, tmp.path().join(name).to_str().unwrap()]);
        let w = measure(&mpv, &tmp.path().join(name), 0.0, None, &GO).await.unwrap().wave;
        assert!(w.len() == CELLS && w.contains(&255) == (name == "tiny.wav") && (name == "tiny.wav" || w.iter().all(|x| *x == 0)), "{name}");
    }
}

#[cfg_attr(not(unix), allow(dead_code))]
impl Lab {
    fn has(&self, id: i64) -> bool {
        matches!(self.loud.wave(id, false).unwrap(), Got::Ready(_))
    }

    fn waves(&self) -> usize {
        self.db.read(|db| lib::ids(db, "SELECT id FROM tracks", vec![])).unwrap().into_iter().filter(|i| self.has(*i)).count()
    }
}

/// 會記下啟動了幾次的 mpv。
#[cfg(unix)]
fn counted(dir: &Path, mpv: &Path) -> (PathBuf, impl Fn() -> usize + use<>) {
    use std::os::unix::fs::PermissionsExt;
    let (exe, log) = (dir.join("mpv.sh"), dir.join("次數"));
    fs::write(&exe, format!("#!/bin/sh\necho x >> '{}'\nexec '{}' \"$@\"\n", log.display(), mpv.display())).unwrap();
    fs::set_permissions(&exe, fs::Permissions::from_mode(0o755)).unwrap();
    (exe, move || fs::read_to_string(&log).map_or(0, |t| t.lines().count()))
}

/// 音量平衡關著也有波形，而且音量平衡看起來什麼都沒做。
#[cfg(unix)]
#[tokio::test]
async fn waves_without_leveling() {
    let Some(mpv) = common::mpv() else { return };
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    library(dir, 5);
    let (exe, runs) = counted(dir, &mpv);
    let lab = Lab::new(dir, &exe, Pace::Go(1e12), vec![4, 5]).await;
    // 接下來要播的先算；整個音樂庫要等到有空
    lab.until("接下來的兩首", |l| l.has(4) && l.has(5)).await;
    sleep(Duration::from_millis(400)).await;
    assert_eq!((lab.waves(), runs()), (2, 2));
    assert!(lab.waved.lock().unwrap().is_empty(), "沒有人在等的不必通知");
    // 畫面在等的這首馬上算，好了通知
    assert_eq!(lab.loud.wave(2, true).unwrap(), Got::Wait);
    lab.until("通知", |l| *l.waved.lock().unwrap() == [2]).await;
    let Got::Ready(w) = lab.loud.wave(2, true).unwrap() else { panic!() };
    assert!(w.len() == CELLS && w.contains(&255));
    assert_eq!(lab.loud.wave(999, true).unwrap(), Got::Unknown);
    // 按了暫停：整個音樂庫停，正在播的仍然可以
    lab.loud.set(None, Some(true)).await.unwrap();
    *lab.spare.lock().unwrap() = Pace::Go(1e12);
    assert_eq!(lab.loud.wave(3, true).unwrap(), Got::Wait);
    lab.until("暫停時的這首", |l| l.has(3)).await;
    sleep(Duration::from_millis(400)).await;
    assert_eq!((lab.waves(), runs()), (4, 4));
    lab.loud.set(None, Some(false)).await.unwrap();
    lab.until("全部", |l| l.waves() == 5).await;
    let s = lab.loud.status();
    assert_eq!((lab.rows(), lab.done.load(Ordering::SeqCst), s["done"].as_i64(), s["running"].as_bool()), (0, 0, Some(0), Some(false)));
    lab.loud.stop();
    // 重開之後不重算；音樂庫裡沒有另外多東西
    let lab = Lab::new(dir, &exe, Pace::Go(1e12), vec![1]).await;
    *lab.spare.lock().unwrap() = Pace::Go(1e12);
    sleep(Duration::from_millis(500)).await;
    assert_eq!((lab.waves(), runs()), (5, 5));
    assert!(dir.join("waves.db").exists() && !lab.db.read(|db| db.query_row("SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE name LIKE '%wave%')", [], |r| r.get::<_, bool>(0)).map_err(|e| e.to_string())).unwrap());
    lab.loud.stop();
}

/// 音量平衡本來就要解碼，波形順便得到，不解碼第二次。
#[cfg(unix)]
#[tokio::test]
async fn leveling_leaves_the_wave_behind() {
    let Some(mpv) = common::mpv() else { return };
    let tmp = tempfile::tempdir().unwrap();
    library(tmp.path(), 4);
    let (exe, runs) = counted(tmp.path(), &mpv);
    let lab = Lab::new(tmp.path(), &exe, Pace::Stop, vec![]).await;
    lab.loud.set(Some(Mode::Auto), None).await.unwrap();
    *lab.spare.lock().unwrap() = Pace::Go(1e12);
    *lab.pace.lock().unwrap() = Pace::Go(1e12);
    lab.until("全部", |l| l.loud.status()["done"] == 4).await;
    sleep(Duration::from_millis(300)).await;
    assert_eq!((lab.waves(), runs()), (4, 4));
    lab.loud.stop();
}

/// 解不開的、不在的檔案：說算不出來，不一直重試。
#[cfg(unix)]
#[tokio::test]
async fn hopeless_files_have_no_wave() {
    let Some(mpv) = common::mpv() else { return };
    let tmp = tempfile::tempdir().unwrap();
    let songs = library(tmp.path(), 3);
    fs::write(songs.join("甲/02 曲.flac"), "壞掉了").unwrap();
    rescan(tmp.path());
    fs::remove_file(songs.join("甲/03 曲.flac")).unwrap();
    let (exe, runs) = counted(tmp.path(), &mpv);
    let lab = Lab::new(tmp.path(), &exe, Pace::Go(1e12), vec![1, 2, 3]).await;
    *lab.spare.lock().unwrap() = Pace::Go(1e12);
    let id = |n: &str| lab.db.read(|db| lib::ids(db, "SELECT id FROM tracks WHERE path LIKE ?", vec![format!("%{n}%").into()])).unwrap()[0];
    let (broken, gone) = (id("02"), id("03"));
    lab.until("壞掉的", |l| l.loud.wave(broken, true).unwrap() == Got::Ready(vec![])).await;
    assert_eq!(lab.loud.wave(gone, true).unwrap(), Got::Wait);
    lab.until("好的", |l| l.waves() == 2).await;
    sleep(Duration::from_millis(500)).await;
    let (n, asked) = (runs(), lab.asked.load(Ordering::SeqCst));
    sleep(Duration::from_millis(700)).await;
    assert!(n <= 6 && runs() == n && lab.asked.load(Ordering::SeqCst) - asked < 3, "{n} {asked}");
    lab.loud.stop();
}

/// 波形的檔案壞掉、被刪掉就重建；換了位置的跟著走，不在音樂庫的清掉。
#[cfg(unix)]
#[tokio::test]
async fn wave_file_heals_and_follows_the_library() {
    let Some(mpv) = common::mpv() else { return };
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    let songs = library(dir, 4);
    let (exe, runs) = counted(dir, &mpv);
    let count = || rusqlite::Connection::open(dir.join("waves.db")).unwrap().query_row("SELECT COUNT(*) FROM wave", [], |r| r.get::<_, i64>(0)).unwrap();
    for (round, harm) in ["", "亂寫", "刪掉"].into_iter().enumerate() {
        for end in ["-wal", "-shm", ""] {
            let _ = fs::remove_file(dir.join(format!("waves.db{end}")));
        }
        if harm == "亂寫" {
            fs::write(dir.join("waves.db"), vec![7u8; 50_000]).unwrap();
        }
        let lab = Lab::new(dir, &exe, Pace::Go(1e12), vec![]).await;
        *lab.spare.lock().unwrap() = Pace::Go(1e12);
        lab.until("全部", |l| l.waves() == 4).await;
        assert_eq!(runs(), 4 * (round + 1), "{harm}");
        lab.loud.stop();
        sleep(Duration::from_millis(200)).await;
    }
    fs::rename(songs.join("甲"), songs.join("乙")).unwrap();
    fs::remove_file(songs.join("乙/04 曲.flac")).unwrap();
    rescan(dir);
    // 剛不見的可能只是磁碟沒接，先留著；很久了才清掉
    let lab = Lab::new(dir, &exe, Pace::Go(1e12), vec![]).await;
    *lab.spare.lock().unwrap() = Pace::Go(1e12);
    lab.loud.rescanned();
    lab.until("跟著走", |l| l.waves() == 3).await;
    assert_eq!((runs(), count()), (12, 4));
    lab.db.write(|db| db.execute("UPDATE lb_gone SET at=1", []).map(drop).map_err(|e| e.to_string())).await.unwrap();
    lab.loud.rescanned();
    lab.until("清掉", |_| count() == 3).await;
    assert_eq!((lab.waves(), runs()), (3, 12));
    lab.loud.stop();
}
