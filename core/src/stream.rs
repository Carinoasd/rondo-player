//! 把音檔送到手機：原檔直接送，手機不能播的由 mpv 轉檔。
//!
//! 轉檔只用「每個位元組對應到固定時間」的格式（固定位元率的 MP3、PCM），所以還沒轉完就知道總長度，
//! 手機可以馬上開始播，也可以跳到還沒轉到的地方。暫存有上限，用不到的會自己清掉。
use crate::db::lock;
use crate::player::{safe_open, seek_args, sought, Mpv};
use crate::sacd::dsf;
use crate::remote::{self, Paired};
use crate::server::{self as srv, Ctx, Reply};
use axum::body::{Body, Bytes};
use axum::extract::{Extension, Path as Seg, State};
use axum::http::{header, HeaderMap, HeaderValue, StatusCode};
use axum::response::Response;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering::SeqCst};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::sync::{watch, Semaphore};

type Result<T> = std::result::Result<T, String>;

/// 暫存最多用掉的空間
pub const CAP: u64 = 4 << 30;
/// 一支手機同時有效的網址：播放、下載
const TICKETS: (usize, usize) = (8, 2);
/// 網址多久沒用、最久多久就失效
const IDLE: Duration = Duration::from_secs(2 * 3600);
const LIFE: Duration = Duration::from_secs(24 * 3600);
/// 轉好的檔案多久沒用就刪掉
const KEEP: Duration = Duration::from_secs(6 * 3600);
/// mpv 多久沒有輸出就當作卡住
const STUCK: Duration = Duration::from_secs(30);
/// 沒有索引的格式要從頭讀到開始的地方，慢的網路上很久才有第一個位元組；這之前等久一點
const SEEKING: Duration = Duration::from_secs(120);
/// 同一支手機同時從中間開始轉的份數
const SEEKS: usize = 3;
const CHUNK: u64 = 256 << 10;
const WAV_HEAD: u64 = 44;

// ---------- 要送什麼 ----------

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum Make {
    /// 固定位元率，48 kHz；不借用前後的位元，每一格都能單獨播
    Mp3(u32),
    /// 24 位元 WAV
    Pcm(u32),
    /// 只給下載用，省手機空間
    Flac(u32),
    /// 給播放機的 WAV：位元數與聲道照來源，取樣和解碼出來的相同（見 `feed.rs`）
    Wave { rate: u32, bits: u32, channels: u32 },
    /// SACD 的一首，原樣的 DSD；不經過 mpv
    Dsf,
}

impl Make {
    /// 一格有幾個位元組、幾個取樣，以及取樣率
    fn unit(self) -> (u64, u64, u64) {
        match self {
            Make::Wave { rate, bits, channels } => (u64::from(bits / 8 * channels), 1, u64::from(rate)),
            Make::Mp3(k) => (u64::from(k) * 3, 1152, 48000),
            Make::Dsf => (dsf::BLOCK, 4096 * 8, crate::sacd::RATE as u64),
            Make::Pcm(r) | Make::Flac(r) => (6, 1, u64::from(r)),
        }
    }

    fn head(self) -> u64 {
        match self {
            Make::Pcm(_) | Make::Wave { .. } => WAV_HEAD,
            Make::Dsf => dsf::HEAD,
            _ => 0,
        }
    }

    pub(crate) fn per_second(self) -> u64 {
        let (bytes, samples, rate) = self.unit();
        bytes * rate / samples
    }

    pub(crate) fn total(self, dur: f64) -> u64 {
        let (bytes, samples, rate) = self.unit();
        // MP3 編碼器會往後延遲一格多
        let more = if matches!(self, Make::Mp3(_)) { 2.0 } else { 0.0 };
        self.head() + ((dur * rate as f64 / samples as f64).ceil() + more) as u64 * bytes
    }

    pub(crate) fn kind(self) -> &'static str {
        match self {
            Make::Mp3(_) => "audio/mpeg",
            Make::Pcm(_) | Make::Wave { .. } => "audio/wav",
            Make::Flac(_) => "audio/flac",
            Make::Dsf => "audio/x-dsf",
        }
    }

    fn args(self) -> Vec<String> {
        if let Make::Wave { rate, bits, channels } = self {
            // 編碼那條路會把最後一塊補成整塊，分不出哪些是補的；這樣拿到的剛好是解碼出來的。24 位元由 `Thin` 去掉最低的 8 位元
            return vec!["--ao=pcm".into(), "--ao-pcm-waveheader=no".into(), format!("--audio-format={}", if bits == 16 { "s16" } else { "s32" }), format!("--audio-samplerate={rate}"),
                format!("--audio-channels={}", if channels == 1 { "mono" } else { "stereo" })];
        }
        let mut a: Vec<String> = vec!["--o=-".into(), "--audio-channels=stereo".into()];
        a.extend(match self {
            Make::Wave { .. } | Make::Dsf => Vec::new(),
            Make::Mp3(k) => vec!["--of=mp3".into(), "--ofopts=write_xing=0,id3v2_version=0".into(), "--oac=libmp3lame".into(), format!("--oacopts=b={k}k,reservoir=0"), "--audio-samplerate=48000".to_string()],
            Make::Pcm(r) => vec!["--of=s24le".into(), "--oac=pcm_s24le".into(), format!("--audio-samplerate={r}")],
            Make::Flac(r) => vec!["--of=flac".into(), "--oac=flac".into(), "--audio-format=s32".into(), format!("--audio-samplerate={r}")],
        });
        a
    }

    fn label(self) -> Value {
        match self {
            Make::Mp3(k) => json!({"codec": "MP3", "kbps": k, "rate": 48000, "bits": 0, "converted": true}),
            Make::Pcm(r) => json!({"codec": "PCM", "kbps": self.per_second() * 8 / 1000, "rate": r, "bits": 24, "converted": true}),
            Make::Flac(r) => json!({"codec": "FLAC", "kbps": 0, "rate": r, "bits": 24, "converted": true}),
            Make::Dsf => json!({"codec": "DSF", "kbps": 5645, "rate": crate::sacd::RATE, "bits": 1, "converted": true}),
            Make::Wave { rate, bits, .. } => json!({"codec": "PCM", "kbps": self.per_second() * 8 / 1000, "rate": rate, "bits": bits, "converted": true}),
        }
    }
}

/// 音樂庫裡的一首歌。
struct Song {
    path: PathBuf,
    /// 只是檔案的一段時，從哪裡到哪裡（秒）
    cut: Option<(f64, Option<f64>)>,
    ext: String,
    dur: f64,
    rate: i64,
    bits: i64,
}

#[derive(Clone, Copy, PartialEq)]
enum Quality {
    Original,
    High,
    Low,
}

/// 手機說自己能播什麼；沒說就當作 iPhone。
struct Wish {
    quality: Quality,
    can: Vec<String>,
    top: i64,
    download: bool,
}

pub(crate) struct Plan {
    pub path: PathBuf,
    pub cut: Option<(f64, Option<f64>)>,
    pub len: u64,
    pub make: Option<Make>,
    pub kind: &'static str,
    /// 事先算得準的總長度；沒有時要等全部轉完
    pub total: Option<u64>,
    /// 最多會用掉的空間
    pub room: u64,
    pub key: String,
    pub label: Value,
    /// 用取樣數切的，不用秒；`cut` 就不看了
    pub grid: Option<Grid>,
}

/// 從第幾個取樣開始，不多也不少。
#[derive(Clone, Copy)]
pub(crate) struct Grid {
    pub first: u64,
    /// 能直接跳到那個取樣。有損的格式跳過去不準，要從檔案開頭解碼，把前面的丟掉
    pub jump: bool,
    /// 轉出來的聲音不到這麼多位元組，就是檔案沒有讀完
    pub least: u64,
}

/// 看檔案的開頭，副檔名寫什麼不算數。認不出來的不會原樣送出去。
/// `.aac` 手機其實播得出來，但裡面沒有長度也沒有索引，iPhone 顯示的長度是猜的，拉進度會跳錯地方，所以和其他格式一樣轉檔。
fn codec(f: &mut File, ext: &str) -> io::Result<Option<&'static str>> {
    let mut h = [0u8; 12];
    f.seek(SeekFrom::Start(0))?;
    let n = f.read(&mut h)?;
    let h = &h[..n];
    let at = |i: usize, s: &[u8]| h.get(i..i + s.len()) == Some(s);
    Ok(match ext {
        "flac" if at(0, b"fLaC") => Some("flac"),
        "wav" if at(0, b"RIFF") && at(8, b"WAVE") => Some("wav"),
        "aif" | "aiff" if at(0, b"FORM") && at(8, b"AIF") => Some("aiff"),
        "ogg" | "opus" if at(0, b"OggS") => Some("ogg"),
        "mp3" if at(0, b"ID3") || (h.len() > 2 && h[0] == 0xff && h[1] & 0xe6 == 0xe2 && h[2] & 0xf0 != 0xf0) => Some("mp3"),
        "m4a" if at(4, b"ftyp") => mp4_codec(f)?,
        _ => None,
    })
}

/// M4A 裡是 AAC 還是 ALAC。檔案自己寫的長度不可信，只讀前面一段。
fn mp4_codec(f: &mut File) -> io::Result<Option<&'static str>> {
    let end = f.metadata()?.len();
    let mut at = 0u64;
    for _ in 0..64 {
        let mut h = [0u8; 16];
        f.seek(SeekFrom::Start(at))?;
        if at + 16 > end || f.read_exact(&mut h).is_err() {
            return Ok(None);
        }
        let short = u64::from(u32::from_be_bytes([h[0], h[1], h[2], h[3]]));
        let (head, size) = match short {
            0 => (8, end - at),
            1 => (16, h[8..].iter().fold(0u64, |a, b| a << 8 | u64::from(*b))),
            n => (8, n),
        };
        if size < head {
            return Ok(None);
        }
        if &h[4..8] == b"moov" {
            let mut b = Vec::new();
            f.seek(SeekFrom::Start(at))?;
            f.take(size.min(8 << 20)).read_to_end(&mut b)?;
            let found = b.windows(4).position(|w| w == b"stsd").and_then(|i| b.get(i + 16..i + 20));
            return Ok(match found {
                Some(b"alac") => Some("alac"),
                Some(b"mp4a") => Some("aac"),
                _ => None,
            });
        }
        let Some(next) = at.checked_add(size) else { return Ok(None) };
        at = next;
    }
    Ok(None)
}

fn plan(s: &Song, w: &Wish, cap: u64) -> std::result::Result<Plan, Response> {
    let gone = || srv::error(StatusCode::NOT_FOUND, "找不到這個檔案");
    let mut f = File::open(&s.path).map_err(|_| gone())?;
    let m = f.metadata().ok().filter(|m| m.is_file()).ok_or_else(gone)?;
    let (len, stamp) = (m.len(), m.modified().ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map_or(0, |d| d.as_nanos()));
    if let Some(why) = crate::tags::locked(&s.path) {
        return Err(srv::error(StatusCode::UNSUPPORTED_MEDIA_TYPE, why));
    }
    let real = codec(&mut f, &s.ext).map_err(|_| gone())?;
    let kbps = if s.dur > 1.0 { (len as f64 * 8.0 / s.dur / 1000.0).round() as u64 } else { 0 };
    // 整軌裡的一首不能把整個檔案送出去，一定要轉
    let fits = s.cut.is_none() && real.is_some_and(|c| w.can.iter().any(|x| x == c)) && s.rate > 0 && s.rate <= w.top;
    // WMA 與 MKA 兩種都有，只有無損的才記著位元數
    let lossless = matches!(s.ext.as_str(), "flac" | "wav" | "aif" | "aiff" | "dsf" | "dff" | "iso" | "ape" | "wv" | "tak" | "tta") || real == Some("alac") || matches!(s.ext.as_str(), "wma" | "mka") && s.bits > 0;
    let small = |top: u64| !lossless && kbps > 0 && kbps <= top;
    let make = match w.quality {
        Quality::Original if fits => None,
        Quality::High if fits && small(330) => None,
        Quality::Low if fits && small(170) => None,
        Quality::Original if lossless => {
            let dsd = matches!(s.ext.as_str(), "dsf" | "dff" | "iso");
            let base = if dsd || s.rate % 11025 == 0 { 44100 } else { 48000 };
            let rate = if !dsd && (8000..=w.top).contains(&s.rate) { s.rate } else if base * 2 <= w.top { base * 2 } else { base };
            let r = rate as u32;
            let made = if w.download { Make::Flac(r) } else { Make::Pcm(r) };
            // WAV 自己有 4 GB 的上限；太長的歌也不能把暫存佔滿
            if made.total(s.dur) > (cap / 2).min(u64::from(u32::MAX) - 1024) { Some(Make::Mp3(320)) } else { Some(made) }
        }
        Quality::Low => Some(Make::Mp3(160)),
        _ => Some(Make::Mp3(320)),
    };
    let part = s.cut.map_or(String::new(), |c| format!("{c:?}|"));
    let id = |x: &str| hex(&format!("{}|{len}|{stamp}|{part}{x}", s.path.display()));
    let Some(make) = make else {
        let c = real.unwrap_or_default();
        let kind = match c { "flac" => "audio/flac", "wav" => "audio/wav", "aiff" => "audio/aiff", "ogg" => "audio/ogg", "mp3" => "audio/mpeg", _ => "audio/mp4" };
        let label = json!({"codec": c.to_uppercase(), "kbps": kbps, "rate": s.rate, "bits": if lossless { s.bits } else { 0 }, "converted": false});
        return Ok(Plan { path: s.path.clone(), cut: s.cut, len, make: None, kind, total: Some(len), room: 0, key: id("0"), label, grid: None });
    };
    let guess = make.total(s.dur);
    // 這幾種檔案的長度讀得準；MP3、Ogg 與很大的 `.aac` 的長度可能是估的，要轉完才知道
    let exact = !w.download && s.dur > 0.0 && matches!(s.ext.as_str(), "flac" | "wav" | "aif" | "aiff" | "dsf" | "dff" | "iso" | "m4a" | "ape" | "wv" | "tak" | "tta" | "wma" | "mpc" | "mka");
    let room = if exact { guess } else { guess.saturating_mul(if lossless { 1 } else { 3 }).saturating_add(32 << 20).min(cap / 2) };
    if guess > cap / 2 {
        return Err(srv::error(StatusCode::PAYLOAD_TOO_LARGE, "這首歌太長，無法轉檔"));
    }
    Ok(Plan { path: s.path.clone(), cut: s.cut, len, make: Some(make), kind: make.kind(), total: exact.then_some(guess), room, key: id(&format!("{make:?}|{exact}")), label: make.label(), grid: None })
}

pub(crate) fn hex(text: &str) -> String {
    Sha256::digest(text.as_bytes()).iter().take(12).map(|b| format!("{b:02x}")).collect()
}

// ---------- 轉檔 ----------

#[derive(Clone)]
struct Progress {
    /// 已經寫進檔案的長度
    done: u64,
    end: Option<Result<u64>>,
}

struct Job {
    file: PathBuf,
    /// 每一次轉檔都不同，內容換了手機才知道
    tag: String,
    make: Make,
    /// 檔案開頭對應到整首歌的哪個位元組
    base: u64,
    /// 這個檔案的長度；沒有時轉完才知道
    total: Option<u64>,
    room: AtomicU64,
    state: watch::Sender<Progress>,
    readers: AtomicUsize,
    used: Mutex<Instant>,
    moved: Mutex<Instant>,
    running: AtomicBool,
    /// 要從頭讀到中間才開始有聲音
    late: bool,
    proc: Mutex<Option<Mpv>>,
    dead: AtomicBool,
}

impl Job {
    fn progress(&self) -> Progress {
        self.state.borrow().clone()
    }

    /// 多久沒有動靜算卡住。
    fn patience(&self) -> Duration {
        let head = if self.base == 0 { self.make.head() } else { 0 };
        if self.late && self.progress().done <= head { SEEKING } else { STUCK }
    }

    fn failed(&self) -> bool {
        matches!(self.progress().end, Some(Err(_)))
    }

    fn finish(&self, r: Result<u64>) {
        if let Ok(n) = &r {
            self.room.store(*n, SeqCst);
        }
        self.state.send_if_modified(|p| p.end.is_none() && { p.end = Some(r); true });
    }

    /// 停掉並刪除暫存檔；正在讀的人會收到錯誤。
    fn kill(&self) {
        self.dead.store(true, SeqCst);
        drop(lock(&self.proc).take());
        self.finish(Err("已取消".into()));
        let _ = std::fs::remove_file(&self.file);
    }

    /// 等到這個位置有內容，或整個結束。
    async fn wait(&self, at: u64) -> Result<Progress> {
        let mut rx = self.state.subscribe();
        let p = rx.wait_for(|p| p.done > at || p.end.is_some()).await.map_err(|_| "已取消")?.clone();
        match &p.end {
            Some(Err(e)) if p.done <= at => Err(e.clone()),
            _ => Ok(p),
        }
    }

    /// 在自己的執行緒裡把 mpv 的輸出寫進暫存檔。
    fn run(&self, exe: &Path, source: &Path, from: &From) {
        // TAK 整軌的中間不從頭讀；拿不到聲音就照原來的方式再試一次
        let leap = from.at.and_then(|t| crate::leap::Leap::new(source, t));
        let song = crate::leap::from(source, crate::tags::opened(source).unwrap_or(0));
        let mut r = self.convert(exe, source, from, leap.as_ref().map_or(&song, |l| l.url()), leap.is_some());
        let none = self.progress().done <= if self.base == 0 { self.make.head() } else { 0 };
        if let (Some(_), Err(e), true, false) = (&leap, &r, none, self.dead.load(SeqCst)) {
            crate::log(&format!("從中間轉檔失敗，改從頭讀：{e}"));
            drop(lock(&self.proc).take());
            r = self.convert(exe, source, from, &song, false);
        }
        drop(leap);
        // 前面疊著標籤的，播放核心不一定認得出來
        if let (Err(_), true, false) = (&r, self.progress().done <= if self.base == 0 { self.make.head() } else { 0 }, self.dead.load(SeqCst)) {
            if let Some(n) = crate::tags::front(source).ok().filter(|n| *n > 0 && !song.starts_with("slice:")) {
                drop(lock(&self.proc).take());
                r = self.convert(exe, source, from, &crate::leap::from(source, n), false);
            }
        }
        drop(lock(&self.proc).take());
        *lock(&self.moved) = Instant::now();
        if let Err(e) = &r {
            if !self.dead.load(SeqCst) {
                crate::log(&format!("轉檔失敗：{e}"));
            }
            let _ = std::fs::remove_file(&self.file);
        }
        self.finish(r);
    }

    fn convert(&self, exe: &Path, source: &Path, from: &From, song: &str, stand: bool) -> Result<u64> {
        let e = |e: io::Error| e.to_string();
        let mut args: Vec<String> = ["--no-config", "--no-terminal", "--no-video", "--audio-display=no", "--load-scripts=no", "--ytdl=no", "--cover-art-auto=no", "--audio-file-auto=no",
            "--sub-auto=no", "--sid=no", "--hr-seek=yes"].iter().map(|s| s.to_string()).collect();
        args.extend(safe_open(&crate::tags::ext(&source.file_name().unwrap_or_default().to_string_lossy())));
        args.extend(self.make.args());
        args.extend(crate::sacd::is_iso(&source.to_string_lossy()).then(|| crate::sacd::NO_CACHE.into()));
        args.extend(from.args.iter().cloned());
        args.extend(stand.then(|| crate::leap::Leap::ARG.into()));
        let song = ["--".into(), song.into()];
        let mut f = File::create(&self.file).map_err(e)?;
        let mut done = 0u64;
        if let (0, Make::Pcm(rate), Some(total)) = (self.base, self.make, self.total) {
            f.write_all(&wav_head(rate, total)).map_err(e)?;
            done = WAV_HEAD;
        }
        if let (0, Make::Wave { .. }) = (self.base, self.make) {
            // 不知道多長的，轉完再回來寫
            f.write_all(&self.make.wave_head(self.total.unwrap_or(WAV_HEAD))).map_err(e)?;
            done = WAV_HEAD;
        }
        if let (0, Make::Dsf) = (self.base, self.make) {
            f.write_all(&dsf::head((from.frames.1 - from.frames.0).max(0) as u64)).map_err(e)?;
            done = dsf::HEAD;
        }
        let (mpv, mut out) = if let Make::Dsf = self.make {
            (None, Box::new(dsf::Source::open(source, from.frames, self.base.saturating_sub(dsf::HEAD) / dsf::BLOCK).map_err(e)?) as Out)
        } else if let Make::Wave { bits, .. } = self.make {
            let (mpv, out) = self.samples(exe, args, song)?;
            (Some(mpv), if bits == 24 { Box::new(Thin { r: out, b: vec![0; 64 << 10], left: 0 }) } else { out })
        } else {
            args.extend(song);
            let (mpv, out) = Mpv::pipe(exe, &args).map_err(|e| format!("無法啟動 mpv：{e}"))?;
            (Some(mpv), Box::new(out) as Out)
        };
        {
            // 啟動途中剛好被取消的，也要停掉
            let mut p = lock(&self.proc);
            if self.dead.load(SeqCst) {
                return Err("已取消".into());
            }
            *p = mpv;
        }
        *lock(&self.moved) = Instant::now();
        self.running.store(true, SeqCst);
        let top = self.total.unwrap_or(self.room.load(SeqCst));
        let r = self.skip(&mut out, from.skip).and_then(|()| self.copy(&mut out, &mut f, &mut done, top));
        self.running.store(false, SeqCst);
        r?;
        if self.dead.load(SeqCst) {
            return Err("已取消".into());
        }
        let head = if self.base == 0 { self.make.head() } else { 0 };
        // 從最後兩秒開始讀時（播放器會先看檔案結尾），本來就可能沒有聲音了
        let tail = self.base > 0 && self.total.is_some_and(|t| t <= self.make.per_second() * 2);
        if done <= head && !tail {
            return Err("讀不到聲音".into());
        }
        if self.base == 0 && done - head < from.least {
            return Err("檔案不完整".into());
        }
        if let (Make::Wave { .. }, None) = (self.make, self.total) {
            let total = done + (done & 1);
            f.write_all(&vec![0; (done & 1) as usize]).and_then(|()| f.seek(SeekFrom::Start(0))).and_then(|_| f.write_all(&self.make.wave_head(done))).map_err(e)?;
            self.state.send_modify(|p| p.done = total);
            return Ok(total);
        }
        let Some(total) = self.total else { return Ok(done) };
        if total - done > self.make.per_second() * 2 && self.base == 0 {
            return Err("檔案不完整".into());
        }
        self.pad(&mut f, done, total).map_err(e)?;
        Ok(total)
    }

    /// 前面不要的聲音，讀過就丟掉。
    fn skip(&self, out: &mut Out, mut n: u64) -> Result<()> {
        let mut b = vec![0; 64 << 10];
        while n > 0 {
            let got = out.read(&mut b[..n.min(64 << 10) as usize]).map_err(|e| e.to_string())?;
            if got == 0 {
                return Err("讀不到聲音".into());
            }
            n -= got as u64;
            *lock(&self.moved) = Instant::now();
        }
        Ok(())
    }

    /// mpv 的 `pcm` 輸出只會寫到檔案；給它標準輸出，Windows 上是一條管道。
    #[cfg(unix)]
    fn samples(&self, exe: &Path, mut args: Vec<String>, song: [String; 2]) -> Result<(Mpv, Out)> {
        args.push("--ao-pcm-file=/dev/stdout".into());
        args.extend(song);
        let (mpv, out) = Mpv::pipe(exe, &args).map_err(|e| format!("無法啟動 mpv：{e}"))?;
        Ok((mpv, Box::new(out)))
    }

    #[cfg(windows)]
    fn samples(&self, exe: &Path, mut args: Vec<String>, song: [String; 2]) -> Result<(Mpv, Out)> {
        let at = tokio::runtime::Handle::current();
        let name = format!(r"\\.\pipe\rondo-feed-{}-{:016x}", std::process::id(), fastrand::u64(..));
        let pipe = {
            let _in = at.enter();
            tokio::net::windows::named_pipe::ServerOptions::new().access_outbound(false).first_pipe_instance(true).in_buffer_size(1 << 18).create(&name).map_err(|e| e.to_string())?
        };
        args.push(format!("--ao-pcm-file={name}"));
        args.extend(song);
        let (mut mpv, _) = Mpv::pipe(exe, &args).map_err(|e| format!("無法啟動 mpv：{e}"))?;
        // 開不了的檔案不會連上來，mpv 會直接結束
        let end = Instant::now() + self.patience();
        while at.block_on(async { tokio::time::timeout(Duration::from_millis(50), pipe.connect()).await }).is_err() {
            if mpv.ended() || self.dead.load(SeqCst) || Instant::now() > end {
                return Err("讀不到聲音".into());
            }
        }
        Ok((mpv, Box::new(Piped { at, pipe })))
    }

    fn copy(&self, out: &mut Out, f: &mut File, done: &mut u64, top: u64) -> Result<()> {
        let mut b = vec![0; 64 << 10];
        loop {
            // 不經過 mpv 的，取消時沒有人會停掉它
            if self.dead.load(SeqCst) {
                return Err("已取消".into());
            }
            let n = match out.read(&mut b) {
                Ok(0) => return Ok(()),
                Ok(n) => n,
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(e) => return Err(e.to_string()),
            };
            let left = top - *done;
            if self.total.is_none() && n as u64 > left {
                return Err("轉出來的檔案太大".into());
            }
            let n = n.min(left as usize);
            f.write_all(&b[..n]).map_err(|e| e.to_string())?;
            *done += n as u64;
            *lock(&self.moved) = Instant::now();
            self.state.send_modify(|p| p.done = *done);
            if self.total.is_some() && *done == top {
                return Ok(());
            }
        }
    }

    /// 長度是用曲長算的，實際少一點點時補上無聲。
    fn pad(&self, f: &mut File, done: u64, total: u64) -> io::Result<()> {
        let mut rest = vec![0u8; (total - done) as usize];
        if let Make::Mp3(k) = self.make {
            // 只有標頭、內容全是零的一格就是無聲；標頭照這個格式固定不變
            let (unit, index) = (self.make.unit().0 as usize, if k == 320 { 0xe4 } else { 0xa4 });
            let skip = (unit - done as usize % unit) % unit;
            for h in rest.get_mut(skip..).unwrap_or_default().chunks_mut(unit).filter(|c| c.len() >= 4) {
                h[..4].copy_from_slice(&[0xff, 0xfb, index, 0x44]);
            }
        }
        f.write_all(&rest)?;
        self.state.send_modify(|p| p.done = total);
        Ok(())
    }
}

type Out = Box<dyn Read + Send>;

/// 從哪裡開始轉。
struct From {
    args: Vec<String>,
    /// 要丟掉的位元組
    skip: u64,
    least: u64,
    /// 見 `Job::late`
    late: bool,
    /// 從檔案的第幾秒開始；從頭的沒有
    at: Option<f64>,
    /// SACD 的第幾格到第幾格，見 `Make::Dsf`
    frames: (i64, i64),
}

/// 32 位元的取樣去掉最低的 8 位元；24 位元以內的來源那裡一定是 0。
struct Thin {
    r: Out,
    b: Vec<u8>,
    /// 還湊不成一個取樣的，在 `b` 的最前面
    left: usize,
}

impl Read for Thin {
    fn read(&mut self, to: &mut [u8]) -> io::Result<usize> {
        let most = (to.len() / 3 * 4).min(self.b.len());
        if most == 0 {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        loop {
            let n = self.r.read(&mut self.b[self.left..most])?;
            let (have, whole) = (self.left + n, (self.left + n) / 4);
            for (x, y) in self.b[..have].as_chunks::<4>().0.iter().zip(to.as_chunks_mut::<3>().0) {
                y.copy_from_slice(&x[1..]);
            }
            self.b.copy_within(whole * 4..have, 0);
            self.left = have - whole * 4;
            if whole > 0 || n == 0 {
                return Ok(whole * 3);
            }
        }
    }
}

#[cfg(windows)]
struct Piped {
    at: tokio::runtime::Handle,
    pipe: tokio::net::windows::named_pipe::NamedPipeServer,
}

#[cfg(windows)]
impl Read for Piped {
    fn read(&mut self, to: &mut [u8]) -> io::Result<usize> {
        use tokio::io::AsyncReadExt;
        match self.at.block_on(self.pipe.read(to)) {
            Err(e) if e.kind() == io::ErrorKind::BrokenPipe => Ok(0),
            r => r,
        }
    }
}

impl Make {
    /// `end` 是聲音結束的位置；單聲道 24 位元可能是單數，後面照規格補一個位元組。
    fn wave_head(self, end: u64) -> Vec<u8> {
        let Make::Wave { rate, bits, channels } = self else { return Vec::new() };
        let unit = u64::from(bits / 8 * channels);
        let data = (end - WAV_HEAD) / unit * unit;
        let mut h = b"RIFF".to_vec();
        h.extend(((data + (data & 1)) as u32 + 36).to_le_bytes());
        h.extend(b"WAVEfmt \x10\0\0\0\x01\0");
        h.extend((channels as u16).to_le_bytes());
        h.extend(rate.to_le_bytes());
        h.extend((rate * bits / 8 * channels).to_le_bytes());
        h.extend((unit as u16).to_le_bytes());
        h.extend((bits as u16).to_le_bytes());
        h.extend(b"data");
        h.extend((data as u32).to_le_bytes());
        h
    }
}

fn wav_head(rate: u32, total: u64) -> Vec<u8> {
    let data = (total - WAV_HEAD) as u32;
    let mut h = Vec::with_capacity(44);
    h.extend_from_slice(b"RIFF");
    h.extend_from_slice(&(data + 36).to_le_bytes());
    h.extend_from_slice(b"WAVEfmt \x10\0\0\0\x01\0\x02\0");
    h.extend_from_slice(&rate.to_le_bytes());
    h.extend_from_slice(&(rate * 6).to_le_bytes());
    h.extend_from_slice(b"\x06\0\x18\0data");
    h.extend_from_slice(&data.to_le_bytes());
    h
}

// ---------- 網址與暫存 ----------

struct Ticket {
    phone: i64,
    download: bool,
    plan: Arc<Plan>,
    made: Instant,
    used: Instant,
}

#[derive(Default)]
struct Inner {
    tickets: HashMap<String, Ticket>,
    jobs: HashMap<String, Arc<Job>>,
    /// 每支手機從中間開始轉的，舊的排前面
    seeks: HashMap<i64, Vec<String>>,
    /// 播放機正在用、接下來要用的 `Plan::key`，前面的重要；空間不夠時最後才清
    pins: Vec<String>,
}

pub struct Streams {
    dir: PathBuf,
    mpv: PathBuf,
    cap: AtomicU64,
    /// 還不知道總長度時，一次最多讓手機等幾毫秒
    patience: AtomicU64,
    s: Mutex<Inner>,
    slots: Arc<Semaphore>,
    /// 給播放機的：沒有會過期的網址，壞掉的隨時可以再試
    far: bool,
}

/// 有人在讀的轉檔不能清掉。
struct Hold(Arc<Job>);

impl Hold {
    fn new(j: &Arc<Job>) -> Self {
        j.readers.fetch_add(1, SeqCst);
        Self(j.clone())
    }
}

impl Drop for Hold {
    fn drop(&mut self) {
        *lock(&self.0.used) = Instant::now();
        self.0.readers.fetch_sub(1, SeqCst);
    }
}

impl Streams {
    /// 上次留下的暫存一律清空。
    pub fn new(data: &Path, mpv: PathBuf) -> Result<Self> {
        Self::in_folder(data.join("stream"), mpv, false)
    }

    /// 給播放機的，另外一個資料夾、另外一份上限，和手機互不影響。
    pub(crate) fn far(dir: PathBuf, mpv: PathBuf) -> Result<Self> {
        let s = Self::in_folder(dir, mpv, true)?;
        // 播放機分不出「還在轉」和「壞了」，讓它等
        s.hurry(120_000);
        Ok(s)
    }

    fn in_folder(dir: PathBuf, mpv: PathBuf, far: bool) -> Result<Self> {
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).map_err(|e| format!("無法建立資料夾 {}：{e}", dir.display()))?;
        let n = std::thread::available_parallelism().map_or(2, |n| n.get() / 2).clamp(2, 4);
        Ok(Self { dir, mpv, cap: AtomicU64::new(CAP), patience: AtomicU64::new(5000), s: Mutex::default(), slots: Arc::new(Semaphore::new(n)), far })
    }

    /// 改暫存上限（測試用）。
    pub fn limit(&self, cap: u64) {
        self.cap.store(cap, SeqCst);
    }

    pub(crate) fn cap(&self) -> u64 {
        self.cap.load(SeqCst)
    }

    /// 從頭轉的那份已經在轉，或轉好了。
    pub(crate) fn has(&self, p: &Plan) -> bool {
        lock(&self.s).jobs.get(&p.key).is_some_and(|j| !j.failed())
    }

    /// 播放機現在與接下來要的，先轉好。別的照用過的時間清。
    pub(crate) fn pin(&self, plans: &[Arc<Plan>]) {
        let mut s = lock(&self.s);
        s.pins = plans.iter().map(|p| p.key.clone()).collect();
        for (p, make) in plans.iter().filter_map(|p| Some((p, p.make?))) {
            if let Err(e) = self.job(&mut s, &p.key, p, make, 0) {
                crate::log(&format!("轉檔失敗：{e}"));
            }
        }
    }

    /// 改等待的時間（測試用）。
    pub fn hurry(&self, ms: u64) {
        self.patience.store(ms, SeqCst);
    }

    /// 暫存檔用掉、預留的空間與份數。
    pub fn usage(&self) -> (u64, usize) {
        let s = lock(&self.s);
        (s.jobs.values().map(|j| j.room.load(SeqCst)).sum(), s.jobs.len())
    }

    /// 拿到這首歌的轉檔；還沒有就開始轉。
    fn job(&self, s: &mut Inner, key: &str, plan: &Plan, make: Make, from: u64) -> Result<Arc<Job>> {
        // 網路硬碟回來了就能用；隔兩秒，壞掉的檔案才不會一直重試
        if self.far && s.jobs.get(key).is_some_and(|j| j.failed() && lock(&j.moved).elapsed() > Duration::from_secs(2)) {
            s.jobs.remove(key);
        }
        if let Some(j) = s.jobs.get(key) {
            *lock(&j.used) = Instant::now();
            return Ok(j.clone());
        }
        let (unit, samples, rate) = make.unit();
        let index = from.saturating_sub(make.head()) / unit;
        let base = if from == 0 { 0 } else { make.head() + index * unit };
        let room = plan.room - base.min(plan.room);
        self.trim(s, room)?;
        let (first, end) = plan.cut.unwrap_or_default();
        let ext = crate::tags::ext(&plan.path.file_name().unwrap_or_default().to_string_lossy());
        let sec = |t: f64| (t * 75.0).round() as i64;
        let frames = (sec(first), end.map_or(0, sec));
        let begin = match plan.grid {
            // 從第幾塊開始由 `dsf::Source` 自己算
            _ if make == Make::Dsf => From { late: false, at: None, args: Vec::new(), skip: 0, least: 0, frames },
            Some(g) if crate::sacd::is_iso(&plan.path.to_string_lossy()) => {
                // 前面多解碼一點再丟掉：重新取樣的濾波器一開始沒有前面的聲音，和上一首接起來會有痕跡
                let (n, early) = (g.first + index, (g.first + index).min(8192));
                let args = if n > early { vec![format!("--start={:.9}", ((n - early) as f64 + 0.25) / rate as f64)] } else { Vec::new() };
                From { late: false, at: None, args, skip: early * unit, least: g.least, frames }
            }
            Some(g) => {
                let n = g.first + index;
                // mpv 把時間換成取樣時直接捨去小數，所以指在兩個取樣的正中間。結尾不給 mpv 算，讀夠了就停
                let mut args = if g.jump && n > 0 { vec![format!("--start={:.9}", (n as f64 + 0.5) / rate as f64)] } else { Vec::new() };
                if !args.is_empty() {
                    args.extend(seek_args(&ext, n as f64 / rate as f64));
                }
                From { late: !args.is_empty() && sought(&ext), at: (!args.is_empty()).then_some(n as f64 / rate as f64), args, skip: if g.jump { 0 } else { n * unit }, least: g.least, frames }
            }
            None => {
                let start = first + (index * samples) as f64 / rate as f64;
                let mut args = if start > 0.0 { vec![format!("--start={start:.6}")] } else { Vec::new() };
                if start > 0.0 {
                    args.extend(seek_args(&ext, start));
                }
                args.extend(end.map(|t| format!("--end={t:.6}")));
                From { late: start > 0.0 && sought(&ext), at: Some(start).filter(|t| *t > 0.0), args, skip: 0, least: 0, frames }
            }
        };
        let tag = hex(&format!("{key}|{:032x}", u128::from(fastrand::u64(..)) << 64 | u128::from(fastrand::u64(..))));
        let now = Instant::now();
        let j = Arc::new(Job {
            file: self.dir.join(format!("{tag}.tmp")), tag, make, base, total: plan.total.map(|t| t - base), room: AtomicU64::new(room), state: watch::channel(Progress { done: 0, end: None }).0,
            readers: AtomicUsize::new(0), used: Mutex::new(now), moved: Mutex::new(now), running: AtomicBool::new(false), late: begin.late, proc: Mutex::new(None), dead: AtomicBool::new(false),
        });
        s.jobs.insert(key.to_string(), j.clone());
        let (me, exe, source, slots) = (j.clone(), self.mpv.clone(), plan.path.clone(), self.slots.clone());
        tokio::spawn(async move {
            // 跳轉的人正在等，不排隊；每支手機的份數另外限制
            let _slot = if from == 0 { slots.acquire_owned().await.ok() } else { None };
            if !me.dead.load(SeqCst) {
                let _ = tokio::task::spawn_blocking(move || me.run(&exe, &source, &begin)).await;
            }
        });
        Ok(j)
    }

    /// 清出空間，最久沒用的先刪；正在讀的不動。
    fn trim(&self, s: &mut Inner, need: u64) -> Result<()> {
        let cap = self.cap.load(SeqCst);
        let used = |s: &Inner| s.jobs.values().map(|j| j.room.load(SeqCst)).sum::<u64>();
        while used(s) + need > cap {
            let rank = |k: &str| s.pins.iter().rev().position(|p| *p == k).map_or(0, |i| i + 1);
            let old = s.jobs.iter().filter(|(_, j)| j.readers.load(SeqCst) == 0).min_by_key(|(k, j)| (rank(k), *lock(&j.used))).map(|(k, _)| k.clone());
            let Some(j) = old.and_then(|k| s.jobs.remove(&k)) else { return Err("暫存空間不足".into()) };
            j.kill();
        }
        Ok(())
    }

    /// 從某個位元組開始讀時，用哪一份轉檔。
    fn pick(&self, phone: i64, plan: &Plan, make: Make, at: u64) -> Result<Hold> {
        let mut s = lock(&self.s);
        let ahead = make.per_second() * 60;
        let main = self.job(&mut s, &plan.key, plan, make, 0)?;
        let near = |j: &Job| {
            let p = j.progress();
            at >= j.base && !matches!(p.end, Some(Err(_))) && (p.end.is_some() || at <= j.base + p.done + ahead)
        };
        // 整首都轉不了的，從中間開始也一樣
        if plan.total.is_none() || main.failed() || near(&main) || plan.grid.is_some_and(|g| !g.jump) {
            return Ok(Hold::new(&main));
        }
        let prefix = format!("{}@", plan.key);
        if let Some(j) = s.jobs.iter().filter(|(k, _)| k.starts_with(&prefix)).map(|(_, j)| j).find(|j| near(j)) {
            return Ok(Hold::new(j));
        }
        let key = format!("{prefix}{at}");
        let mut mine = s.seeks.remove(&phone).unwrap_or_default();
        mine.retain(|k| s.jobs.contains_key(k));
        while mine.len() >= SEEKS {
            let i = mine.iter().position(|k| s.jobs.get(k).is_some_and(|j| j.readers.load(SeqCst) == 0)).unwrap_or(0);
            if let Some(j) = s.jobs.remove(&mine.remove(i)) {
                j.kill();
            }
        }
        let j = self.job(&mut s, &key, plan, make, at);
        if j.is_ok() {
            mine.push(key);
        }
        s.seeks.insert(phone, mine);
        // 沒有空間再轉一份：等從頭轉的那份轉到這裡
        if j.is_err() && self.far && s.jobs.contains_key(&plan.key) {
            return Ok(Hold::new(&main));
        }
        j.map(|j| Hold::new(&j))
    }

    fn ticket(&self, phone: i64, plan: Plan, download: bool) -> Result<String> {
        let id: String = remote::hex(&remote::random::<16>()?);
        let mut s = lock(&self.s);
        let (now, plan) = (Instant::now(), Arc::new(plan));
        let top = if download { TICKETS.1 } else { TICKETS.0 };
        while s.tickets.values().filter(|t| t.phone == phone && t.download == download).count() >= top {
            let old = s.tickets.iter().filter(|(_, t)| t.phone == phone && t.download == download).min_by_key(|(_, t)| t.used).map(|(k, _)| k.clone());
            old.and_then(|k| s.tickets.remove(&k));
        }
        s.tickets.insert(id.clone(), Ticket { phone, download, plan: plan.clone(), made: now, used: now });
        // 先開始轉，手機要的時候已經有內容
        if let Some(make) = plan.make {
            self.job(&mut s, &plan.key, &plan, make, 0)?;
        }
        Ok(id)
    }

    /// 這個網址是給哪支手機的。
    pub fn owner(&self, id: &str) -> Option<i64> {
        lock(&self.s).tickets.get(id).map(|t| t.phone)
    }

    fn find(&self, id: &str) -> Option<(i64, bool, Arc<Plan>)> {
        let mut s = lock(&self.s);
        let t = s.tickets.get_mut(id)?;
        t.used = Instant::now();
        Some((t.phone, t.download, t.plan.clone()))
    }

    /// 撤銷或收回權限：這支手機的網址全部失效。
    pub fn forget(&self, phone: i64, all: bool, download: bool) {
        lock(&self.s).tickets.retain(|_, t| t.phone != phone || !(all || t.download == download));
        self.tick();
    }

    /// 每秒整理一次：過期的網址、沒人要的轉檔、卡住的 mpv、放太久的暫存。
    pub fn tick(&self) {
        let mut s = lock(&self.s);
        s.tickets.retain(|_, t| t.used.elapsed() < IDLE && t.made.elapsed() < LIFE);
        let wanted: std::collections::HashSet<String> = s.tickets.values().map(|t| t.plan.key.clone()).chain(s.pins.iter().cloned()).collect();
        s.jobs.retain(|k, j| {
            let p = j.progress();
            let (idle, mine) = (lock(&j.used).elapsed(), wanted.contains(k.split('@').next().unwrap_or_default()));
            let free = j.readers.load(SeqCst) == 0;
            let keep = match p.end {
                None if j.running.load(SeqCst) && lock(&j.moved).elapsed() > j.patience() => false,
                // 播放機抓到一半斷掉，常常馬上再接
                None => mine || !free || self.far && idle < Duration::from_secs(60),
                Some(Err(_)) => idle < Duration::from_secs(60) || !free,
                Some(Ok(_)) => idle < KEEP || !free,
            };
            if !keep {
                j.kill();
            }
            keep
        });
    }

    pub fn stop(&self) {
        let mut s = lock(&self.s);
        s.tickets.clear();
        s.pins.clear();
        s.jobs.drain().for_each(|(_, j)| j.kill());
    }
}

// ---------- 給手機的網址 ----------

/// `/api/stream`：這首歌要送什麼，以及只能用一段時間的網址。
pub async fn open(State(app): State<Ctx>, Extension(Paired(phone)): Extension<Paired>, body: Bytes) -> Reply {
    let b: Value = serde_json::from_slice(&body).map_err(srv::bad)?;
    let id = b["id"].as_i64().ok_or_else(|| srv::bad("id"))?;
    let quality = match b["quality"].as_str() {
        None | Some("original") => Quality::Original,
        Some("high") => Quality::High,
        Some("low") => Quality::Low,
        _ => return Err(srv::bad("quality")),
    };
    let can = match &b["can"] {
        Value::Null => ["mp3", "aac", "alac", "flac", "wav", "aiff"].map(String::from).into(),
        Value::Array(a) => a.iter().filter_map(Value::as_str).take(16).map(String::from).collect(),
        _ => return Err(srv::bad("can")),
    };
    let w = Wish { quality, can, top: b["rate"].as_i64().unwrap_or(96000).clamp(48000, 384_000), download: b["download"] == true };
    if !app.remote.can(phone, if w.download { remote::DOWNLOAD } else { remote::PLAY }) {
        return Err(srv::error(StatusCode::FORBIDDEN, "電腦沒有開放這個權限"));
    }
    let song = app.query(move |db| {
        use rusqlite::OptionalExtension;
        let song = db.query_row("SELECT path,ext,dur,rate,bits FROM tracks WHERE id=?", [id], |r| {
            Ok(Song { path: PathBuf::from(r.get::<_, String>(0)?), cut: None, ext: r.get(1)?, dur: r.get::<_, Option<f64>>(2)?.unwrap_or(0.0), rate: r.get::<_, Option<i64>>(3)?.unwrap_or(0), bits: r.get::<_, Option<i64>>(4)?.unwrap_or(0) })
        }).optional().map_err(|e| e.to_string())?;
        let Some(mut song) = song else { return Ok(None) };
        let path = song.path.to_string_lossy().into_owned();
        if crate::cue::is_part(&path) {
            // 音樂庫正在更新，查不到起訖時不能送出整個檔案
            let Some(c) = crate::cue::of(db, &path)? else { return Ok(None) };
            (song.path, song.cut) = (PathBuf::from(crate::cue::real(&path)), Some(c));
        }
        Ok(Some((song, path)))
    }).await.map_err(srv::internal)?.ok_or_else(srv::not_found)?;
    let (song, path) = song;
    let key = match b["key"].as_str().map(str::to_string) {
        Some(k) => {
            // 編號可能換成別首歌；手機記得的那首已經不在了
            let (me, key) = (app.clone(), k.clone());
            if !app.query(move |db| me.zones.is(db, &key, &path)).await.map_err(srv::internal)? {
                return Err(srv::not_found());
            }
            k
        }
        None => app.zones.keys(&app, vec![path.clone()]).await.map_err(srv::internal)?.remove(&path).ok_or_else(srv::not_found)?,
    };
    let (download, dur, cap) = (w.download, song.dur, app.streams.cap.load(SeqCst));
    let plan = tokio::task::spawn_blocking(move || plan(&song, &w, cap)).await.map_err(|e| srv::internal(e.to_string()))??;
    let (kind, label, size) = (plan.kind, plan.label.clone(), plan.total);
    let t = app.streams.ticket(phone, plan, download).map_err(|e| srv::error(StatusCode::INSUFFICIENT_STORAGE, e))?;
    // 拿網址的途中剛好被撤銷
    if !app.remote.can(phone, if download { remote::DOWNLOAD } else { remote::PLAY }) {
        app.streams.forget(phone, true, false);
        return Err(srv::error(StatusCode::FORBIDDEN, "電腦沒有開放這個權限"));
    }
    srv::ok(json!({"url": format!("/stream/{t}"), "type": kind, "format": label, "size": size, "dur": dur, "key": key}))
}

/// 要送的範圍，頭尾都包含。
#[derive(Debug, PartialEq)]
enum Span {
    All,
    Part(u64, u64),
    Bad,
}

fn span(h: Option<&str>, total: u64) -> Span {
    // 不認得的單位、一次要好幾段，都當作沒寫，照規格送全部
    let Some((a, b)) = h.and_then(|h| h.trim().strip_prefix("bytes=")).filter(|x| !x.contains(',')).and_then(|x| x.split_once('-')) else { return Span::All };
    let (a, b) = (a.trim(), b.trim());
    if !a.bytes().chain(b.bytes()).all(|c| c.is_ascii_digit()) || (a.is_empty() && b.is_empty()) {
        return Span::All;
    }
    let n = |s: &str| s.parse::<u64>().unwrap_or(u64::MAX);
    if a.is_empty() {
        return if n(b) == 0 || total == 0 { Span::Bad } else { Span::Part(total - n(b).min(total), total - 1) };
    }
    let (from, to) = (n(a), if b.is_empty() { u64::MAX } else { n(b) });
    if to < from {
        return Span::All;
    }
    if from >= total { Span::Bad } else { Span::Part(from, to.min(total - 1)) }
}

/// 網址本身就是憑證，不需要 Cookie：iPhone 播放媒體時不一定會帶。
pub async fn serve(State(app): State<Ctx>, Extension(Paired(owner)): Extension<Paired>, Seg(id): Seg<String>, headers: HeaderMap) -> Reply {
    let (phone, download, plan) = app.streams.find(&id).ok_or_else(srv::not_found)?;
    if phone != owner || !app.remote.can(phone, if download { remote::DOWNLOAD } else { remote::PLAY }) {
        return Err(srv::not_found());
    }
    deliver(&app, &app.streams, phone, plan, &headers, None, false).await
}

/// 照 Range 送出原檔或轉好的。`slow` 是讀檔最多等多久，沒有就一直等。
/// `peek` 是只問長度：知道的就不必開始轉，播放機可能把整份清單都問一遍。
pub(crate) async fn deliver(app: &Ctx, streams: &Streams, phone: i64, plan: Arc<Plan>, headers: &HeaderMap, slow: Option<Duration>, peek: bool) -> Reply {
    let ask = headers.get(header::RANGE).map(|v| v.to_str().unwrap_or("?"));
    let unusable = |e: String| {
        crate::log(&format!("無法送出：{e}"));
        srv::error(StatusCode::UNSUPPORTED_MEDIA_TYPE, "這個檔案無法播放")
    };
    let (file, total, tag, hold) = match plan.make {
        None => {
            let p = plan.clone();
            let f = in_time(slow, move || File::open(&p.path).ok().filter(|f| f.metadata().is_ok_and(|m| m.is_file() && m.len() == p.len))).await.ok().flatten().ok_or_else(srv::not_found)?;
            (Some(f), plan.len, plan.key.clone(), None)
        }
        Some(_) if peek && plan.total.is_some() => (None, plan.total.unwrap_or_default(), plan.key.clone(), None),
        Some(make) => {
            let at = match plan.total.map(|t| span(ask, t)) {
                Some(Span::Part(a, _)) => a,
                _ => 0,
            };
            let hold = streams.pick(phone, &plan, make, at).map_err(|e| srv::error(StatusCode::INSUFFICIENT_STORAGE, e))?;
            let j = &hold.0;
            let p = if plan.total.is_some() {
                j.wait(at - j.base).await
            } else {
                // 要整首轉完才知道多長；太久就先回覆，讓手機分得出是還在轉還是壞了
                match tokio::time::timeout(Duration::from_millis(streams.patience.load(SeqCst)), j.wait(u64::MAX)).await {
                    Ok(p) => p,
                    Err(_) => return Err(srv::error(StatusCode::SERVICE_UNAVAILABLE, "還在轉檔")),
                }
            }.map_err(unusable)?;
            let total = match (plan.total, p.end) {
                (Some(t), _) => t,
                (None, Some(Ok(n))) => n,
                (None, e) => return Err(unusable(format!("{e:?}"))),
            };
            let f = j.file.clone();
            let f = tokio::task::spawn_blocking(move || File::open(f)).await.map_err(|e| srv::internal(e.to_string()))?.map_err(|e| srv::internal(e.to_string()))?;
            // 從中間轉的和從頭轉的，同一個位置的內容一樣可以接，所以用同一個標記
            (Some(f), total, plan.key.clone() + plan.total.map_or(&j.tag, |_| ""), Some(hold))
        }
    };
    let etag = format!("\"{tag}\"");
    let fresh = headers.get(header::IF_RANGE).is_none_or(|v| v.as_bytes() == etag.as_bytes());
    let part = if fresh { span(ask, total) } else { Span::All };
    let mut r = Response::new(Body::empty());
    let h = r.headers_mut();
    let v = |s: String| HeaderValue::from_str(&s).map_err(|e| srv::internal(e.to_string()));
    h.insert(header::CONTENT_TYPE, HeaderValue::from_static(plan.kind));
    h.insert(header::ACCEPT_RANGES, HeaderValue::from_static("bytes"));
    h.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    h.insert(header::ETAG, v(etag)?);
    let (a, b) = match part {
        Span::Bad => {
            h.insert(header::CONTENT_RANGE, v(format!("bytes */{total}"))?);
            *r.status_mut() = StatusCode::RANGE_NOT_SATISFIABLE;
            return Ok(r);
        }
        Span::Part(a, b) => {
            h.insert(header::CONTENT_RANGE, v(format!("bytes {a}-{b}/{total}"))?);
            (a, b + 1)
        }
        Span::All => (0, total),
    };
    // 先決定從哪一份讀，才發現標記不符要從頭送
    let base = hold.as_ref().map_or(0, |h| h.0.base);
    if a < base {
        return Err(srv::error(StatusCode::CONFLICT, "請重新開始"));
    }
    h.insert(header::CONTENT_LENGTH, HeaderValue::from(b - a));
    if part != Span::All {
        *r.status_mut() = StatusCode::PARTIAL_CONTENT;
    }
    let feed = Feed { app: app.clone(), file, at: a - base, end: b - base, hold, slow };
    *r.body_mut() = Body::from_stream(futures_util::stream::unfold(feed, Feed::next));
    Ok(r)
}

/// 讀檔最多等這麼久：網路硬碟斷線時，系統可能好幾分鐘才回覆。
pub(crate) async fn in_time<T: Send + 'static>(slow: Option<Duration>, f: impl FnOnce() -> T + Send + 'static) -> io::Result<T> {
    let work = tokio::task::spawn_blocking(f);
    match slow {
        Some(t) => tokio::time::timeout(t, work).await?.map_err(io::Error::other),
        None => work.await.map_err(io::Error::other),
    }
}

struct Feed {
    slow: Option<Duration>,
    app: Ctx,
    file: Option<File>,
    at: u64,
    end: u64,
    hold: Option<Hold>,
}

impl Feed {
    async fn next(mut self) -> Option<(io::Result<Bytes>, Self)> {
        let file = self.file.take()?;
        if self.at >= self.end {
            return None;
        }
        // 手機在收的時候，背景分析不和它搶硬碟
        self.app.touch();
        let r = self.read(file).await;
        if let Ok(b) = &r {
            self.at += b.len() as u64;
        }
        Some((r, self))
    }

    async fn read(&mut self, mut file: File) -> io::Result<Bytes> {
        let mut n = CHUNK.min(self.end - self.at);
        if let Some(h) = &self.hold {
            let p = h.0.wait(self.at).await.map_err(io::Error::other)?;
            *lock(&h.0.used) = Instant::now();
            n = n.min(p.done - self.at);
        }
        let at = self.at;
        let (file, r) = in_time(self.slow, move || {
            let mut b = vec![0; n as usize];
            let r = file.seek(SeekFrom::Start(at)).and_then(|_| file.read_exact(&mut b)).map(|()| Bytes::from(b));
            (file, r)
        }).await?;
        self.file = Some(file);
        r
    }
}

/// 讀一首歌的內容需要的兩個網址。
pub fn routes(r: axum::Router<Ctx>) -> axum::Router<Ctx> {
    use axum::routing::{get, post};
    r.route("/api/stream", post(open)).route("/stream/{id}", get(serve))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ranges() {
        for (h, want) in [
            ("bytes=0-1", Span::Part(0, 1)), ("bytes=0-", Span::Part(0, 99)), ("bytes=99-", Span::Part(99, 99)), ("bytes=100-", Span::Bad), ("bytes=50-500", Span::Part(50, 99)),
            ("bytes=-1", Span::Part(99, 99)), ("bytes=-500", Span::Part(0, 99)), ("bytes=-0", Span::Bad), ("bytes=5-4", Span::All), ("bytes=0-0,5-9", Span::All), ("bytes=-", Span::All),
            ("bytes=99999999999999999999999-", Span::Bad), ("bytes=1-99999999999999999999999", Span::Part(1, 99)), ("bytes=+1-2", Span::All), ("bytes=a-2", Span::All), ("items=0-1", Span::All), ("", Span::All),
        ] {
            assert_eq!(span(Some(h), 100), want, "{h}");
        }
        assert_eq!((span(None, 100), span(Some("bytes=0-"), 0), span(Some("bytes=-5"), 0)), (Span::All, Span::Bad, Span::Bad));
    }

    fn song(dir: &Path, name: &str, head: &[u8], size: usize, dur: f64, rate: i64) -> Song {
        let path = dir.join(name);
        let mut b = head.to_vec();
        b.resize(size.max(head.len()), 0);
        std::fs::write(&path, b).unwrap();
        Song { ext: name.rsplit('.').next().unwrap().into(), path, cut: None, dur, rate, bits: 24 }
    }

    #[test]
    fn what_to_send() {
        let tmp = tempfile::tempdir().unwrap();
        let ask = |s: &Song, quality, download, can: &[&str]| plan(s, &Wish { quality, download, top: 96000, can: can.iter().map(|x| x.to_string()).collect() }, CAP).map(|p| (p.make, p.total.is_some())).map_err(|r| r.status());
        let phone = ["mp3", "aac", "alac", "flac", "wav"];
        use Quality::*;
        let cd = song(tmp.path(), "a.flac", b"fLaC", 1000, 200.0, 44100);
        let hi = song(tmp.path(), "b.flac", b"fLaC", 1000, 200.0, 192_000);
        let dsd = song(tmp.path(), "c.dsf", b"DSD ", 1000, 200.0, 2_822_400);
        let mp3 = song(tmp.path(), "d.mp3", b"ID3", 4_800_000, 200.0, 44100);
        let ape = song(tmp.path(), "e.ape", b"MAC ", 1000, 200.0, 44100);
        assert_eq!(ask(&cd, Original, false, &phone), Ok((None, true)));
        assert_eq!(ask(&cd, Original, false, &["mp3"]), Ok((Some(Make::Pcm(44100)), true)), "不能播 FLAC 的手機");
        assert_eq!(ask(&cd, High, false, &phone), Ok((Some(Make::Mp3(320)), true)));
        assert_eq!(ask(&cd, Low, false, &phone), Ok((Some(Make::Mp3(160)), true)));
        assert_eq!(ask(&hi, Original, false, &phone), Ok((Some(Make::Pcm(96000)), true)));
        assert_eq!(ask(&hi, Original, true, &phone), Ok((Some(Make::Flac(96000)), false)));
        assert_eq!(ask(&dsd, Original, false, &phone), Ok((Some(Make::Pcm(88200)), true)));
        assert_eq!(ask(&ape, Original, false, &phone), Ok((Some(Make::Pcm(44100)), true)));
        assert_eq!(ask(&mp3, High, false, &phone), Ok((None, true)), "192k 不必再轉一次");
        assert_eq!(ask(&mp3, Low, false, &phone), Ok((Some(Make::Mp3(160)), false)), "長度可能是估的");
        // 副檔名和內容不符，不會原樣送出去
        let fake = song(tmp.path(), "f.flac", b"#EXTM3U\nhttp://x/", 100, 10.0, 44100);
        assert_eq!(ask(&fake, Original, false, &phone), Ok((Some(Make::Pcm(44100)), true)));
        // 自稱很長的檔案不能把暫存佔滿
        let long = song(tmp.path(), "g.dsf", b"DSD ", 100, 1e7, 2_822_400);
        assert_eq!(ask(&long, Original, false, &phone), Err(StatusCode::PAYLOAD_TOO_LARGE));
        let hours = song(tmp.path(), "h.dsf", b"DSD ", 100, 4.0 * 3600.0, 2_822_400);
        assert_eq!(ask(&hours, Original, false, &phone), Ok((Some(Make::Mp3(320)), true)));
        let mut none = song(tmp.path(), "i.flac", b"", 0, 10.0, 44100);
        none.path = tmp.path().into();
        assert_eq!(ask(&none, Original, false, &phone), Err(StatusCode::NOT_FOUND), "資料夾不是檔案");
    }

    /// 後來加的格式：無損的換成 PCM，WMA 與 MKA 看有沒有位元數；`.aac` 也轉，而且長度要等轉完。
    #[test]
    fn newer_kinds() {
        let tmp = tempfile::tempdir().unwrap();
        // 內容是 MP3：看不懂的不會轉，這裡只看怎麼決定
        let some = [&b"\xff\xfb\x90\0"[..], &[0; 413]].concat().repeat(8);
        for (name, bits, make, exact) in [("a.tak", 16, Make::Pcm(44100), true), ("a.tta", 24, Make::Pcm(44100), true), ("a.wma", 16, Make::Pcm(44100), true), ("b.wma", 0, Make::Mp3(320), true), ("a.mka", 24, Make::Pcm(44100), true),
                                          ("b.mka", 0, Make::Mp3(320), true), ("a.mpc", 0, Make::Mp3(320), true), ("a.aac", 0, Make::Mp3(320), false)] {
            let s = Song { bits, ..song(tmp.path(), name, &some, some.len(), 200.0, 44100) };
            let p = plan(&s, &Wish { quality: Quality::Original, download: false, top: 96000, can: ["mp3", "aac", "alac", "flac", "wav"].map(String::from).into() }, CAP).map_err(|r| r.status()).unwrap();
            assert_eq!((p.make, p.total.is_some()), (Some(make), exact), "{name} {bits}");
        }
    }

    /// 沒有索引的從中間開始，要先從頭讀過去：還沒有第一個位元組時等久一點，其他的照舊。
    #[cfg(unix)]
    #[tokio::test]
    async fn waits_longer_for_files_without_an_index() {
        use std::os::unix::fs::PermissionsExt;
        let tmp = tempfile::tempdir().unwrap();
        let exe = tmp.path().join("mpv.sh");
        std::fs::write(&exe, "#!/bin/sh\nexec sleep 60\n").unwrap();
        std::fs::set_permissions(&exe, std::fs::Permissions::from_mode(0o755)).unwrap();
        let st = Streams::new(tmp.path(), exe).unwrap();
        for (ext, from, waited, kept) in [("tak", 100.0, 40, true), ("tak", 100.0, 130, false), ("tak", 0.0, 40, false), ("aac", 100.0, 40, true), ("mpc", 100.0, 40, true), ("flac", 100.0, 40, false), ("tta", 100.0, 40, false)] {
            let make = Make::Pcm(44100);
            let plan = Plan { path: format!("/沒有.{ext}").into(), cut: Some((from, Some(200.0))), len: 1, make: Some(make), kind: "", total: Some(make.total(100.0)), room: 1000, key: format!("{ext}{from}{waited}"), label: Value::Null, grid: None };
            let j = st.job(&mut lock(&st.s), &plan.key, &plan, make, 0).unwrap();
            while !j.running.load(SeqCst) {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
            // 有人在等的才會留著
            let _hold = Hold::new(&j);
            *lock(&j.moved) = Instant::now() - Duration::from_secs(waited);
            st.tick();
            assert_eq!(!j.dead.load(SeqCst), kept, "{ext} {from} {waited}");
            // 已經有聲音了又停住：和其他的一樣
            if kept {
                j.state.send_modify(|p| p.done = WAV_HEAD + 6);
                st.tick();
                assert!(j.dead.load(SeqCst), "{ext}");
            }
        }
        st.stop();
    }

    #[test]
    fn mp4_kinds() {
        let tmp = tempfile::tempdir().unwrap();
        let atom = |name: &[u8], body: &[u8]| [&(body.len() as u32 + 8).to_be_bytes()[..], name, body].concat();
        let file = |kind: &[u8]| {
            let stsd = atom(b"stsd", &[&[0, 0, 0, 0, 0, 0, 0, 1][..], &atom(kind, &[0; 28])].concat());
            [atom(b"ftyp", b"M4A \0\0\0\0"), atom(b"mdat", &[1; 50]), atom(b"moov", &stsd)].concat()
        };
        let look = |b: &[u8]| {
            let p = tmp.path().join("x.m4a");
            std::fs::write(&p, b).unwrap();
            codec(&mut File::open(p).unwrap(), "m4a").unwrap()
        };
        assert_eq!((look(&file(b"mp4a")), look(&file(b"alac")), look(&file(b"evil"))), (Some("aac"), Some("alac"), None));
        // 亂寫的長度：不會停不下來，也不會讀到外面
        for size in [0u32, 1, 7, 16, u32::MAX] {
            let b = [&atom(b"ftyp", b"M4A \0\0\0\0")[..], &size.to_be_bytes(), b"free", &[0xff; 40]].concat();
            assert_eq!(look(&b), None, "{size}");
        }
    }
}
